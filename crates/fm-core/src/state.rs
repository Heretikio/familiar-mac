//! Shared state between the main thread, the accept thread and the call
//! threads (DESIGN 19.2): an `Arc<AppState>` with the session table under a
//! mutex and the pause and launch flags as atomics. UI updates go to the main
//! thread as plain [`UiEvent`] values through a [`UiSink`].

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fm_ax_api::Platform;
use fm_proto::handler::{EngineApi, Refusals, TakeoverShown, TakeoverWatch};
use fm_proto::ids::{AppSpec, SessionId};
use fm_proto::paths::{Env, Variant};
use fm_proto::policy::TargetIdentity;
use fm_proto::text::app_names_match;
use fm_proto::ui::{GrantsState, ResponsibilityState, TestResult};

use crate::applog::Logger;
use crate::audit::AuditLog;
use crate::sessions::{KEEP_AFTER_DISCONNECT, SessionTable};
use crate::settings::SettingsStore;

/// Something for the main thread to do.
#[derive(Debug, Clone, PartialEq)]
pub enum UiEvent {
    /// A session connected or disconnected.
    SessionsChanged,
    /// An agent acted (the icon pulses, the Recent line changes).
    Acting {
        session: SessionId,
        app: Option<String>,
    },
    /// The pulse of action `n` is over.
    PulseEnd(u64),
    /// Pause was switched (menu or stop key).
    PauseChanged,
    /// A loosening settings edit is waiting, or a held one was resolved.
    SettingsChanged,
    /// Once a second: refresh the onboarding state while its window is open.
    Tick,
    /// The onboarding Test row finished.
    TestResult(TestResult),
    /// The take-over lease was taken or moved (`Some`) or ended (`None`):
    /// the menu bar state, the pill and the border (DESIGN 8.2, 13).
    Takeover(Option<TakeoverShown>),
}

/// Where UI events go: the main thread in the app, a recorder in tests.
pub trait UiSink: Send + Sync {
    fn send(&self, ev: UiEvent);
    /// Whether the person has a menu to resume agents from (the Mac's menu
    /// bar). Where there is none (the Linux daemon), `familiar/resume` from
    /// the person's terminal takes its place.
    fn has_menu(&self) -> bool {
        true
    }
}

/// A sink that drops events.
pub struct NoUi;

impl UiSink for NoUi {
    fn send(&self, _ev: UiEvent) {}
}

/// The silent grant checks, as this process sees them.
pub trait GrantsProbe: Send + Sync {
    /// `None` when the app must not look (launched wrongly).
    fn grants(&self) -> Option<GrantsState>;
}

/// Grants fixed at construction (tests, fake backend).
pub struct FixedGrants(pub Option<GrantsState>);

impl GrantsProbe for FixedGrants {
    fn grants(&self) -> Option<GrantsState> {
        self.0
    }
}

/// Maps an `app` argument to the targets it can mean, for the refusal check
/// the dispatcher makes before the engine runs.
pub trait TargetResolver: Send + Sync {
    fn resolve(&self, spec: &AppSpec) -> Vec<TargetIdentity>;
    /// The display name of a running pid, for the menu.
    fn name_of(&self, pid: i32) -> Option<String>;
}

/// A resolver over a [`Platform`]'s running apps.
pub struct PlatformResolver<P: Platform>(pub Arc<P>);

impl<P: Platform> TargetResolver for PlatformResolver<P> {
    fn resolve(&self, spec: &AppSpec) -> Vec<TargetIdentity> {
        let apps = self.0.running_apps();
        let ident = |a: &fm_ax_api::RunningApp| TargetIdentity {
            pid: a.pid,
            bundle_id: a.bundle_id.clone(),
            name: a.name.clone(),
            path: a.path.clone(),
            containers: a
                .path
                .as_deref()
                .map(|p| self.0.container_bundle_ids(p))
                .unwrap_or_default(),
            ..Default::default()
        };
        match spec {
            AppSpec::Pid(p) => apps.iter().filter(|a| a.pid == *p).map(ident).collect(),
            AppSpec::BundleId(id) => {
                let mut v: Vec<_> = apps
                    .iter()
                    .filter(|a| {
                        a.bundle_id
                            .as_deref()
                            .is_some_and(|b| b.eq_ignore_ascii_case(id))
                    })
                    .map(ident)
                    .collect();
                if v.is_empty() {
                    // Not running (mac_open): the bundle id alone decides.
                    v.push(TargetIdentity {
                        bundle_id: Some(id.clone()),
                        name: id.clone(),
                        ..Default::default()
                    });
                }
                v
            }
            AppSpec::Name(n) => {
                let mut v: Vec<_> = apps
                    .iter()
                    .filter(|a| app_names_match(&a.name, n))
                    .map(ident)
                    .collect();
                if v.is_empty() {
                    v.push(TargetIdentity {
                        name: n.clone(),
                        ..Default::default()
                    });
                }
                v
            }
            // Not running or not: the identity of the bundle at the path, so
            // a refused app named by path is refused before it launches.
            AppSpec::Path(p) => match self.0.bundle_id_at(p) {
                Some(id) => vec![TargetIdentity {
                    bundle_id: Some(id),
                    containers: self.0.container_bundle_ids(p),
                    name: std::path::Path::new(p.trim_end_matches('/'))
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    ..Default::default()
                }],
                None => Vec::new(),
            },
        }
    }

    fn name_of(&self, pid: i32) -> Option<String> {
        self.0
            .running_apps()
            .into_iter()
            .find(|a| a.pid == pid)
            .map(|a| a.name)
    }
}

/// A resolver that knows nothing (launched wrongly, tests).
pub struct NoResolver;

impl TargetResolver for NoResolver {
    fn resolve(&self, _spec: &AppSpec) -> Vec<TargetIdentity> {
        Vec::new()
    }
    fn name_of(&self, _pid: i32) -> Option<String> {
        None
    }
}

/// How the app was started (DESIGN 3.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchInfo {
    pub responsibility: ResponsibilityState,
    pub launched_wrongly: bool,
    /// This instance was started by a relaunch (it carries the marker).
    pub relaunched: bool,
}

/// Which backend the engine runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Live,
    Fake,
    /// Launched wrongly: no engine at all.
    None,
}

impl BackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BackendKind::Live => "live",
            BackendKind::Fake => "fake",
            BackendKind::None => "none",
        }
    }
}

/// Everything the threads share.
pub struct AppState {
    pub variant: Variant,
    pub env: Env,
    pub socket_path: PathBuf,
    /// Whether this process bound the socket file itself. False when
    /// systemd passed it (socket activation): the file is systemd's and
    /// `familiar/quit` must leave it, or later connections fail until the
    /// socket unit restarts.
    pub owns_socket: bool,
    pub launch: LaunchInfo,
    pub backend: BackendKind,
    pub signer: Option<String>,
    pub paused: AtomicBool,
    /// The stop key could not be registered (another app, often a second
    /// copy of Familiar for Mac, holds Control-Option-Command-period): the
    /// menu says so and `familiar/status` reports it for doctor.
    pub stop_key_unavailable: AtomicBool,
    pub accepting: AtomicBool,
    /// True while an accept loop holds the listener.
    pub listening: AtomicBool,
    pub quitting: AtomicBool,
    pub in_flight: AtomicUsize,
    pub sessions: SessionTable,
    pub settings: Arc<SettingsStore>,
    /// The refusal check the dispatcher runs before the engine: the
    /// settings on the Mac, the Linux table in front of them on Linux.
    pub refusals: Arc<dyn Refusals>,
    pub audit: AuditLog,
    pub engine: Arc<dyn EngineApi>,
    pub grants: Arc<dyn GrantsProbe>,
    pub resolver: Arc<dyn TargetResolver>,
    pub ui: Arc<dyn UiSink>,
    pub log: Arc<Logger>,
    /// The last action, for the Recent line.
    pub recent: Mutex<Option<(String, Instant)>>,
    /// Called once the drain after `familiar/quit` is over.
    pub on_quit: Box<dyn Fn() + Send + Sync>,
    /// The client of the browser extension's bridge (M5).
    pub bridge: Arc<crate::bridge::Bridge>,
}

/// The longest `familiar/quit` waits for calls in flight.
pub const DRAIN_LIMIT: Duration = Duration::from_secs(10);

impl AppState {
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub fn set_paused(&self, paused: bool) {
        if paused {
            // The stop key and Pause agents stop a take-over before its next
            // event; every key and button it holds comes up (DESIGN 8.2).
            self.engine.stop_takeover();
        }
        if self.paused.swap(paused, Ordering::SeqCst) != paused {
            self.log.log(if paused {
                "pause: agents paused"
            } else {
                "pause: agents resumed"
            });
            self.ui.send(UiEvent::PauseChanged);
        }
    }

    pub fn recent(&self) -> Option<(String, Duration)> {
        let g = self.recent.lock().unwrap_or_else(|p| p.into_inner());
        g.as_ref().map(|(s, t)| (s.clone(), t.elapsed()))
    }

    pub fn set_recent(&self, line: String) {
        *self.recent.lock().unwrap_or_else(|p| p.into_inner()) = Some((line, Instant::now()));
    }

    /// Ends sessions disconnected for more than 5 minutes: the engine drops
    /// their state and the audit records the end. Returns the ended ids.
    pub fn reap_sessions(&self, now: Instant) -> Vec<SessionId> {
        let gone = self.sessions.expire(now, KEEP_AFTER_DISCONNECT);
        for id in &gone {
            self.engine.end_session(id);
            self.settings.approvals.end_session(id);
            if let Err(e) = self.audit.end_session(id, fm_proto::audit::now_rfc3339()) {
                self.log
                    .log(&format!("audit: cannot end session {id}: {e}"));
            }
            self.log
                .log(&format!("session {id}: ended after 5 minutes disconnected"));
        }
        if !gone.is_empty() {
            self.ui.send(UiEvent::SessionsChanged);
        }
        gone
    }

    /// Stops accepting, waits up to 10 s for calls in flight, then runs
    /// `on_quit`. Returns the number of calls in flight when asked.
    pub fn begin_quit(self: &Arc<Self>) -> usize {
        let n = self.in_flight.load(Ordering::SeqCst);
        if self.quitting.swap(true, Ordering::SeqCst) {
            return n;
        }
        self.accepting.store(false, Ordering::SeqCst);
        // A take-over in flight stops and releases before the drain ends.
        self.engine.stop_takeover();
        self.log
            .log(&format!("quit: requested, {n} call(s) in flight"));
        let st = self.clone();
        std::thread::spawn(move || {
            let deadline = Instant::now() + DRAIN_LIMIT;
            while st.in_flight.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            // Give the quit answer a moment to reach the client.
            std::thread::sleep(Duration::from_millis(150));
            if st.owns_socket {
                crate::socket::remove_socket(&st.socket_path);
            }
            for id in st.sessions.ids() {
                let _ = st.audit.end_session(&id, fm_proto::audit::now_rfc3339());
            }
            st.log.log(&format!(
                "quit: drained ({} call(s) left), exiting",
                st.in_flight.load(Ordering::SeqCst)
            ));
            (st.on_quit)();
        });
        n
    }
}

/// The engine's take-over reports, as UI events.
pub struct TakeoverToUi(pub Arc<dyn UiSink>);

impl TakeoverWatch for TakeoverToUi {
    fn changed(&self, shown: Option<&TakeoverShown>) {
        self.0.send(UiEvent::Takeover(shown.cloned()));
    }
}

impl AppState {
    /// Lists the take-over parameters in `tools/list` while take-over is
    /// not Never in the settings (DECISIONS 20: hidden otherwise), and
    /// tells every connected session when that changed. True when it did.
    pub fn sync_takeover_listing(&self) -> bool {
        let on = self.refusals.takeover_gate() != fm_proto::approval::TakeoverGate::Never;
        let was = fm_proto::tools::set_takeover_listed(on);
        if was != on {
            let n = fm_mcp::Broadcaster::global().tools_list_changed();
            self.log.log(&format!(
                "take-over: {} in tools/list; told {n} session(s)",
                if on { "listed" } else { "hidden" }
            ));
        }
        was != on
    }
}

/// Counts a call in flight for the drain; decrements on drop.
pub struct InFlight<'a>(&'a AtomicUsize);

impl<'a> InFlight<'a> {
    pub fn new(c: &'a AtomicUsize) -> InFlight<'a> {
        c.fetch_add(1, Ordering::SeqCst);
        InFlight(c)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
