//! The app's [`ToolHandler`]: the policy order of DESIGN 11.6 as M1 needs
//! it, then the engine, then one audit line and a UI event.
//!
//! Order: quitting (a call that arrives during the quit drain is not
//! started, so the drain waits only for calls already running); launched
//! wrongly (launch_error); paused; refused target (the `app`
//! argument, checked here before the engine; the engine checks every target
//! again, hit-test results included); secure input and password fields (the
//! engine); take-over (the engine decides: only a step that really needs the
//! real mouse and keyboard takes the lease, after the take-over gate and,
//! for Ask first, the prompt; `takeover: true` on its own changes nothing);
//! admission and approval (M4, `gate.rs`: the client program, then the ask
//! mode; automatic by default); act.

use fm_proto::os::localize;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::Instant;

use fm_proto::audit::{AuditRecord, Decision, now_rfc3339, result_field};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{AuditFacts, CallContext, EngineResult, ToolHandler};
use fm_proto::ids::{AppSpec, SessionId};
use fm_proto::policy::{FIXED_BUNDLE_IDS, RefusalReason, TargetIdentity};
use fm_proto::results::ToolOutput;
use fm_proto::text::app_names_match;
use fm_proto::tools::ToolCall;
use fm_proto::wire::HelloKind;
use serde_json::Value;

use crate::redact::{TypedText, cut, redact_args_as, redact_text};
use crate::state::{AppState, InFlight, UiEvent};
use crate::status::status_json;

pub struct Dispatcher {
    pub state: Arc<AppState>,
}

/// The gates every call passes first, tool calls and browser methods
/// alike: quitting, launched wrongly, paused.
pub(crate) fn gate_error(st: &AppState) -> Option<ToolError> {
    if st.quitting.load(std::sync::atomic::Ordering::SeqCst) {
        return Some(ToolError::new(
            ErrorCode::AppNotRunning,
            localize("Familiar for Mac is quitting, so this call was not made."),
        ));
    }
    if st.launch.launched_wrongly {
        return Some(ToolError::new(
            ErrorCode::LaunchError,
            localize(
                "Familiar for Mac is charged to another process (it was not started by LaunchServices), so it does not act.",
            ),
        ));
    }
    if st.is_paused() {
        // Linux has no menu: the person paused with the command line or a
        // signal.
        let msg = if st.ui.has_menu() {
            localize("the user paused all agents from the Familiar for Mac menu.").into_owned()
        } else {
            format!("the user paused all agents in {}.", fm_proto::os::PRODUCT)
        };
        return Some(ToolError::new(ErrorCode::Paused, msg));
    }
    None
}

impl Dispatcher {
    pub fn new(state: Arc<AppState>) -> Dispatcher {
        Dispatcher { state }
    }

    /// The policy steps before the engine: `Some` is the decided answer.
    pub(crate) fn policy(&self, call: &ToolCall) -> Option<(Decision, EngineResult)> {
        let st = &self.state;
        if let Some(e) = gate_error(st) {
            return Some((Decision::Denied, EngineResult::error(e)));
        }
        if let Some(reason) = self.refused_target(call) {
            let mut r = EngineResult::error(reason.to_error());
            r.audit.refused = Some(reason);
            return Some((Decision::Refused, r));
        }
        None
    }

    /// The refusal of the call's `app` argument, if any (mac_context only
    /// filters by app, so it is never refused here). mac_quit may quit an
    /// app of the removable list (DECISIONS 28), so only a fixed entry
    /// refuses it here; the engine checks again.
    pub(crate) fn refused_target(&self, call: &ToolCall) -> Option<RefusalReason> {
        if matches!(call, ToolCall::Context(_)) {
            return None;
        }
        let why = self.refused_by_app_arg(call);
        if matches!(call, ToolCall::Quit(_)) {
            return why.filter(|w| !w.allows_close_and_quit());
        }
        why
    }

    fn refused_by_app_arg(&self, call: &ToolCall) -> Option<RefusalReason> {
        let args = call.args_json();
        let app = args.get("app")?.as_str()?;
        let spec = AppSpec::parse(app);
        let by_target = self
            .state
            .resolver
            .resolve(&spec)
            .iter()
            .find_map(|t| self.state.refusals.check(t));
        if by_target.is_some() {
            return by_target;
        }
        // An app that is not running is known only by name: match the names
        // on the list too, so mac_open "Passwords" is refused before it starts.
        let AppSpec::Name(name) = &spec else {
            return None;
        };
        let rules = self.state.settings.effective().refused;
        let listed = rules
            .apps
            .iter()
            .map(|a| (a.bundle_id.clone(), a.label.clone()))
            .chain(
                FIXED_BUNDLE_IDS
                    .iter()
                    .map(|(id, label)| (id.to_string(), label.to_string())),
            );
        for (id, label) in listed {
            if app_names_match(&label, name) {
                let t = TargetIdentity {
                    bundle_id: Some(id),
                    name: name.clone(),
                    ..Default::default()
                };
                return rules.check(&t);
            }
        }
        // The system's own table (the Linux password managers and fixed
        // entries), checked by the same refusal as a running app.
        for (id, label) in self.state.refusals.refused_names() {
            if app_names_match(&label, name) || app_names_match(&id, name) {
                let t = TargetIdentity {
                    bundle_id: Some(id),
                    name: name.clone(),
                    ..Default::default()
                };
                return self.state.refusals.check(&t);
            }
        }
        None
    }

    fn run_engine(
        &self,
        ctx: &CallContext,
        call: &ToolCall,
        approved: Option<&TargetIdentity>,
    ) -> EngineResult {
        let engine = self.state.engine.clone();
        match catch_unwind(AssertUnwindSafe(|| {
            engine.run_approved(ctx, call, approved)
        })) {
            Ok(r) => r,
            Err(p) => {
                let what = p
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| p.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "panic".into());
                self.state
                    .log
                    .log(&format!("engine: panic in {}: {what}", call.name()));
                EngineResult::error(ToolError::new(
                    ErrorCode::Internal,
                    format!("the engine failed while running {}: {what}", call.name()),
                ))
            }
        }
    }

    pub(crate) fn audit_line(
        &self,
        ctx: &CallContext,
        call: &ToolCall,
        decision: Decision,
        r: &EngineResult,
        started: Instant,
    ) {
        let st = &self.state;
        let facts: &AuditFacts = &r.audit;
        let error = facts.error.or_else(|| {
            r.output
                .is_error
                .then(|| error_code_of(&r.output.text))
                .flatten()
        });
        // Typed text of a write to a field that was never checked (the
        // call failed before the engine read the field) is recorded by
        // length only: it may have been aimed at a password field.
        let typed = if facts.password_input {
            TypedText::Password
        } else if matches!(
            call,
            ToolCall::SetValue(_) | ToolCall::Type(_) | ToolCall::Key(_) | ToolCall::Computer(_)
        ) && !facts.text_target_checked
        {
            TypedText::LengthOnly
        } else if matches!(call, ToolCall::Batch(_)) {
            // The batch's own line (refused before any step ran): its
            // steps' typed text never reached a checked field.
            TypedText::LengthOnly
        } else {
            TypedText::Keep
        };
        let mut args = redact_args_as(&call.args_json(), typed);
        let mut changes: Vec<String> = facts.changes.iter().map(|c| redact_text(c)).collect();
        let mut summary = call.action_summary().map(redact_text);
        if st.settings.effective().audit_lengths_only {
            // Typed text also shows in the change lines (`value now "..."`)
            // and may be repeated in the agent's summary.
            args = lengths_only(&args);
            changes = changes.iter().map(|c| change_lengths_only(c)).collect();
            summary = summary.map(|s| format!("({} chars)", s.chars().count()));
        }
        let rec = AuditRecord {
            t: now_rfc3339(),
            seq: 0,
            tool: call.name().to_string(),
            args,
            target: facts.target.clone(),
            route: facts.route.clone(),
            decision,
            mode: facts.mode,
            result: result_field(error),
            verdict: facts.verdict,
            changes,
            ms: started.elapsed().as_millis() as u64,
            summary,
            activation: facts.activation.clone(),
            screenshot: facts.screenshot.clone(),
        };
        if let Err(e) = st.audit.append(&ctx.session, rec) {
            st.log
                .log(&format!("audit: cannot write for {}: {e}", ctx.session));
        }
    }

    fn after(&self, ctx: &CallContext, call: &ToolCall, r: &EngineResult) {
        let st = &self.state;
        let app = r.audit.target.as_ref().map(|t| {
            st.resolver
                .name_of(t.pid)
                .or_else(|| t.bundle_id.clone())
                .unwrap_or_else(|| format!("pid {}", t.pid))
        });
        st.sessions
            .note_action(&ctx.session, app.as_deref(), Instant::now());
        st.set_recent(recent_line(call, &r.output));
        st.ui.send(UiEvent::Acting {
            session: ctx.session.clone(),
            app,
        });
    }
}

/// The Recent line of the menu for one call.
pub fn recent_line(call: &ToolCall, out: &ToolOutput) -> String {
    recent_line_text(call.name(), out)
}

/// The Recent line for an action named `name` (a tool, a browser step).
pub fn recent_line_text(name: &str, out: &ToolOutput) -> String {
    if out.is_error {
        let code = error_code_of(&out.text)
            .map(|c| c.as_str())
            .unwrap_or("error");
        return format!("{name}: Error [{code}]");
    }
    let first = out.text.lines().next().unwrap_or("").trim();
    if first.is_empty() {
        name.to_string()
    } else {
        cut(first, 70)
    }
}

/// The code of an `Error [code]: ...` text.
pub fn error_code_of(text: &str) -> Option<ErrorCode> {
    let rest = text.strip_prefix("Error [")?;
    let end = rest.find(']')?;
    ErrorCode::parse(&rest[..end])
}

/// A change line with the value it reports as a length ("Audit: lengths
/// only"): the quoted text after the first `now ` or `now named `
/// (`value now "..."`, `now named "..."`, `title now "..."`, a text's `now "..."`), which is where
/// typed text shows. Taking the first `now "` cuts more, never less.
pub(crate) fn change_lengths_only(line: &str) -> String {
    let at = ["now \"", "now named \""]
        .iter()
        .filter_map(|p| line.find(p).map(|i| (i, i + p.len())))
        .min();
    if line.ends_with('"')
        && let Some((i, from)) = at
        && from < line.len()
    {
        let v = &line[from..line.len() - 1];
        let head = &line[i..from - 1];
        return format!("{}{head}({} chars)", &line[..i], v.chars().count());
    }
    line.to_string()
}

/// Strings replaced by their lengths ("Audit: lengths only").
pub(crate) fn lengths_only(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(format!("({} chars)", s.chars().count())),
        Value::Array(a) => Value::Array(a.iter().map(lengths_only).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| (k.clone(), lengths_only(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

impl Dispatcher {
    /// One call (or one `mac_batch` step) through the policy, the engine,
    /// its own audit line and the UI. The batch reads the verdict from the
    /// result's audit facts.
    pub(crate) fn run_one(&self, ctx: &CallContext, call: &ToolCall) -> EngineResult {
        let started = Instant::now();
        let (decision, r) = match self.policy(call) {
            Some(decided) => decided,
            // Admission and the ask mode (M4, gate.rs).
            None => match self.approve(ctx, call) {
                Err(decided) => *decided,
                // The person may have paused agents, or Familiar started
                // quitting, while the prompt was open: check again.
                Ok((asked, approved)) => match self.policy(call) {
                    Some(decided) => decided,
                    None => {
                        let r = self.run_engine(ctx, call, approved.as_ref());
                        let d = if r.audit.refused.is_some() {
                            Decision::Refused
                        } else {
                            asked
                        };
                        (d, r)
                    }
                },
            },
        };
        self.audit_line(ctx, call, decision, &r, started);
        self.after(ctx, call, &r);
        r
    }

    /// One call that is not a batch.
    pub(crate) fn call_one(&self, ctx: &CallContext, call: ToolCall) -> ToolOutput {
        let mut out = self.run_one(ctx, &call).output;
        // M5: name the windows that show Familiar's browser tabs.
        if matches!(call, ToolCall::Context(_))
            && !out.is_error
            && let Some(note) = crate::browser_calls::familiar_tabs_note(self, ctx)
        {
            out.text = format!("{}\n{note}", out.text.trim_end());
            out = out.capped();
        }
        out
    }
}

/// `familiar/resume`: only the person resumes agents. With a menu (the
/// Mac) that is Resume agents in the menu, so the command line cannot; on
/// Linux, where the daemon has no menu, it is `familiar-desktop resume`,
/// which the helper sends only from a terminal.
pub(crate) fn resume(st: &AppState, has_menu: bool) -> Result<Value, ToolError> {
    if has_menu {
        return Err(ToolError::new(
            ErrorCode::InvalidArgs,
            "only the person resumes agents on the Mac: Resume agents in the Familiar for Mac menu.",
        ));
    }
    st.log.log("pause: resumed from the command line");
    st.set_paused(false);
    Ok(serde_json::json!({"paused": false}))
}

impl ToolHandler for Dispatcher {
    fn call(&self, ctx: &CallContext, call: ToolCall) -> ToolOutput {
        // One in-flight count for a whole batch: the quit drain waits for it,
        // and its later steps answer `app_not_running` once quitting.
        let _guard = InFlight::new(&self.state.in_flight);
        match &call {
            ToolCall::Batch(args) => {
                // Quitting or paused: answered before the batch prompts.
                if let Some((d, r)) = self.policy(&call) {
                    self.audit_line(ctx, &call, d, &r, Instant::now());
                    return r.output;
                }
                // One prompt for the whole batch (M4, gate.rs); the pass
                // ends with the batch.
                let _pass = match self.approve_batch(ctx, &call, args) {
                    Ok(pass) => pass,
                    Err(out) => return out,
                };
                crate::batch::run(self, ctx, args)
            }
            _ => self.call_one(ctx, call),
        }
    }

    fn admin(&self, ctx: &CallContext, method: &str, params: Value) -> Result<Value, ToolError> {
        // M5: the browser extension's two methods, for mcp sessions too.
        if fm_proto::browser::is_browser_method(method) {
            return crate::browser_calls::admin(self, ctx, method, params);
        }
        if ctx.client.kind != HelloKind::Cli {
            return Err(ToolError::new(
                ErrorCode::InvalidArgs,
                format!("{method} is only available to the familiar-mac command line."),
            ));
        }
        match method {
            "familiar/status" => Ok(status_json(&self.state)),
            "familiar/quit" => {
                let n = self.state.begin_quit();
                Ok(serde_json::json!({"quitting": true, "in_flight": n}))
            }
            // Like the stop key: anyone at the command line may pause.
            "familiar/pause" => {
                self.state.log.log("pause: asked from the command line");
                self.state.set_paused(true);
                Ok(serde_json::json!({"paused": true}))
            }
            "familiar/resume" => resume(&self.state, self.state.ui.has_menu()),
            other => Err(ToolError::new(
                ErrorCode::InvalidArgs,
                format!("there is no admin method {other:?}."),
            )
            .with_details(
                "Admin methods: familiar/status, familiar/quit, familiar/pause, familiar/resume",
            )),
        }
    }

    fn session_closed(&self, session: &SessionId) {
        // The connection handler closes its own connection in the session
        // table (it knows which one); here the menu only needs a refresh.
        let _ = session;
        self.state.ui.send(UiEvent::SessionsChanged);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{TestEngine, TestUi, test_state};
    use fm_proto::audit::{ACTIONS_FILE, AuditTarget, Mode};
    use fm_proto::handler::ClientInfo;
    use fm_proto::results::VerdictCode;
    use serde_json::json;
    use std::sync::atomic::Ordering;

    fn ctx(kind: HelloKind) -> CallContext {
        CallContext::new(
            SessionId::new("s1234").unwrap(),
            Arc::new(ClientInfo::named("Claude Code in ~/git/foo", kind)),
        )
    }

    fn audit_lines(st: &AppState) -> Vec<Value> {
        let p = st.audit.root().join("s1234").join(ACTIONS_FILE);
        std::fs::read_to_string(p)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn press() -> ToolCall {
        ToolCall::parse(
            "mac_press",
            json!({"ref": "m13", "action_summary": "Saves the letter"}),
        )
        .unwrap()
    }

    #[test]
    fn lengths_only_change_lines_keep_no_value() {
        assert_eq!(
            change_lengths_only("value now \"hunter2 and more\""),
            "value now (16 chars)"
        );
        assert_eq!(
            change_lengths_only("text field \"Name\" [m3] value now \"Sam\""),
            "text field \"Name\" [m3] value now (3 chars)"
        );
        assert_eq!(
            change_lengths_only("now named \"Draft\""),
            "now named (5 chars)"
        );
        assert_eq!(change_lengths_only("checked now true"), "checked now true");
        assert_eq!(
            change_lengths_only("window \"Letter\" closed"),
            "window \"Letter\" closed"
        );
    }

    #[test]
    fn a_call_during_the_quit_drain_is_not_started() {
        let engine = TestEngine::ok("done");
        let st = test_state("disp-quitting", engine.clone(), TestUi::new());
        st.quitting.store(true, Ordering::SeqCst);
        let d = Dispatcher::new(st.clone());
        let out = d.call(&ctx(HelloKind::Mcp), press());
        assert!(
            out.text
                .starts_with("Error [app_not_running]: Familiar for Mac is quitting"),
            "{}",
            out.text
        );
        assert_eq!(engine.runs.load(Ordering::SeqCst), 0);
        assert_eq!(st.in_flight.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn engine_output_plus_exactly_one_audit_line() {
        let engine = TestEngine::ok(
            "Pressed button \"Save\" [m13] in TextEdit (w4821) by AX press.\nVerified: the sheet is gone.",
        );
        let ui = TestUi::new();
        let st = test_state("disp-ok", engine.clone(), ui.clone());
        let d = Dispatcher::new(st.clone());
        let out = d.call(&ctx(HelloKind::Mcp), press());
        assert!(!out.is_error);
        assert!(out.text.starts_with("Pressed button \"Save\""));
        assert_eq!(engine.runs.load(Ordering::SeqCst), 1);
        let lines = audit_lines(&st);
        assert_eq!(lines.len(), 1, "exactly one audit line");
        let l = &lines[0];
        assert_eq!(l["tool"], "mac_press");
        assert_eq!(l["decision"], "auto");
        assert_eq!(l["route"], "ax-press");
        assert_eq!(l["verdict"], "verified");
        assert_eq!(l["result"], "ok");
        assert_eq!(l["seq"], 1);
        assert_eq!(l["summary"], "Saves the letter");
        assert!(l["ms"].is_u64());
        assert_eq!(l["target"]["bundle_id"], "com.apple.TextEdit");
        assert!(
            ui.events()
                .iter()
                .any(|e| matches!(e, UiEvent::Acting { .. }))
        );
        assert_eq!(
            st.recent().unwrap().0,
            "Pressed button \"Save\" [m13] in TextEdit (w4821) by AX press."
        );
        assert_eq!(st.in_flight.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn paused_gives_paused_without_running_the_engine() {
        let engine = TestEngine::ok("done");
        let st = test_state("disp-paused", engine.clone(), TestUi::new());
        st.set_paused(true);
        // Pause (and the stop key, which pauses) stops a take-over.
        assert_eq!(engine.stops.load(Ordering::SeqCst), 1);
        let out = Dispatcher::new(st.clone()).call(&ctx(HelloKind::Mcp), press());
        assert!(out.is_error);
        assert!(out.text.starts_with("Error [paused]:"), "{}", out.text);
        assert!(out.text.contains("Next step: the user paused all agents"));
        assert_eq!(engine.runs.load(Ordering::SeqCst), 0);
        let lines = audit_lines(&st);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["result"], "error:paused");
        assert_eq!(lines[0]["decision"], "denied");
    }

    #[test]
    fn a_refused_target_gives_refused_app() {
        let engine = TestEngine::ok("done");
        let st = test_state("disp-refused", engine.clone(), TestUi::new());
        let d = Dispatcher::new(st.clone());
        // By bundle id (running or not) and by name of a running app.
        for app in [
            "com.apple.keychainaccess",
            "Keychain Access",
            "io.heretik.familiar-mac",
            // Not running: refused by the name on the list.
            "1Password",
            "Passwords.app",
            "Familiar for Mac",
            // Not running, named by path: refused by the bundle's identity.
            "/System/Applications/Passwords.app",
        ] {
            let call = ToolCall::parse("mac_read", json!({"app": app})).unwrap();
            let out = d.call(&ctx(HelloKind::Mcp), call);
            assert!(
                out.text.starts_with("Error [refused_app]:"),
                "{app}: {}",
                out.text
            );
        }
        assert_eq!(engine.runs.load(Ordering::SeqCst), 0);
        let lines = audit_lines(&st);
        assert_eq!(lines.len(), 7);
        assert!(
            lines
                .iter()
                .all(|l| l["decision"] == "refused" && l["result"] == "error:refused_app")
        );
        // A name that is not on the list and not running goes to the engine.
        let call = ToolCall::parse("mac_open", json!({"app": "TextEdit"})).unwrap();
        assert!(!d.call(&ctx(HelloKind::Mcp), call).is_error);
        let call = ToolCall::parse("mac_open", json!({"app": "Calculator"})).unwrap();
        assert!(!d.call(&ctx(HelloKind::Mcp), call).is_error);
        assert_eq!(engine.runs.load(Ordering::SeqCst), 2);
        // mac_context only filters, so it reaches the engine.
        let call = ToolCall::parse("mac_context", json!({"app": "Keychain Access"})).unwrap();
        assert!(!d.call(&ctx(HelloKind::Mcp), call).is_error);
        assert_eq!(engine.runs.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn mac_quit_reaches_the_engine_for_the_removable_list_only() {
        // DECISIONS 28: a refused app may be quit; a fixed entry may not.
        let engine = TestEngine::ok("done");
        let st = test_state("disp-quit", engine.clone(), TestUi::new());
        let d = Dispatcher::new(st.clone());
        for app in ["Keychain Access", "com.apple.keychainaccess", "1Password"] {
            let call = ToolCall::parse("mac_quit", json!({"app": app})).unwrap();
            let out = d.call(&ctx(HelloKind::Mcp), call);
            assert!(!out.is_error, "{app}: {}", out.text);
        }
        assert_eq!(engine.runs.load(Ordering::SeqCst), 3);
        for app in ["io.heretik.familiar-mac", "Familiar for Mac"] {
            let call = ToolCall::parse("mac_quit", json!({"app": app})).unwrap();
            let out = d.call(&ctx(HelloKind::Mcp), call);
            assert!(
                out.text.starts_with("Error [refused_app]:"),
                "{app}: {}",
                out.text
            );
        }
        assert_eq!(engine.runs.load(Ordering::SeqCst), 3);
        let lines = audit_lines(&st);
        assert_eq!(lines.len(), 5);
        assert!(lines[..3].iter().all(|l| l["decision"] == "auto"));
        assert!(lines[3..].iter().all(|l| l["decision"] == "refused"));
        // Every other tool on a refused app stays refused.
        let call = ToolCall::parse("mac_menu_list", json!({"app": "Keychain Access"})).unwrap();
        assert!(d.call(&ctx(HelloKind::Mcp), call).is_error);
        assert_eq!(engine.runs.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_refusal_from_the_engine_is_audited_as_refused() {
        let engine = TestEngine::refusing();
        let st = test_state("disp-eng-refused", engine, TestUi::new());
        let out = Dispatcher::new(st.clone()).call(&ctx(HelloKind::Mcp), press());
        assert!(out.text.starts_with("Error [refused_app]"));
        assert_eq!(audit_lines(&st)[0]["decision"], "refused");
    }

    #[test]
    fn takeover_true_is_left_to_the_engine() {
        // A model that sets takeover: true to be safe still gets the
        // background route; only a step that needs take-over fails (engine).
        let engine = TestEngine::ok("done");
        let st = test_state("disp-takeover", engine.clone(), TestUi::new());
        let call = ToolCall::parse("mac_press", json!({"ref": "m13", "takeover": true})).unwrap();
        let out = Dispatcher::new(st).call(&ctx(HelloKind::Mcp), call);
        assert!(!out.is_error, "{}", out.text);
        assert_eq!(engine.runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn launched_wrongly_answers_launch_error() {
        let engine = TestEngine::ok("done");
        let st =
            crate::testutil::test_state_with("disp-launch", engine.clone(), TestUi::new(), true);
        let out = Dispatcher::new(st).call(&ctx(HelloKind::Mcp), press());
        assert!(out.text.starts_with("Error [launch_error]"));
        assert!(out.text.contains("familiar-mac doctor"));
        assert_eq!(engine.runs.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_panicking_engine_becomes_internal() {
        let engine = TestEngine::panicking();
        let st = test_state("disp-panic", engine, TestUi::new());
        let out = Dispatcher::new(st.clone()).call(&ctx(HelloKind::Mcp), press());
        assert!(out.text.starts_with("Error [internal]"), "{}", out.text);
        assert_eq!(audit_lines(&st)[0]["result"], "error:internal");
        assert_eq!(st.in_flight.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_step_that_brought_its_app_forward_says_so_in_the_audit() {
        use fm_proto::audit::{ActivationOutcome, AuditActivation};
        let engine = TestEngine::with(EngineResult {
            output: ToolOutput::text(
                "Picked menu item \"Format > Font > Bold\" in TextEdit by AX press.\nNote: brought TextEdit forward for this step, then returned to Safari.",
            ),
            audit: AuditFacts {
                route: Some("ax-menu".into()),
                activation: Some(AuditActivation {
                    outcome: ActivationOutcome::BroughtForward,
                    app: "TextEdit".into(),
                    previous: Some("Safari".into()),
                    returned: true,
                    idle_ms: Some(4200),
                }),
                ..AuditFacts::default()
            },
        });
        let st = test_state("disp-activation", engine, TestUi::new());
        let call = ToolCall::parse(
            "mac_menu",
            json!({"app": "TextEdit", "path": "Format > Font > Bold"}),
        )
        .unwrap();
        assert!(
            !Dispatcher::new(st.clone())
                .call(&ctx(HelloKind::Mcp), call)
                .is_error
        );
        let l = &audit_lines(&st)[0];
        assert_eq!(l["activation"]["outcome"], "brought_forward");
        assert_eq!(l["activation"]["app"], "TextEdit");
        assert_eq!(l["activation"]["previous"], "Safari");
        assert_eq!(l["activation"]["returned"], true);
        assert_eq!(l["activation"]["idle_ms"], 4200);
        // A plain step has no activation key at all.
        let st = test_state("disp-no-activation", TestEngine::ok("done"), TestUi::new());
        Dispatcher::new(st.clone()).call(&ctx(HelloKind::Mcp), press());
        assert!(audit_lines(&st)[0].get("activation").is_none());
    }

    #[test]
    fn a_screenshot_is_audited_as_size_and_hash_only() {
        use fm_proto::audit::AuditShot;
        use fm_proto::results::ImageBlock;
        let engine = TestEngine::with(EngineResult {
            output: ToolOutput {
                images: vec![ImageBlock {
                    mime_type: "image/png".into(),
                    data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB".into(),
                }],
                ..ToolOutput::text("Screenshot s1 of w4821 \"Untitled\" (TextEdit).")
            },
            audit: AuditFacts {
                route: Some("screenshot".into()),
                screenshot: Some(AuditShot {
                    bytes: 2_734_123,
                    sha256: "ab".repeat(32),
                }),
                ..AuditFacts::default()
            },
        });
        let st = test_state("disp-shot", engine, TestUi::new());
        let call = ToolCall::parse(
            "mac_computer",
            json!({"action": "screenshot", "window": "w4821"}),
        )
        .unwrap();
        let out = Dispatcher::new(st.clone()).call(&ctx(HelloKind::Mcp), call);
        assert_eq!(out.images.len(), 1);
        let l = &audit_lines(&st)[0];
        assert_eq!(l["screenshot"]["bytes"], 2_734_123);
        assert_eq!(l["screenshot"]["sha256"], "ab".repeat(32));
        assert!(!l.to_string().contains("iVBORw0KGgo"), "{l}");
        // Other calls have no screenshot key.
        let st = test_state("disp-no-shot", TestEngine::ok("done"), TestUi::new());
        Dispatcher::new(st.clone()).call(&ctx(HelloKind::Mcp), press());
        assert!(audit_lines(&st)[0].get("screenshot").is_none());
    }

    #[test]
    fn password_input_never_reaches_the_audit() {
        let engine = TestEngine::with(EngineResult {
            output: ToolOutput::error(&ToolError::new(
                ErrorCode::RefusedField,
                "a password field.",
            )),
            audit: AuditFacts {
                password_input: true,
                error: Some(ErrorCode::RefusedField),
                ..AuditFacts::default()
            },
        });
        let st = test_state("disp-pw", engine, TestUi::new());
        let call = ToolCall::parse(
            "mac_set_value",
            json!({"ref": "m4", "value": "hunter2-secret"}),
        )
        .unwrap();
        Dispatcher::new(st.clone()).call(&ctx(HelloKind::Mcp), call);
        let raw =
            std::fs::read_to_string(st.audit.root().join("s1234").join(ACTIONS_FILE)).unwrap();
        assert!(!raw.contains("hunter2"), "{raw}");
    }

    #[test]
    fn typed_text_is_kept_only_once_the_engine_checked_the_field() {
        // Paused: the engine never saw the field, which may be a password field.
        let st = test_state("disp-pw-paused", TestEngine::ok("x"), TestUi::new());
        st.set_paused(true);
        let d = Dispatcher::new(st.clone());
        for (tool, key) in [
            ("mac_set_value", "value"),
            ("mac_type", "text"),
            ("mac_key", "text"),
        ] {
            let call = ToolCall::parse(tool, json!({"ref": "m4", key: "hunter2-secret"})).unwrap();
            assert!(d.call(&ctx(HelloKind::Mcp), call).is_error);
        }
        let raw =
            std::fs::read_to_string(st.audit.root().join("s1234").join(ACTIONS_FILE)).unwrap();
        assert!(!raw.contains("hunter2"), "{raw}");
        assert!(
            raw.contains("(14 chars; the target field was not checked)"),
            "{raw}"
        );

        // A stale ref: the engine failed before it read the field.
        let engine = TestEngine::with(EngineResult::error(ToolError::new(
            ErrorCode::StaleRef,
            "m4 no longer matches an element.",
        )));
        let st = test_state("disp-pw-stale", engine, TestUi::new());
        let call =
            ToolCall::parse("mac_type", json!({"ref": "m4", "text": "hunter2-secret"})).unwrap();
        Dispatcher::new(st.clone()).call(&ctx(HelloKind::Mcp), call);
        let raw =
            std::fs::read_to_string(st.audit.root().join("s1234").join(ACTIONS_FILE)).unwrap();
        assert!(!raw.contains("hunter2"), "{raw}");

        // Checked and not a password field: kept.
        let engine = TestEngine::with(EngineResult {
            output: ToolOutput::text("Typed."),
            audit: AuditFacts {
                text_target_checked: true,
                ..AuditFacts::default()
            },
        });
        let st = test_state("disp-pw-checked", engine, TestUi::new());
        let call = ToolCall::parse("mac_type", json!({"ref": "m4", "text": "Dear Ann"})).unwrap();
        Dispatcher::new(st.clone()).call(&ctx(HelloKind::Mcp), call);
        let raw =
            std::fs::read_to_string(st.audit.root().join("s1234").join(ACTIONS_FILE)).unwrap();
        assert!(raw.contains("Dear Ann"), "{raw}");
    }

    #[test]
    fn admin_status_and_quit_for_cli_only() {
        let st = test_state("disp-admin", TestEngine::ok("x"), TestUi::new());
        let d = Dispatcher::new(st.clone());
        assert!(
            d.admin(&ctx(HelloKind::Mcp), "familiar/status", Value::Null)
                .is_err()
        );
        let s = d
            .admin(&ctx(HelloKind::Cli), "familiar/status", Value::Null)
            .unwrap();
        assert_eq!(s["variant"], "dev");
        assert_eq!(s["launch_state"], "ok");
        assert_eq!(s["responsibility"]["method"], "responsibility");
        assert_eq!(s["responsibility"]["ok"], true);
        assert_eq!(s["grants"]["accessibility"], true);
        assert_eq!(s["backend"], "fake");
        assert!(s["socket"].as_str().unwrap().ends_with("mac.sock"));
        let e = d
            .admin(&ctx(HelloKind::Cli), "familiar/nope", Value::Null)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgs);
        // Pause from the command line; agents' sessions cannot.
        let e = d
            .admin(&ctx(HelloKind::Mcp), "familiar/pause", Value::Null)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgs);
        let p = d
            .admin(&ctx(HelloKind::Cli), "familiar/pause", Value::Null)
            .unwrap();
        assert_eq!(p["paused"], true);
        assert!(st.is_paused());
        // Resume: with a menu (the Mac) only the menu, without one (Linux)
        // the person's local command.
        let e = resume(&st, true).unwrap_err();
        assert!(
            e.message
                .contains("Resume agents in the Familiar for Mac menu")
        );
        assert!(st.is_paused());
        assert_eq!(resume(&st, false).unwrap()["paused"], false);
        assert!(!st.is_paused());
        let e = d
            .admin(&ctx(HelloKind::Mcp), "familiar/resume", Value::Null)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgs);
        let q = d
            .admin(&ctx(HelloKind::Cli), "familiar/quit", Value::Null)
            .unwrap();
        assert_eq!(q["quitting"], true);
        assert!(!st.accepting.load(Ordering::SeqCst));
        // The drain runs on_quit when nothing is in flight.
        let t0 = Instant::now();
        while !crate::testutil::quit_called(&st) && t0.elapsed().as_secs() < 5 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(crate::testutil::quit_called(&st));
    }

    #[test]
    fn recent_lines_and_codes() {
        let call = press();
        assert_eq!(
            recent_line(
                &call,
                &ToolOutput::error(&ToolError::new(ErrorCode::StaleRef, "x"))
            ),
            "mac_press: Error [stale_ref]"
        );
        assert_eq!(
            error_code_of("Error [ax_timeout]: slow"),
            Some(ErrorCode::AxTimeout)
        );
        assert_eq!(error_code_of("fine"), None);
        let _ = AuditTarget::default();
        let _ = VerdictCode::Verified;
        let _ = Mode::Background;
    }
}
