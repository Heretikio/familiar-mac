//! The daemon's engine (DESIGN 19.5): live (`AtspiAx` and `AtspiPlatform`
//! over the accessibility bus), or the fakes from `--fake-backend
//! <snapshot.json>` (dev builds only), exactly as the Mac app picks them.
//!
//! The live engine is built lazily: the daemon may start (socket
//! activation) before the session's accessibility bus answers, or the bus
//! may restart. Until it connects, every call answers `permission_missing`
//! saying the bus does not answer, and a new attempt is made at most every
//! [`RETRY`]. A built engine is kept only while its connection lives: each
//! use asks [`Alive`] (a closed connection, or a bus ping that finds it
//! gone), and a dead one is dropped and built again at once, so a restarted
//! `at-spi-bus-launcher` needs no daemon restart.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fm_ax_api::fake::{FakeAx, FakePlatform};
use fm_ax_api::snapshot::Snapshot;
use fm_core::state::{BackendKind, PlatformResolver, TargetResolver};
use fm_engine::{Engine, EngineConfig};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{CallContext, EngineApi, EngineResult, Refusals};
use fm_proto::ids::{AppSpec, SessionId};
use fm_proto::os::PRODUCT;
use fm_proto::paths::{Env, Variant};
use fm_proto::policy::TargetIdentity;
use fm_proto::tools::ToolCall;

/// How often a lazy engine tries to connect again after a failure.
pub const RETRY: Duration = Duration::from_secs(5);

pub struct Backend {
    pub kind: BackendKind,
    pub engine: Arc<dyn EngineApi>,
    pub resolver: Arc<dyn TargetResolver>,
}

/// The engine's ref high-water mark, in the daemon's settings folder.
pub fn ref_file(env: &Env, v: Variant) -> PathBuf {
    env.config_dir(v).join("ref-counter")
}

/// Whether `--fake-backend` may be used in this variant.
pub fn fake_allowed(v: Variant) -> bool {
    v == Variant::Dev
}

/// The fakes, loaded from a snapshot file.
pub fn fake(
    snapshot: &Path,
    refusals: Arc<dyn Refusals>,
    ref_file: Option<PathBuf>,
) -> Result<Backend, String> {
    let text = std::fs::read_to_string(snapshot)
        .map_err(|e| format!("cannot read {}: {e}", snapshot.display()))?;
    let snap = Snapshot::from_json(&text)?;
    let platform = Arc::new(FakePlatform::new());
    let mut app = FakePlatform::app_for(&snap.app, 1);
    app.frontmost = true;
    platform.add_app(app);
    let ax = Arc::new(FakeAx::from_snapshot(snap)?);
    let clock = ax.clock();
    let cfg = EngineConfig {
        ref_file,
        ..EngineConfig::default()
    };
    let engine = Engine::with_config(ax, platform.clone(), clock, refusals, cfg);
    Ok(Backend {
        kind: BackendKind::Fake,
        engine: Arc::new(engine),
        resolver: Arc::new(PlatformResolver(platform)),
    })
}

/// An engine and its resolver, once connected.
pub type Built = (Arc<dyn EngineApi>, Arc<dyn TargetResolver>);

/// Whether a built engine's bus connection still works (cheap; asked on
/// every use).
pub type Alive = Arc<dyn Fn() -> bool + Send + Sync>;

/// Makes the live engine and its liveness check: `Err` with the reason
/// when the bus does not answer.
pub type Build = Box<dyn Fn() -> Result<(Built, Alive), String> + Send + Sync>;

/// The reason given while a lost connection is being replaced.
pub const BUS_GONE: &str =
    "the connection to the accessibility bus closed; it is reconnected on the next call";

/// The live engine, connected on first use and retried after a failure.
pub struct Lazy {
    build: Build,
    retry: Duration,
    state: Mutex<LazyState>,
}

struct LazyState {
    built: Option<(Built, Alive)>,
    last_try: Option<Instant>,
    last_error: String,
}

impl Lazy {
    pub fn new(build: Build, retry: Duration) -> Arc<Lazy> {
        Arc::new(Lazy {
            build,
            retry,
            state: Mutex::new(LazyState {
                built: None,
                last_try: None,
                last_error: "not connected yet".to_string(),
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, LazyState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The engine, connecting when due; else the last reason it is missing.
    /// A built engine whose connection is gone is dropped and built again
    /// at once (the liveness check runs outside the lock).
    pub fn get(&self) -> Result<Built, String> {
        let current = self.lock().built.clone();
        if let Some((b, alive)) = current {
            if alive() {
                return Ok(b);
            }
            let mut s = self.lock();
            if s.built
                .as_ref()
                .is_some_and(|(_, a)| Arc::ptr_eq(a, &alive))
            {
                s.built = None;
                s.last_try = None;
                s.last_error = BUS_GONE.to_string();
            }
        }
        let mut s = self.lock();
        if let Some((b, _)) = &s.built {
            // Another call rebuilt it meanwhile.
            return Ok(b.clone());
        }
        let due = s.last_try.is_none_or(|t| t.elapsed() >= self.retry);
        if due {
            s.last_try = Some(Instant::now());
            match (self.build)() {
                Ok((b, alive)) => {
                    s.built = Some((b.clone(), alive));
                    return Ok(b);
                }
                Err(e) => s.last_error = e,
            }
        }
        Err(s.last_error.clone())
    }

    /// The engine only when already built (never connects, never checks).
    fn built(&self) -> Option<Built> {
        self.lock().built.as_ref().map(|(b, _)| b.clone())
    }
}

/// The error every call gets while the bus does not answer.
pub fn no_bus_error(why: &str) -> ToolError {
    ToolError::new(
        ErrorCode::PermissionMissing,
        format!("{PRODUCT} cannot reach the accessibility bus ({why})."),
    )
    .with_details(
        "Linux has no accessibility grant: Familiar needs the session's accessibility bus (org.a11y.Bus) to answer. Check that the desktop session is running and at-spi-bus-launcher is up, then call again.",
    )
}

/// [`Lazy`] as the dispatcher's engine.
pub struct LazyEngine(pub Arc<Lazy>);

impl EngineApi for LazyEngine {
    fn run(&self, ctx: &CallContext, call: &ToolCall) -> EngineResult {
        match self.0.get() {
            Ok((e, _)) => e.run(ctx, call),
            Err(why) => EngineResult::error(no_bus_error(&why)),
        }
    }

    fn end_session(&self, session: &SessionId) {
        if let Some((e, _)) = self.0.built() {
            e.end_session(session);
        }
    }

    /// "The bus answers" (there is no grant on Linux).
    fn ax_trusted(&self) -> bool {
        self.0.get().is_ok_and(|(e, _)| e.ax_trusted())
    }
}

/// [`Lazy`] as the dispatcher's resolver.
pub struct LazyResolver(pub Arc<Lazy>);

impl TargetResolver for LazyResolver {
    fn resolve(&self, spec: &AppSpec) -> Vec<TargetIdentity> {
        self.0
            .get()
            .map(|(_, r)| r.resolve(spec))
            .unwrap_or_default()
    }

    fn name_of(&self, pid: i32) -> Option<String> {
        self.0.built().and_then(|(_, r)| r.name_of(pid))
    }
}

/// A backend over a lazy engine.
pub fn lazy(build: Build, retry: Duration) -> Backend {
    let l = Lazy::new(build, retry);
    Backend {
        kind: BackendKind::Live,
        engine: Arc::new(LazyEngine(l.clone())),
        resolver: Arc::new(LazyResolver(l)),
    }
}

/// The live backend: the engine over AT-SPI, with the daemon's action
/// policy asked before every app action.
#[cfg(target_os = "linux")]
pub fn live(
    refusals: Arc<dyn Refusals>,
    ref_file: Option<PathBuf>,
    policy: Arc<dyn fm_atspi_live::ActionPolicy>,
) -> Backend {
    use fm_atspi_live::{AtspiAx, AtspiPlatform, Conn};
    let build: Build = Box::new(move || {
        let conn = Arc::new(Conn::connect().map_err(|e| format!("{e:?}"))?);
        let alive: Alive = {
            let c = conn.clone();
            Arc::new(move || c.alive())
        };
        let platform = Arc::new(AtspiPlatform::new(conn.clone()));
        let cfg = EngineConfig {
            ref_file: ref_file.clone(),
            ..EngineConfig::default()
        };
        let engine = Engine::with_config(
            Arc::new(AtspiAx::new(conn, policy.clone())),
            platform.clone(),
            Arc::new(fm_ax_api::SystemClock),
            refusals.clone(),
            cfg,
        );
        let engine: Arc<dyn EngineApi> = Arc::new(engine);
        let resolver: Arc<dyn TargetResolver> = Arc::new(PlatformResolver(platform));
        Ok(((engine, resolver), alive))
    });
    lazy(build, RETRY)
}

/// The live backend needs the Linux accessibility bus; elsewhere every call
/// says so (the daemon runs on the Mac only with `--fake-backend`).
#[cfg(not(target_os = "linux"))]
pub fn live(
    _refusals: Arc<dyn Refusals>,
    _ref_file: Option<PathBuf>,
    _policy: Arc<dyn fm_atspi_live::ActionPolicy>,
) -> Backend {
    lazy(
        Box::new(|| Err("the live backend runs on Linux only".to_string())),
        RETRY,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_proto::handler::ClientInfo;
    use fm_proto::policy::RefusedRules;
    use fm_proto::wire::HelloKind;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn snapshot_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../fm-ax-api/testdata/textedit.json")
    }

    fn ctx() -> CallContext {
        CallContext::new(
            SessionId::generate(),
            Arc::new(ClientInfo::named("t", HelloKind::Mcp)),
        )
    }

    #[test]
    fn fake_backend_loads_a_snapshot_and_only_dev_allows_it() {
        assert!(fake_allowed(Variant::Dev));
        assert!(!fake_allowed(Variant::Prod));
        let b = fake(&snapshot_path(), Arc::new(RefusedRules::defaults()), None).unwrap();
        assert_eq!(b.kind, BackendKind::Fake);
        assert!(b.engine.ax_trusted());
        assert!(
            fake(
                Path::new("/nonexistent.json"),
                Arc::new(RefusedRules::defaults()),
                None
            )
            .is_err()
        );
    }

    #[test]
    fn a_lazy_engine_answers_no_bus_until_it_connects_then_forwards() {
        let tries = Arc::new(AtomicUsize::new(0));
        let t = tries.clone();
        let fake_b = fake(&snapshot_path(), Arc::new(RefusedRules::defaults()), None).unwrap();
        let (engine, resolver) = (fake_b.engine.clone(), fake_b.resolver.clone());
        let b = lazy(
            Box::new(move || {
                // The first attempt fails, the next ones connect.
                if t.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err("org.a11y.Bus did not answer".to_string())
                } else {
                    let alive: Alive = Arc::new(|| true);
                    Ok(((engine.clone(), resolver.clone()), alive))
                }
            }),
            Duration::from_millis(30),
        );
        assert_eq!(b.kind, BackendKind::Live);
        let call = ToolCall::parse("mac_context", serde_json::json!({})).unwrap();
        let r = b.engine.run(&ctx(), &call);
        assert!(
            r.output.text.starts_with("Error [permission_missing]"),
            "{}",
            r.output.text
        );
        assert!(r.output.text.contains("org.a11y.Bus did not answer"));
        assert!(!r.output.text.contains("Accessibility grant"));
        // Within the retry time nothing is tried again.
        assert!(!b.engine.ax_trusted());
        assert!(
            b.resolver
                .resolve(&AppSpec::Name("TextEdit".into()))
                .is_empty()
        );
        assert_eq!(tries.load(Ordering::SeqCst), 1);
        std::thread::sleep(Duration::from_millis(40));
        assert!(b.engine.ax_trusted());
        assert_eq!(tries.load(Ordering::SeqCst), 2);
        let r = b.engine.run(&ctx(), &call);
        assert!(!r.output.text.starts_with("Error"), "{}", r.output.text);
        assert_eq!(
            b.resolver.resolve(&AppSpec::Name("TextEdit".into())).len(),
            1
        );
        assert_eq!(b.resolver.name_of(812).as_deref(), Some("TextEdit"));
        assert_eq!(tries.load(Ordering::SeqCst), 2, "built once, kept");
    }

    #[test]
    fn a_lost_connection_is_built_again_at_once_and_retried_after_a_failure() {
        use std::sync::atomic::AtomicBool;
        let tries = Arc::new(AtomicUsize::new(0));
        let bus_up = Arc::new(AtomicBool::new(true));
        let fake_b = fake(&snapshot_path(), Arc::new(RefusedRules::defaults()), None).unwrap();
        let (engine, resolver) = (fake_b.engine.clone(), fake_b.resolver.clone());
        let (t, up) = (tries.clone(), bus_up.clone());
        let b = lazy(
            Box::new(move || {
                t.fetch_add(1, Ordering::SeqCst);
                if !up.load(Ordering::SeqCst) {
                    return Err("org.a11y.Bus did not answer".to_string());
                }
                // Each connection lives until the bus goes down.
                let conn_up = Arc::new(AtomicBool::new(true));
                let watch = (conn_up.clone(), up.clone());
                let alive: Alive = Arc::new(move || {
                    if !watch.1.load(Ordering::SeqCst) {
                        watch.0.store(false, Ordering::SeqCst);
                    }
                    watch.0.load(Ordering::SeqCst)
                });
                Ok(((engine.clone(), resolver.clone()), alive))
            }),
            Duration::from_secs(3600),
        );
        let call = ToolCall::parse("mac_context", serde_json::json!({})).unwrap();
        assert!(!b.engine.run(&ctx(), &call).output.text.starts_with("Error"));
        assert!(b.engine.ax_trusted());
        assert_eq!(tries.load(Ordering::SeqCst), 1, "kept while alive");

        // The bus restarts: down, then up again before the next call.
        bus_up.store(false, Ordering::SeqCst);
        let r = b.engine.run(&ctx(), &call);
        assert!(
            r.output.text.starts_with("Error [permission_missing]"),
            "{}",
            r.output.text
        );
        assert_eq!(tries.load(Ordering::SeqCst), 2, "rebuilt at once");
        // A failed rebuild waits for the retry time like a first connect.
        assert!(!b.engine.ax_trusted());
        assert_eq!(tries.load(Ordering::SeqCst), 2);
        bus_up.store(true, Ordering::SeqCst);
        let r = b.engine.run(&ctx(), &call);
        assert!(
            r.output.text.contains("org.a11y.Bus did not answer"),
            "{}",
            r.output.text
        );

        // A connection that dies while the bus is up again: rebuilt at once.
        let lazy_b = Lazy::new(
            {
                let tries = tries.clone();
                let fake_b =
                    fake(&snapshot_path(), Arc::new(RefusedRules::defaults()), None).unwrap();
                Box::new(move || {
                    let n = tries.fetch_add(1, Ordering::SeqCst);
                    let alive: Alive = Arc::new(move || n % 2 == 1);
                    Ok(((fake_b.engine.clone(), fake_b.resolver.clone()), alive))
                })
            },
            Duration::from_secs(3600),
        );
        tries.store(0, Ordering::SeqCst);
        // Build 0 is dead on arrival; the next get replaces it with build 1.
        assert!(lazy_b.get().is_ok());
        assert!(lazy_b.get().is_ok());
        assert!(lazy_b.get().is_ok());
        assert_eq!(tries.load(Ordering::SeqCst), 2, "replaced once, then kept");
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn the_live_backend_says_it_needs_linux_elsewhere() {
        let b = live(
            Arc::new(RefusedRules::defaults()),
            None,
            Arc::new(fm_atspi_live::AllowAllActions),
        );
        let call = ToolCall::parse("mac_context", serde_json::json!({})).unwrap();
        let r = b.engine.run(&ctx(), &call);
        assert!(r.output.text.contains("Linux only"), "{}", r.output.text);
    }
}
