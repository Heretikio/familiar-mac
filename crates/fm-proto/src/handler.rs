//! The seams between the MCP layer, the app and the engine (DESIGN 14.1, 20):
//! [`ToolHandler`] (MCP layer to app), [`EngineApi`] (app to engine) and
//! [`Refusals`] (engine to the app's settings).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::audit::{AuditActivation, AuditShot, AuditTarget, ChainStep, Mode};
use crate::errors::{ErrorCode, ToolError};
use crate::ids::SessionId;
use crate::policy::{ActivationRules, RefusalReason, RefusedRules, TargetIdentity};
use crate::results::{ToolOutput, VerdictCode};
use crate::tools::ToolCall;
use crate::wire::HelloKind;

/// Who is on the other end of a session, as the app established it (never
/// what the helper says about itself).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ClientInfo {
    /// "Claude Code in ~/git/foo, via Herdr".
    pub display_name: String,
    pub kind: HelloKind,
    /// The helper's pid.
    pub pid: i32,
    /// The agent's working directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Parent chain from the helper up to the first app bundle.
    #[serde(default)]
    pub chain: Vec<ChainStep>,
}

impl ClientInfo {
    /// A client known only by name (tests, fakes).
    pub fn named(display_name: &str, kind: HelloKind) -> ClientInfo {
        ClientInfo {
            display_name: display_name.to_string(),
            kind,
            pid: std::process::id() as i32,
            cwd: None,
            chain: Vec::new(),
        }
    }
}

/// Where a long call reports progress (`notifications/progress`).
pub trait ProgressSink: Send + Sync {
    /// `progress` counts up; `total` when known; `message` is a short phrase.
    fn progress(&self, progress: f64, total: Option<f64>, message: Option<&str>);
}

/// A sink that drops progress (no progress token, tests).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoProgress;

impl ProgressSink for NoProgress {
    fn progress(&self, _: f64, _: Option<f64>, _: Option<&str>) {}
}

/// Set by `notifications/cancelled`; checked between AX steps and in wait loops.
#[derive(Debug, Default, Clone)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> CancelToken {
        CancelToken::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Everything a call carries besides its arguments.
#[derive(Clone)]
pub struct CallContext {
    pub session: SessionId,
    pub client: Arc<ClientInfo>,
    pub progress: Arc<dyn ProgressSink>,
    pub cancel: CancelToken,
    pub started: Instant,
}

impl CallContext {
    /// A context with no progress sink and a fresh token (tests, CLI).
    pub fn new(session: SessionId, client: Arc<ClientInfo>) -> CallContext {
        CallContext {
            session,
            client,
            progress: Arc::new(NoProgress),
            cancel: CancelToken::new(),
            started: Instant::now(),
        }
    }
}

impl std::fmt::Debug for CallContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallContext")
            .field("session", &self.session)
            .field("client", &self.client.display_name)
            .field("cancelled", &self.cancel.is_cancelled())
            .finish()
    }
}

/// Implemented by the app; called by the MCP layer for each session.
pub trait ToolHandler: Send + Sync {
    /// A validated `tools/call`. Runs on its own thread; may block.
    fn call(&self, ctx: &CallContext, call: ToolCall) -> ToolOutput;
    /// A `familiar/*` admin method (only for CLI sessions): status, quit, ...
    fn admin(&self, ctx: &CallContext, method: &str, params: Value) -> Result<Value, ToolError>;
    /// The connection closed (the app keeps session state 5 minutes).
    fn session_closed(&self, session: &SessionId);
}

/// What the engine reports for the audit line of one call.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct AuditFacts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<AuditTarget>,
    /// `ax-press`, `ax-set-value`, `ax-menu`, ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    pub mode: Mode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<VerdictCode>,
    #[serde(default)]
    pub changes: Vec<String>,
    /// The error code when the output is an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorCode>,
    /// Set when the engine refused the target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<RefusalReason>,
    /// Arguments are a password field's input and must not be written.
    #[serde(default)]
    pub password_input: bool,
    /// The engine read the element `mac_set_value` or `mac_type` writes to
    /// and it is not a password field. Until it says so, the text of those
    /// calls is recorded by length only (fail closed: a call that failed
    /// before the check may have been aimed at a password field).
    #[serde(default)]
    pub text_target_checked: bool,
    /// The step needed its app in front (DECISIONS 25): whether it was
    /// brought forward and whether focus went back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation: Option<AuditActivation>,
    /// The screenshot the call returned (M3): size and hash, never the
    /// image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<AuditShot>,
}

/// The engine's answer to one call.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineResult {
    pub output: ToolOutput,
    pub audit: AuditFacts,
}

impl EngineResult {
    /// An error result with matching audit facts.
    pub fn error(e: ToolError) -> EngineResult {
        EngineResult {
            audit: AuditFacts {
                error: Some(e.code),
                ..AuditFacts::default()
            },
            output: ToolOutput::error(&e),
        }
    }
}

/// Implemented by the engine; called by the app's dispatcher after policy.
pub trait EngineApi: Send + Sync {
    fn run(&self, ctx: &CallContext, call: &ToolCall) -> EngineResult;
    /// The session's state may be dropped (refs, snapshots).
    fn end_session(&self, session: &SessionId);
    /// The silent Accessibility check, as the app process sees it.
    fn ax_trusted(&self) -> bool;
    /// The app a call will act on, worked out before it runs and without
    /// touching accessibility (refs, window ids, the `app` argument, the
    /// session's last window), so an ask mode can name it in the prompt
    /// (M4). `None` when the engine cannot tell beforehand.
    fn approval_target(
        &self,
        _ctx: &CallContext,
        _aim: &crate::approval::AimArgs,
    ) -> Option<TargetIdentity> {
        None
    }
    /// The element a ref in `aim` names, from the session's refs as last
    /// read (no accessibility call), so an ask mode can tell a menu item or
    /// a close button and show it in the prompt. `None` when there is no
    /// ref or it is unknown.
    fn aim_element(
        &self,
        _ctx: &CallContext,
        _aim: &crate::approval::AimArgs,
    ) -> Option<crate::approval::AimedElement> {
        None
    }
    /// [`EngineApi::run`] for a call an ask mode approved for `approved`:
    /// when the call names no target and the engine picks its default
    /// window, that window must belong to the approved app (another window
    /// of it, if the remembered one closed), never another app the person
    /// was not asked about. The default ignores `approved`.
    fn run_approved(
        &self,
        ctx: &CallContext,
        call: &ToolCall,
        _approved: Option<&TargetIdentity>,
    ) -> EngineResult {
        self.run(ctx, call)
    }
    /// Stops a take-over in progress (DESIGN 8.2: the stop key, Pause
    /// agents, quitting): the step stops before its next event, every key
    /// and button it holds comes up, and the lease ends. The default does
    /// nothing (an engine without take-over).
    fn stop_takeover(&self) {}
    /// Where the engine reports the take-over lease (the indicator). The
    /// default reports nowhere.
    fn set_takeover_watch(&self, _watch: Arc<dyn TakeoverWatch>) {}
    /// At start: brings up the keys and buttons a take-over left down when
    /// the app last ended without cleaning up (a crash). A log line when
    /// there was something to bring up.
    fn recover_takeover(&self) -> Option<String> {
        None
    }
    /// A batch starts for the session: a take-over lease one of its steps
    /// takes is held until [`EngineApi::batch_ended`] (DESIGN 8.2: "held
    /// for the call or the whole batch").
    fn batch_started(&self, _ctx: &CallContext) {}
    /// The batch is over (every path, also an error or a panic).
    fn batch_ended(&self, _ctx: &CallContext) {}
    /// `familiar/browser/window` (M5): the browser window that holds a tab,
    /// and the native dialogs over it. No ask mode judges it: the browser
    /// extension's own permissions govern browser calls. The default: not
    /// supported here.
    fn browser_window(
        &self,
        ctx: &CallContext,
        target: &crate::browser::BrowserTarget,
    ) -> Result<(crate::browser::WindowAnswer, AuditFacts), ToolError> {
        let _ = (ctx, target);
        Err(ToolError::new(
            ErrorCode::Internal,
            "this engine does not answer familiar/browser/window.",
        ))
    }
    /// `familiar/browser/input` (M5): one click, scroll or keystroke for a
    /// tab, as a tool result with a verdict. The default: not supported.
    fn browser_input(&self, ctx: &CallContext, args: &crate::browser::InputArgs) -> EngineResult {
        let _ = (ctx, args);
        EngineResult::error(ToolError::new(
            ErrorCode::Internal,
            "this engine does not answer familiar/browser/input.",
        ))
    }
}

/// What the take-over indicator shows while a session holds the lease
/// (DESIGN 8.2, 13).
#[derive(Debug, Clone, PartialEq)]
pub struct TakeoverShown {
    pub session: SessionId,
    /// "Claude Code in ~/git/foo".
    pub client: String,
    /// The app the lease is scoped to.
    pub app: String,
    /// The display the app's window is on, `[x, y, w, h]` in global
    /// top-left points, for the screen border.
    pub display: Option<[f64; 4]>,
}

/// Implemented by the app: the menu bar state, the pill and the border.
pub trait TakeoverWatch: Send + Sync {
    /// The lease was taken or moved to another app (`Some`), or ended
    /// (`None`). Called on the engine's thread; must not block.
    fn changed(&self, shown: Option<&TakeoverShown>);
}

/// Implemented by the app from its settings; called by the engine for every target.
pub trait Refusals: Send + Sync {
    fn check(&self, target: &TargetIdentity) -> Option<RefusalReason>;
    /// Whether a step may bring its app forward, and the user-idle
    /// threshold (DECISIONS 25). Read at each such step, so a settings
    /// change applies to the next one.
    fn activation(&self) -> ActivationRules {
        ActivationRules::default()
    }
    /// Whether screenshots are allowed (DESIGN 11.2 "Screenshots", on by
    /// default once Screen Recording is granted). Read at each screenshot.
    fn screenshots_allowed(&self) -> bool {
        true
    }
    /// Extra (app id, label) pairs this check refuses, matched by name for
    /// an app that is not running yet (so opening it is refused before it
    /// starts). Empty by default: the Mac's list comes from the settings.
    fn refused_names(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// The take-over gate (DESIGN 11.2): Allowed, AskFirst or Never. Read
    /// at each take-over, so a settings change applies to the next one.
    /// The default is Never: without a settings store that says otherwise,
    /// nothing takes the real mouse and keyboard.
    fn takeover_gate(&self) -> crate::approval::TakeoverGate {
        crate::approval::TakeoverGate::Never
    }
    /// Asks the person before a take-over when the gate is AskFirst (the
    /// engine calls this right before it takes the lease). `Ok` means go
    /// ahead; the error is `denied` or `permission_required` (no answer
    /// within 30 s). The default cannot ask, so it refuses: the prompts
    /// come with the settings package.
    fn ask_takeover(
        &self,
        _ctx: &CallContext,
        _app: Option<&TargetIdentity>,
        _what: &str,
    ) -> Result<(), ToolError> {
        Err(ToolError::new(
            ErrorCode::PermissionRequired,
            format!(
                "take-over is set to ask first, and this build of {} cannot ask yet, so nothing was done.",
                crate::os::PRODUCT
            ),
        ))
    }
    /// The password field setting (DESIGN 11.2): whether an agent may type
    /// into a password field (never read it). Off by default.
    fn password_typing_allowed(&self) -> bool {
        false
    }
    /// "Restore focus and cursor after take-over" (DESIGN 11.2, on by
    /// default): give the frontmost app back and put the cursor back.
    fn restore_after_takeover(&self) -> bool {
        true
    }
    /// The approval mode in force, in words for the `mac_context` header
    /// (DESIGN 11.2): "automatic", "ask once per app" or "ask every time".
    /// The default (no settings store) is automatic.
    fn approval_words(&self) -> &'static str {
        "automatic"
    }
}

impl Refusals for RefusedRules {
    fn check(&self, target: &TargetIdentity) -> Option<RefusalReason> {
        RefusedRules::check(self, target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_token_is_shared() {
        let t = CancelToken::new();
        let t2 = t.clone();
        assert!(!t2.is_cancelled());
        t.cancel();
        assert!(t2.is_cancelled());
    }

    #[test]
    fn refused_rules_are_a_refusals() {
        let r: Arc<dyn Refusals> = Arc::new(RefusedRules::defaults());
        let t = TargetIdentity {
            pid: 1,
            bundle_id: Some("com.apple.keychainaccess".into()),
            name: "Keychain Access".into(),
            ..Default::default()
        };
        assert!(r.check(&t).is_some());
    }

    #[test]
    fn engine_error_result_fills_audit() {
        let r = EngineResult::error(ToolError::stub("fm-engine"));
        assert!(r.output.is_error);
        assert_eq!(r.audit.error, Some(ErrorCode::Internal));
        let ctx = CallContext::new(
            SessionId::generate(),
            Arc::new(ClientInfo::named("test", HelloKind::Cli)),
        );
        ctx.progress.progress(1.0, None, Some("x"));
        assert!(format!("{ctx:?}").contains("test"));
    }
}
