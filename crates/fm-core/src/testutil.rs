//! Scratch folders for tests. Everything a test writes goes under
//! `FM_TEST_SCRATCH` (set it to the machine's scratch folder), else under the
//! per-user temp folder; never under the real `HOME`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

/// A new empty folder for one test. Kept short: socket paths must fit in
/// 104 bytes.
pub fn scratch_dir(name: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let base = std::env::var_os("FM_TEST_SCRATCH")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("fat");
    let dir = base.join(format!(
        "{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch folder");
    dir
}

use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Mutex};

use fm_ax_api::fake::FakePlatform;
use fm_ax_api::{ActivationPolicy, RunningApp};
use fm_proto::audit::AuditTarget;
use fm_proto::handler::{AuditFacts, CallContext, EngineApi, EngineResult};
use fm_proto::ids::SessionId;
use fm_proto::paths::{Env, Variant};
use fm_proto::policy::RefusalReason;
use fm_proto::results::{ToolOutput, VerdictCode};
use fm_proto::tools::ToolCall;
use fm_proto::ui::{GrantsState, ResponsibilityState};

use crate::applog::Logger;
use crate::audit::AuditLog;
use crate::sessions::SessionTable;
use crate::settings::SettingsStore;
use crate::state::{
    AppState, BackendKind, FixedGrants, LaunchInfo, PlatformResolver, UiEvent, UiSink,
};

/// What a [`TestEngine`] does on `run`.
enum Behaviour {
    Fixed(Box<EngineResult>),
    Panic,
}

/// An EngineApi that records its calls.
pub struct TestEngine {
    behaviour: Behaviour,
    pub runs: AtomicUsize,
    pub ended: Mutex<Vec<SessionId>>,
    /// The bundle id each run was approved for (`run_approved`).
    pub approved: Mutex<Vec<Option<String>>>,
    /// What `aim_element` answers for any ref.
    pub element: Mutex<Option<fm_proto::approval::AimedElement>>,
    /// What `approval_target` answers for any ref.
    pub ref_app: Mutex<Option<fm_proto::policy::TargetIdentity>>,
    /// `stop_takeover` calls.
    pub stops: AtomicUsize,
    /// `batch_started` and `batch_ended`, in order.
    pub batches: Mutex<Vec<&'static str>>,
}

impl TestEngine {
    pub fn with(r: EngineResult) -> Arc<TestEngine> {
        Arc::new(TestEngine {
            behaviour: Behaviour::Fixed(Box::new(r)),
            runs: AtomicUsize::new(0),
            ended: Mutex::new(Vec::new()),
            approved: Mutex::new(Vec::new()),
            element: Mutex::new(None),
            ref_app: Mutex::new(None),
            stops: AtomicUsize::new(0),
            batches: Mutex::new(Vec::new()),
        })
    }

    /// A verified AX press in TextEdit.
    pub fn ok(text: &str) -> Arc<TestEngine> {
        TestEngine::with(EngineResult {
            output: ToolOutput::text(text),
            audit: AuditFacts {
                target: Some(AuditTarget {
                    bundle_id: Some("com.apple.TextEdit".into()),
                    pid: 812,
                    window: Some("w4821".into()),
                    title: Some("Untitled 2".into()),
                    element: None,
                }),
                route: Some("ax-press".into()),
                verdict: Some(VerdictCode::Verified),
                changes: vec!["sheet \"Save As\" closed".into()],
                ..AuditFacts::default()
            },
        })
    }

    /// The engine refuses the target itself (a refused hit-test result).
    pub fn refusing() -> Arc<TestEngine> {
        let reason = RefusalReason::Fixed {
            label: "The authentication dialog".into(),
        };
        let mut r = EngineResult::error(reason.to_error());
        r.audit.refused = Some(reason);
        TestEngine::with(r)
    }

    pub fn panicking() -> Arc<TestEngine> {
        Arc::new(TestEngine {
            behaviour: Behaviour::Panic,
            runs: AtomicUsize::new(0),
            ended: Mutex::new(Vec::new()),
            approved: Mutex::new(Vec::new()),
            element: Mutex::new(None),
            ref_app: Mutex::new(None),
            stops: AtomicUsize::new(0),
            batches: Mutex::new(Vec::new()),
        })
    }

    pub fn ended(&self) -> Vec<SessionId> {
        self.ended.lock().unwrap().clone()
    }
}

impl EngineApi for TestEngine {
    fn run(&self, _ctx: &CallContext, _call: &ToolCall) -> EngineResult {
        self.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match &self.behaviour {
            Behaviour::Fixed(r) => (**r).clone(),
            Behaviour::Panic => panic!("test engine panics"),
        }
    }
    fn end_session(&self, session: &SessionId) {
        self.ended.lock().unwrap().push(session.clone());
    }
    fn ax_trusted(&self) -> bool {
        true
    }
    fn approval_target(
        &self,
        _ctx: &CallContext,
        aim: &fm_proto::approval::AimArgs,
    ) -> Option<fm_proto::policy::TargetIdentity> {
        aim.element.as_ref()?;
        self.ref_app.lock().unwrap().clone()
    }
    fn aim_element(
        &self,
        _ctx: &CallContext,
        aim: &fm_proto::approval::AimArgs,
    ) -> Option<fm_proto::approval::AimedElement> {
        aim.element.as_ref()?;
        self.element.lock().unwrap().clone()
    }
    fn run_approved(
        &self,
        ctx: &CallContext,
        call: &ToolCall,
        approved: Option<&fm_proto::policy::TargetIdentity>,
    ) -> EngineResult {
        self.approved
            .lock()
            .unwrap()
            .push(approved.and_then(|t| t.bundle_id.clone()));
        self.run(ctx, call)
    }
    fn stop_takeover(&self) {
        self.stops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    fn batch_started(&self, _ctx: &CallContext) {
        self.batches.lock().unwrap().push("started");
    }
    fn batch_ended(&self, _ctx: &CallContext) {
        self.batches.lock().unwrap().push("ended");
    }
    fn browser_window(
        &self,
        _ctx: &CallContext,
        t: &fm_proto::browser::BrowserTarget,
    ) -> Result<(fm_proto::browser::WindowAnswer, AuditFacts), fm_proto::errors::ToolError> {
        self.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // Window 1 of the browser for a Familiar tab, nothing otherwise.
        let window = t.tab.familiar.then(|| "w4821".to_string());
        Ok((
            fm_proto::browser::WindowAnswer {
                window,
                pid: Some(640),
                dialogs: Vec::new(),
            },
            AuditFacts {
                route: Some("browser-window".into()),
                ..AuditFacts::default()
            },
        ))
    }
    fn browser_input(&self, _ctx: &CallContext, _a: &fm_proto::browser::InputArgs) -> EngineResult {
        self.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match &self.behaviour {
            Behaviour::Fixed(r) => (**r).clone(),
            Behaviour::Panic => panic!("test engine panics"),
        }
    }
}

/// A UiSink that records events.
pub struct TestUi(Mutex<Vec<UiEvent>>);

impl TestUi {
    pub fn new() -> Arc<TestUi> {
        Arc::new(TestUi(Mutex::new(Vec::new())))
    }
    pub fn events(&self) -> Vec<UiEvent> {
        self.0.lock().unwrap().clone()
    }
}

impl UiSink for TestUi {
    fn send(&self, ev: UiEvent) {
        self.0.lock().unwrap().push(ev);
    }
}

fn app(pid: i32, id: &str, name: &str) -> RunningApp {
    RunningApp {
        pid,
        start_time: 1,
        bundle_id: Some(id.into()),
        name: name.into(),
        path: None,
        frontmost: false,
        hidden: false,
        policy: ActivationPolicy::Regular,
    }
}

/// An AppState over a scratch folder, a fake platform with TextEdit and
/// Keychain Access running, and the given engine.
pub fn test_state(name: &str, engine: Arc<TestEngine>, ui: Arc<TestUi>) -> Arc<AppState> {
    test_state_with(name, engine, ui, false)
}

pub fn test_state_with(
    name: &str,
    engine: Arc<TestEngine>,
    ui: Arc<TestUi>,
    launched_wrongly: bool,
) -> Arc<AppState> {
    let dir = scratch_dir(name);
    let home = dir.join("home");
    let env = Env {
        home: home.clone(),
        // Short: a Unix socket path must stay under 104 bytes, and the
        // scratch folder can be deep (FM_TEST_SCRATCH).
        sock_override: Some(dir.join("mac.sock")),
        user_temp: dir.clone(),
    };
    let (settings, _) = SettingsStore::open(env.settings_path(Variant::Dev));
    let settings = Arc::new(settings);
    let platform = Arc::new(FakePlatform::new());
    platform.add_app(app(812, "com.apple.TextEdit", "TextEdit"));
    platform.add_app(app(900, "com.apple.keychainaccess", "Keychain Access"));
    platform.add_app(app(640, "com.google.Chrome", "Google Chrome"));
    platform.add_bundle("/System/Applications/Passwords.app", "com.apple.Passwords");
    let flag = dir.join("quit.flag");
    let pid = std::process::id() as i32;
    Arc::new(AppState {
        variant: Variant::Dev,
        socket_path: env.socket_path(Variant::Dev),
        owns_socket: true,
        audit: AuditLog::new(env.audit_root()),
        env,
        launch: LaunchInfo {
            responsibility: ResponsibilityState {
                ok: !launched_wrongly,
                method: "responsibility".into(),
                pid,
                responsible_pid: Some(if launched_wrongly { 1 } else { pid }),
            },
            launched_wrongly,
            relaunched: launched_wrongly,
        },
        backend: BackendKind::Fake,
        signer: None,
        paused: AtomicBool::new(false),
        stop_key_unavailable: AtomicBool::new(false),
        accepting: AtomicBool::new(true),
        listening: AtomicBool::new(false),
        quitting: AtomicBool::new(false),
        in_flight: AtomicUsize::new(0),
        sessions: SessionTable::new(),
        refusals: settings.clone(),
        settings,
        engine,
        grants: Arc::new(FixedGrants(Some(GrantsState {
            accessibility: true,
            screen_recording: false,
        }))),
        resolver: Arc::new(PlatformResolver(platform)),
        ui,
        log: Arc::new(Logger::new(&dir.join("logs"))),
        recent: Mutex::new(None),
        on_quit: Box::new(move || {
            let _ = std::fs::write(&flag, b"quit");
        }),
        // A scratch bridge: nothing listens unless a test starts a fake
        // host at `b.sock` (short, like `mac.sock`: the scratch folder can
        // be deep); never the real bridge.
        bridge: Arc::new(crate::bridge::Bridge::new(fm_proto::bridge::BridgeEnv {
            home: home.clone(),
            pipe: Some(dir.join("b.sock").to_string_lossy().into_owned()),
            config_dir: Some(dir.join("fconfig")),
            tmpdir: Some(dir.join("t").to_string_lossy().into_owned()),
            user_temp: dir.join("u"),
            uid: 501,
        })),
    })
}

/// Whether the state's `on_quit` ran.
pub fn quit_called(st: &AppState) -> bool {
    st.socket_path
        .parent()
        .is_some_and(|d| d.join("quit.flag").exists())
}
