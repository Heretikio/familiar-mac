//! Picks the engine's backend (DESIGN 19.5): live (`LiveAx` and
//! `LivePlatform`), the fakes from `--fake-backend <snapshot.json>` (dev
//! variant only), or none at all when the app was launched wrongly.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use fm_ax_api::SystemClock;
use fm_ax_api::fake::{FakeAx, FakePlatform};
use fm_ax_api::snapshot::Snapshot;
use fm_ax_live::{LiveAx, LivePlatform};
use fm_engine::{Engine, EngineConfig};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{CallContext, EngineApi, EngineResult, Refusals};
use fm_proto::ids::SessionId;
use fm_proto::paths::{Env, Variant};
use fm_proto::tools::ToolCall;

use crate::state::{BackendKind, NoResolver, PlatformResolver, TargetResolver};

pub struct Backend {
    pub kind: BackendKind,
    pub engine: Arc<dyn EngineApi>,
    pub resolver: Arc<dyn TargetResolver>,
}

/// Where the engine keeps its ref high-water mark, in the app's state folder,
/// so refs an agent kept from before a restart never name a new element.
pub fn ref_file(env: &Env, v: Variant) -> PathBuf {
    env.config_dir(v).join("ref-counter")
}

/// Where a take-over records the keys and buttons it holds down, in the
/// app's state folder, so a crash is cleaned up at the next start.
pub fn pressed_file(env: &Env, v: Variant) -> PathBuf {
    env.config_dir(v).join(fm_engine::TAKEOVER_PRESSED_FILE)
}

/// Whether `--fake-backend` may be used in this variant.
pub fn fake_allowed(v: Variant) -> bool {
    v == Variant::Dev
}

/// The longest take-over gap [`takeover_gap`] accepts: a drag (5 events)
/// then still ends well inside the lease's 60 s budget.
pub const TAKEOVER_GAP_MAX: Duration = Duration::from_secs(5);

/// The pause after each take-over event that `FM_TAKEOVER_GAP_MS`
/// ([`fm_proto::paths::TAKEOVER_GAP_ENV`], `raw`) asks for: only the dev
/// variant follows it (the live interrupt test makes a step long enough for
/// a person to stop it); the installed app always keeps the engine's
/// default. `Err` says why a value set in the dev variant was not used.
pub fn takeover_gap(v: Variant, raw: Option<&str>) -> Result<Option<Duration>, String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if v != Variant::Dev {
        return Err(format!(
            "{} is ignored outside the dev variant",
            fm_proto::paths::TAKEOVER_GAP_ENV
        ));
    }
    let ms: u64 = raw.parse().map_err(|_| {
        format!(
            "{}={raw:?} is not a whole number of milliseconds; the default gap stays",
            fm_proto::paths::TAKEOVER_GAP_ENV
        )
    })?;
    let gap = Duration::from_millis(ms);
    if gap > TAKEOVER_GAP_MAX {
        return Err(format!(
            "{}={ms} is over {} ms; the default gap stays",
            fm_proto::paths::TAKEOVER_GAP_ENV,
            TAKEOVER_GAP_MAX.as_millis()
        ));
    }
    Ok(Some(gap))
}

/// The engine settings every backend shares.
fn config(
    ref_file: Option<PathBuf>,
    pressed: Option<PathBuf>,
    gap: Option<Duration>,
) -> EngineConfig {
    let d = EngineConfig::default();
    EngineConfig {
        ref_file,
        takeover_pressed: pressed,
        takeover_gap: gap.unwrap_or(d.takeover_gap),
        ..d
    }
}

/// The fakes, loaded from a snapshot file.
/// `ref_file` keeps ref numbers unique across runs (see [`ref_file`]).
pub fn fake(
    snapshot: &Path,
    refusals: Arc<dyn Refusals>,
    ref_file: Option<PathBuf>,
    pressed: Option<PathBuf>,
    gap: Option<Duration>,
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
    let cfg = config(ref_file, pressed, gap);
    let engine = Engine::with_config(ax, platform.clone(), clock, refusals, cfg);
    Ok(Backend {
        kind: BackendKind::Fake,
        engine: Arc::new(engine),
        resolver: Arc::new(PlatformResolver(platform)),
    })
}

/// The live backend.
pub fn live(
    refusals: Arc<dyn Refusals>,
    ref_file: Option<PathBuf>,
    pressed: Option<PathBuf>,
    gap: Option<Duration>,
) -> Backend {
    let platform = Arc::new(LivePlatform::new());
    let cfg = config(ref_file, pressed, gap);
    let engine = Engine::with_config(
        Arc::new(LiveAx::new()),
        platform.clone(),
        Arc::new(SystemClock),
        refusals,
        cfg,
    );
    Backend {
        kind: BackendKind::Live,
        engine: Arc::new(engine),
        resolver: Arc::new(PlatformResolver(platform)),
    }
}

/// No engine: every call is `launch_error` and nothing touches AX.
pub fn none() -> Backend {
    Backend {
        kind: BackendKind::None,
        engine: Arc::new(NoEngine),
        resolver: Arc::new(NoResolver),
    }
}

struct NoEngine;

impl EngineApi for NoEngine {
    fn run(&self, _ctx: &CallContext, _call: &ToolCall) -> EngineResult {
        EngineResult::error(ToolError::new(
            ErrorCode::LaunchError,
            "Familiar for Mac was started the wrong way, so it does not act.",
        ))
    }
    fn end_session(&self, _session: &SessionId) {}
    fn ax_trusted(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_proto::handler::ClientInfo;
    use fm_proto::policy::RefusedRules;
    use fm_proto::wire::HelloKind;

    fn snapshot_path() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../fm-ax-api/testdata/textedit.json")
    }

    #[test]
    fn fake_backend_loads_a_snapshot_and_only_dev_allows_it() {
        assert!(fake_allowed(Variant::Dev));
        assert!(!fake_allowed(Variant::Prod));
        let b = fake(
            &snapshot_path(),
            Arc::new(RefusedRules::defaults()),
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(b.kind, BackendKind::Fake);
        assert!(b.engine.ax_trusted());
        let t = b
            .resolver
            .resolve(&fm_proto::ids::AppSpec::Name("TextEdit".into()));
        assert_eq!(t[0].bundle_id.as_deref(), Some("com.apple.TextEdit"));
        assert!(
            fake(
                Path::new("/nonexistent.json"),
                Arc::new(RefusedRules::defaults()),
                None,
                None,
                None
            )
            .is_err()
        );
    }

    #[test]
    fn only_the_dev_variant_follows_the_take_over_gap_variable() {
        let ms = Duration::from_millis;
        // The installed app never follows it, whatever the value.
        for raw in ["2500", "150", "0"] {
            let e = takeover_gap(Variant::Prod, Some(raw)).unwrap_err();
            assert!(e.contains("ignored outside the dev variant"), "{e}");
        }
        assert_eq!(takeover_gap(Variant::Prod, None), Ok(None));
        assert_eq!(takeover_gap(Variant::Prod, Some("")), Ok(None));
        // The dev variant does, within bounds.
        assert_eq!(takeover_gap(Variant::Dev, Some("2500")), Ok(Some(ms(2500))));
        assert_eq!(takeover_gap(Variant::Dev, Some(" 150 ")), Ok(Some(ms(150))));
        assert_eq!(takeover_gap(Variant::Dev, Some("5000")), Ok(Some(ms(5000))));
        assert_eq!(takeover_gap(Variant::Dev, None), Ok(None));
        assert!(takeover_gap(Variant::Dev, Some("5001")).is_err());
        assert!(takeover_gap(Variant::Dev, Some("-1")).is_err());
        assert!(takeover_gap(Variant::Dev, Some("1.5")).is_err());
        // The engine gets the gap, or keeps its default without one.
        let d = EngineConfig::default().takeover_gap;
        assert_eq!(d, ms(10));
        assert_eq!(config(None, None, Some(ms(2500))).takeover_gap, ms(2500));
        assert_eq!(config(None, None, None).takeover_gap, d);
    }

    #[test]
    fn no_engine_answers_launch_error() {
        let b = none();
        let ctx = CallContext::new(
            SessionId::generate(),
            Arc::new(ClientInfo::named("t", HelloKind::Mcp)),
        );
        let call = ToolCall::parse("mac_context", serde_json::json!({})).unwrap();
        let r = b.engine.run(&ctx, &call);
        assert!(r.output.text.starts_with("Error [launch_error]"));
        assert!(!b.engine.ax_trusted());
    }
}
