//! The engine: tree walk, shaping, refs, find, actions and verdicts, generic
//! over the AX traits (DESIGN 6, 7, 19.5, 20.4). It never sees objc2: every
//! system call goes through [`AxBackend`], [`Platform`] and [`Clock`], so the
//! whole engine is tested against FakeAx, FakePlatform and FakeClock.
//!
//! Threads: [`EngineApi::run`] is called on the caller's thread. Every AX
//! call for one app runs on that app's worker thread (pid plus start time),
//! so calls to one app are serialized and different apps run in parallel.
//! Waits between polls happen on the caller's thread, on the Clock.

mod act;
mod activate;
mod aim;
mod browser;
mod computer;
mod context;
mod coord;
mod counter;
mod diff;
mod elsewhere;
mod enable;
mod find;
mod frames;
pub mod geometry;
mod keys;
mod marks;
mod menu;
mod paging;
mod password;
mod quit;
mod read;
mod refs;
mod resolve;
mod roles;
pub mod screenshot;
mod settle;
mod shape;
mod table;
mod takeover;
mod takeover_steps;
mod target;
mod wait;
mod walk;
mod window;
mod worker;

use fm_proto::os::localize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use fm_ax_api::{AxBackend, AxErr, Clock, Platform};
use fm_proto::audit::AuditTarget;
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{AuditFacts, CallContext, EngineApi, EngineResult, Refusals};
use fm_proto::ids::SessionId;
use fm_proto::results::ToolOutput;
use fm_proto::tools::ToolCall;

use crate::counter::RefCounter;
use crate::refs::{AppKey, RefStore};
use crate::worker::{JobError, Workers};

/// Limits and timings. The defaults are the design's; tests shrink some.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Longest a caller waits for one AX job on an app's worker (real time).
    pub ax_deadline: Duration,
    /// A worker with nothing to do for this long exits (real time).
    pub worker_idle: Duration,
    /// The AX messaging timeout set on every app, in seconds.
    pub messaging_timeout: f32,
    /// Refs held per session before the oldest windows are evicted.
    pub ref_cap: usize,
    /// Raw elements read per walk.
    pub max_raw: usize,
    /// Time per walk, on the Clock.
    pub walk_budget: Duration,
    /// How long an action's effect is polled for, on the Clock.
    pub verify_window: Duration,
    /// Poll interval for verdicts and `mac_wait_for`, on the Clock.
    pub poll: Duration,
    /// How long `mac_open` waits for a first window, on the Clock.
    pub open_wait: Duration,
    /// Another session's action on the same app within this is noted.
    pub recent_window: Duration,
    /// Where the ref high-water mark is kept between runs, so a new run
    /// never hands out a number an earlier run gave out. `None`: numbers
    /// start at 1 every time (tests).
    pub ref_file: Option<PathBuf>,
    /// After an action, how long an app must send no AX notification before
    /// its window is checked (M2 settle), on the Clock.
    pub settle_quiet: Duration,
    /// How often a settle or `mac_wait_for` looks for notifications, on the
    /// Clock.
    pub settle_tick: Duration,
    /// How long a step that brought its app forward waits for the app to be
    /// frontmost, and then for the item to be enabled (DECISIONS 25), on
    /// the Clock.
    pub activate_wait: Duration,
    /// How often that wait checks, on the Clock.
    pub activate_poll: Duration,
    /// A Chromium or Electron app whose tree Familiar switched on and that
    /// no call has used for this long gets it switched off again (checked
    /// when any app's windows are resolved), on the Clock.
    pub tree_idle: Duration,
    /// How long `mac_quit` watches for the app to go away, on the Clock.
    pub quit_wait: Duration,
    /// Where `save_to_disk` screenshots go (one folder per session). `None`:
    /// the folder the app set with [`screenshot::set_shots_root`].
    pub shots_dir: Option<PathBuf>,
    /// How long a session waits for the take-over lease another holds
    /// before `takeover_busy` (DESIGN 8.2: 10 s), on the Clock.
    pub takeover_wait: Duration,
    /// A take-over lease's time budget (one call, or one batch), on the
    /// Clock.
    pub takeover_budget: Duration,
    /// How long the indicator shows before the first take-over event, on
    /// the Clock.
    pub takeover_show: Duration,
    /// The pause after each take-over event, on the Clock.
    pub takeover_gap: Duration,
    /// Where the keys and buttons a take-over holds down are written
    /// before each down (the app's state folder), so a crash is cleaned up
    /// at the next start. `None`: not written (tests that do not need it).
    pub takeover_pressed: Option<PathBuf>,
}

/// The pressed-keys file's name (`EngineConfig::takeover_pressed`).
pub use takeover::PRESSED_FILE as TAKEOVER_PRESSED_FILE;

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            ax_deadline: Duration::from_secs(8),
            worker_idle: Duration::from_secs(60),
            messaging_timeout: 2.0,
            ref_cap: 20_000,
            max_raw: 3_000,
            walk_budget: Duration::from_secs(3),
            verify_window: Duration::from_millis(1500),
            poll: Duration::from_millis(250),
            open_wait: Duration::from_secs(15),
            recent_window: Duration::from_secs(30),
            ref_file: None,
            settle_quiet: Duration::from_millis(150),
            settle_tick: Duration::from_millis(25),
            activate_wait: Duration::from_secs(1),
            activate_poll: Duration::from_millis(50),
            tree_idle: Duration::from_secs(600),
            quit_wait: Duration::from_secs(5),
            shots_dir: None,
            takeover_wait: Duration::from_secs(10),
            takeover_budget: Duration::from_secs(60),
            takeover_show: Duration::from_millis(150),
            takeover_gap: Duration::from_millis(10),
            takeover_pressed: None,
        }
    }
}

/// One agent session's state.
pub(crate) struct Session<E> {
    pub refs: RefStore<E>,
    /// The window this session last used: app and window handle.
    pub last: Option<(AppKey, E)>,
    /// That window's CG window id, when it was matched to one: lets the
    /// approval step tell it closed without an accessibility call.
    pub last_cg: Option<u32>,
    /// The last reads of the most recent windows, for `mac_read diff`.
    pub reads: crate::diff::ReadMemory<E>,
    /// A one-shot CLI session (`familiar-mac call`): its end does not
    /// switch trees off, since the next call is likely a new session.
    pub cli: bool,
    /// The session's screenshots `s<n>` and their frames (DESIGN 9.2).
    pub frames: crate::frames::Frames,
    /// The marks of the session's latest marked screenshot: its id and
    /// each mark's number with its ref, so a mark number sent as a ref is
    /// answered with the ref it stands for.
    pub marks: Option<(u64, Vec<(usize, String)>)>,
}

impl<E> Default for Session<E> {
    fn default() -> Self {
        Session {
            refs: RefStore::default(),
            last: None,
            last_cg: None,
            reads: crate::diff::ReadMemory::default(),
            cli: false,
            frames: crate::frames::Frames::default(),
            marks: None,
        }
    }
}

pub(crate) struct State<E> {
    pub sessions: HashMap<SessionId, Session<E>>,
    /// Which sessions acted on which app, and when (on the Clock).
    pub recent: HashMap<AppKey, Vec<(SessionId, Instant)>>,
    /// Chromium and Electron tree switching, once per app process.
    pub enabled: HashMap<AppKey, enable::Switch>,
}

/// The engine over one backend, platform and clock.
pub struct Engine<B: AxBackend, P: Platform, C: Clock> {
    pub(crate) backend: Arc<B>,
    pub(crate) platform: Arc<P>,
    pub(crate) clock: Arc<C>,
    pub(crate) refusals: Arc<dyn Refusals>,
    /// Sessions and apps where background key events did not work
    /// (`mac_context` shows `background=unreliable`).
    pub(crate) key_failures: Mutex<std::collections::HashSet<(SessionId, AppKey)>>,
    pub(crate) cfg: EngineConfig,
    pub(crate) state: Mutex<State<B::El>>,
    pub(crate) workers: Workers,
    /// Ref numbers count up across every session and every run and are
    /// never reused.
    pub(crate) next_ref: RefCounter,
    /// One AX notification subscription per app (M2 settle).
    pub(crate) observers: settle::Observers<B::El>,
    /// The take-over lease, the stop counter and the indicator (M3).
    pub(crate) takeovers: takeover::Takeovers,
}

/// An error plus whatever the audit should still record (boxed: results
/// stay small on the happy path).
#[derive(Debug)]
pub(crate) struct Fail {
    pub err: ToolError,
    pub audit: Box<AuditFacts>,
    /// The step has a take-over route: a retry with `takeover: true` can
    /// do it, so the answer gets a retry line while take-over is on.
    pub takeover_route: bool,
}

impl From<ToolError> for Fail {
    fn from(err: ToolError) -> Fail {
        Fail::new(err, AuditFacts::default())
    }
}

impl Fail {
    pub fn new(err: ToolError, audit: AuditFacts) -> Fail {
        Fail {
            err,
            audit: Box::new(audit),
            takeover_route: false,
        }
    }

    /// Marks a `needs_takeover` whose step a retry with `takeover: true`
    /// can do.
    pub fn routable(mut self) -> Fail {
        self.takeover_route = true;
        self
    }

    pub fn with_target(mut self, t: Option<AuditTarget>) -> Fail {
        if self.audit.target.is_none() {
            self.audit.target = t;
        }
        self
    }
}

/// A successful call: the text and the audit facts.
pub(crate) struct Done {
    pub text: String,
    pub audit: AuditFacts,
}

pub(crate) type Res<T> = Result<T, Fail>;

pub(crate) fn err(code: ErrorCode, msg: impl Into<String>) -> Fail {
    Fail::from(ToolError::new(code, msg))
}

/// The `screen_locked` error (DESIGN 6.4).
pub(crate) fn screen_locked_error() -> ToolError {
    ToolError::new(
        ErrorCode::ScreenLocked,
        localize(
            "the Mac's screen is locked; accessibility reads return nothing useful until it is unlocked.",
        ),
    )
}

/// The catalogue error for an AX error while working on `what`.
pub(crate) fn ax_error(e: AxErr, what: &str) -> ToolError {
    let code = fm_ax_api::ax_err_to_code(e);
    let msg = match e {
        AxErr::CannotComplete => format!("{what} did not answer in time."),
        AxErr::ApiDisabled => {
            localize("Accessibility is not granted to Familiar for Mac.").to_string()
        }
        AxErr::InvalidElement => format!("the element in {what} no longer exists."),
        AxErr::NotImplemented => format!("{what} does not expose an accessibility tree."),
        AxErr::AttributeUnsupported | AxErr::ActionUnsupported => {
            format!("{what} does not support that through accessibility.")
        }
        AxErr::IllegalArgument => format!("{what} refused the value as illegal."),
        AxErr::NoValue | AxErr::Failure(_) => {
            format!("accessibility failed in {what}: {e}.")
        }
        AxErr::Refused => format!(
            "{what}: that action is on the refused list (it can delete, format or quit), so it was not sent."
        ),
    };
    ToolError::new(code, msg)
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    pub fn new(
        backend: Arc<B>,
        platform: Arc<P>,
        clock: Arc<C>,
        refusals: Arc<dyn Refusals>,
    ) -> Self {
        Engine::with_config(backend, platform, clock, refusals, EngineConfig::default())
    }

    pub fn with_config(
        backend: Arc<B>,
        platform: Arc<P>,
        clock: Arc<C>,
        refusals: Arc<dyn Refusals>,
        cfg: EngineConfig,
    ) -> Self {
        // Process-wide, so it covers every app handle and child element the
        // workers create later (DESIGN 6.3: 2 s).
        backend.set_timeout(cfg.messaging_timeout);
        let workers = Workers::new(cfg.worker_idle);
        let next_ref = match &cfg.ref_file {
            Some(p) => RefCounter::persisted(p),
            None => RefCounter::in_memory(),
        };
        Engine {
            backend,
            platform,
            clock,
            refusals,
            key_failures: Mutex::new(std::collections::HashSet::new()),
            cfg,
            state: Mutex::new(State {
                sessions: HashMap::new(),
                recent: HashMap::new(),
                enabled: HashMap::new(),
            }),
            workers,
            next_ref,
            observers: settle::Observers::default(),
            takeovers: takeover::Takeovers::default(),
        }
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, State<B::El>> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Runs `f` on the session's state, creating it.
    pub(crate) fn with_session<R>(
        &self,
        s: &SessionId,
        f: impl FnOnce(&mut Session<B::El>) -> R,
    ) -> R {
        let mut st = self.lock();
        f(st.sessions.entry(s.clone()).or_default())
    }

    pub(crate) fn next_number(&self) -> u64 {
        self.next_ref.next()
    }

    /// Runs `f` on the app's worker and waits up to the deadline.
    pub(crate) fn ax<R: Send + 'static>(
        &self,
        app: &AppKey,
        what: &str,
        f: impl FnOnce(&B, &C) -> R + Send + 'static,
    ) -> Result<R, ToolError> {
        self.ax_submit(app, f).wait_for(self.cfg.ax_deadline, what)
    }

    /// Queues `f` on the app's worker without waiting.
    pub(crate) fn ax_submit<R: Send + 'static>(
        &self,
        app: &AppKey,
        f: impl FnOnce(&B, &C) -> R + Send + 'static,
    ) -> PendingAx<R> {
        let b = self.backend.clone();
        let c = self.clock.clone();
        PendingAx(self.workers.submit(*app, || {}, move || f(&b, &c)))
    }

    /// The `permission_missing` error when Accessibility is not granted,
    /// and `screen_locked` while the screen is locked.
    pub(crate) fn need_trust(&self) -> Res<()> {
        if !self.backend.trusted() {
            return Err(err(
                ErrorCode::PermissionMissing,
                localize(
                    "Accessibility is not granted to Familiar for Mac, so it cannot read or act on apps.",
                ),
            ));
        }
        self.need_unlocked()
    }

    /// `screen_locked` while the platform says the screen is locked: every
    /// AX read then answers with the application element itself, so a walk
    /// would only loop to its cap (DESIGN 6.4).
    pub(crate) fn need_unlocked(&self) -> Res<()> {
        if self.platform.screen_locked() == Some(true) {
            return Err(Fail::from(screen_locked_error()));
        }
        Ok(())
    }

    /// A `needs_takeover` whose step has a take-over route, from a call
    /// without `takeover: true`: while take-over is on, the details end with
    /// the exact retry; while it is off in settings, the message says so.
    fn with_takeover_retry(&self, call: &ToolCall, mut f: Fail) -> Fail {
        if !f.takeover_route || f.err.code != ErrorCode::NeedsTakeover || call.takeover() {
            return f;
        }
        if self.takeover_available() {
            if let Some(retry) = call.with_takeover() {
                let line = format!(
                    "Retry with take-over: {} {}",
                    fm_proto::os::listed_tool(retry.name()),
                    retry.args_json()
                );
                f.err.details = Some(match f.err.details.take() {
                    Some(d) => format!("{d}\n{line}"),
                    None => line,
                });
            }
        } else if self.refusals.takeover_gate() == fm_proto::approval::TakeoverGate::Never {
            f.err.message.push_str(&format!(
                " Take-over (the real mouse and keyboard) is off in {}'s settings.",
                fm_proto::os::PRODUCT
            ));
        }
        f
    }

    fn dispatch(&self, ctx: &CallContext, call: &ToolCall) -> Res<Done> {
        match call {
            ToolCall::Context(a) => self.mac_context(ctx, a),
            ToolCall::Open(a) => self.mac_open(ctx, a),
            ToolCall::Read(a) => self.mac_read(ctx, a),
            ToolCall::Find(a) => self.mac_find(ctx, a),
            ToolCall::GetText(a) => self.mac_get_text(ctx, a),
            ToolCall::Press(a) => self.mac_press(ctx, a),
            ToolCall::SetValue(a) => self.mac_set_value(ctx, a),
            ToolCall::Type(a) => self.mac_type(ctx, a),
            ToolCall::Key(a) => self.mac_key(ctx, a),
            ToolCall::Menu(a) => self.mac_menu(ctx, call, a),
            ToolCall::MenuList(a) => self.mac_menu_list(ctx, call, a),
            ToolCall::Window(a) => self.mac_window(ctx, a),
            ToolCall::Quit(a) => self.mac_quit(ctx, a),
            ToolCall::WaitFor(a) => self.mac_wait_for(ctx, a),
            ToolCall::Computer(a) => self.mac_computer(ctx, a).map(|s| s.done),
            ToolCall::Batch(_) => Err(err(
                ErrorCode::InvalidArgs,
                localize("mac_batch runs in the dispatcher, not the engine."),
            )),
        }
    }
}

/// A queued AX job.
pub(crate) struct PendingAx<R>(worker::Pending<R>);

impl<R> PendingAx<R> {
    pub fn wait_for(self, deadline: Duration, what: &str) -> Result<R, ToolError> {
        match self.0.wait(deadline) {
            Ok(r) => Ok(r),
            Err(JobError::Deadline) => Err(ToolError::new(
                ErrorCode::AxTimeout,
                format!(
                    "{what} did not answer within {}.",
                    fm_proto::results::seconds(deadline)
                ),
            )),
            Err(JobError::Panicked(m)) => Err(ToolError::new(
                ErrorCode::Internal,
                format!("the engine failed while working on {what}: {m}."),
            )),
        }
    }
}

impl<B: AxBackend, P: Platform, C: Clock> EngineApi for Engine<B, P, C> {
    fn run(&self, ctx: &CallContext, call: &ToolCall) -> EngineResult {
        if ctx.client.kind == fm_proto::wire::HelloKind::Cli {
            self.lock()
                .sessions
                .entry(ctx.session.clone())
                .or_default()
                .cli = true;
        }
        // mac_computer alone returns images besides its text.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match call {
            ToolCall::Computer(a) => self.mac_computer(ctx, a),
            _ => self.dispatch(ctx, call).map(computer::Shown::from),
        }));
        let r = r.unwrap_or_else(|_| {
            Err(err(
                ErrorCode::Internal,
                format!("the engine failed while running {}.", call.name()),
            ))
        });
        match r {
            Ok(s) => EngineResult {
                output: ToolOutput {
                    images: s.images,
                    ..ToolOutput::text(s.done.text).capped()
                },
                audit: s.done.audit,
            },
            Err(f) => {
                let f = self.with_takeover_retry(call, f);
                let mut audit = *f.audit;
                audit.error = Some(f.err.code);
                EngineResult {
                    output: ToolOutput::error(&f.err).capped(),
                    audit,
                }
            }
        }
    }

    fn stop_takeover(&self) {
        self.stop_all_takeovers();
    }

    fn set_takeover_watch(&self, watch: Arc<dyn fm_proto::handler::TakeoverWatch>) {
        self.set_watch(watch);
    }

    fn recover_takeover(&self) -> Option<String> {
        self.recover_pressed()
    }

    fn batch_started(&self, ctx: &CallContext) {
        self.batch_begins(&ctx.session);
    }

    fn batch_ended(&self, ctx: &CallContext) {
        self.batch_ends(&ctx.session);
    }

    fn end_session(&self, session: &SessionId) {
        self.takeover_session_ended(session);
        let cli = {
            let mut st = self.lock();
            let cli = st.sessions.remove(session).is_some_and(|s| s.cli);
            for v in st.recent.values_mut() {
                v.retain(|(s, _)| s != session);
            }
            cli
        };
        // Trees Familiar switched on in apps no agent session works in any
        // more (a one-shot CLI call leaves them to the idle timeout).
        if !cli {
            self.restore_unused_trees();
        }
        self.key_failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(s, _)| s != session);
    }

    fn ax_trusted(&self) -> bool {
        self.backend.trusted()
    }

    fn approval_target(
        &self,
        ctx: &CallContext,
        aim: &fm_proto::approval::AimArgs,
    ) -> Option<fm_proto::policy::TargetIdentity> {
        self.aim_target(ctx, aim)
    }

    fn aim_element(
        &self,
        ctx: &CallContext,
        aim: &fm_proto::approval::AimArgs,
    ) -> Option<fm_proto::approval::AimedElement> {
        self.aimed_element(ctx, aim)
    }

    fn run_approved(
        &self,
        ctx: &CallContext,
        call: &ToolCall,
        approved: Option<&fm_proto::policy::TargetIdentity>,
    ) -> EngineResult {
        let _pin = aim::ApprovedPin::set(approved);
        self.run(ctx, call)
    }

    fn browser_window(
        &self,
        _ctx: &CallContext,
        target: &fm_proto::browser::BrowserTarget,
    ) -> Result<(fm_proto::browser::WindowAnswer, AuditFacts), ToolError> {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.browser_window_answer(target)
        }))
        .unwrap_or_else(|_| {
            Err(err(
                ErrorCode::Internal,
                "the engine failed while matching the browser window.",
            ))
        });
        r.map_err(|f| f.err)
    }

    fn browser_input(
        &self,
        ctx: &CallContext,
        args: &fm_proto::browser::InputArgs,
    ) -> EngineResult {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.browser_input_run(ctx, args)
        }))
        .unwrap_or_else(|_| {
            Err(err(
                ErrorCode::Internal,
                "the engine failed while acting on the browser tab.",
            ))
        });
        match r {
            Ok(d) => EngineResult {
                output: ToolOutput::text(d.text).capped(),
                audit: d.audit,
            },
            Err(f) => {
                let mut audit = *f.audit;
                audit.error = Some(f.err.code);
                EngineResult {
                    output: ToolOutput::error(&f.err).capped(),
                    audit,
                }
            }
        }
    }
}
