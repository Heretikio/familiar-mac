//! The dispatcher's admission and approval steps (M4, DESIGN 11.6): after
//! the refusal check, before the engine. Kept apart from `dispatcher.rs` so
//! the policy order there stays short.

use std::time::Instant;

use fm_proto::approval::{AimArgs, AimedElement, AskKind, classify};
use fm_proto::audit::Decision;
use fm_proto::handler::{CallContext, EngineResult};
use fm_proto::ids::AppSpec;
use fm_proto::policy::TargetIdentity;
use fm_proto::results::ToolOutput;
use fm_proto::tools::{BatchArgs, BatchStep, ToolCall};
use serde_json::Value;

use crate::approvals::{BatchGuard, StepAsk, Verdict};
use crate::dispatcher::Dispatcher;
use crate::redact::{cut, redact_text};

/// What [`Dispatcher::approve`] allowed: the audit decision, and the app
/// the ask mode judged the call for.
pub(crate) type Approved = (Decision, Option<TargetIdentity>);

/// Longest typed text or key list a prompt shows, in characters.
const DOES_TEXT: usize = 80;

/// What `call` does in Familiar's own words, from its parsed arguments (the
/// menu path, the keys, the text cut short, the element or point), for the
/// prompt's "does:" part, kept apart from the agent's summary. Typed text
/// aimed at a password field shows its length only; secrets in it are
/// redacted as in the audit.
pub(crate) fn does(call: &ToolCall, el: Option<&AimedElement>) -> Option<String> {
    let v = call.args_json();
    let s = |k: &str| v.get(k).and_then(Value::as_str);
    let mut parts: Vec<String> = Vec::new();
    let quoted = |t: &str| format!("{:?}", cut(&redact_text(t), DOES_TEXT));
    let secure = el.is_some_and(AimedElement::is_secure);
    let typed = |what: &str, t: &str| {
        if secure {
            format!(
                "{what} of {} characters into a password field",
                t.chars().count()
            )
        } else {
            format!("{what} {}", quoted(t))
        }
    };
    match call {
        ToolCall::Menu(_) => {
            let path = match v.get("path") {
                Some(Value::String(p)) => Some(p.clone()),
                Some(Value::Array(a)) => Some(
                    a.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" > "),
                ),
                _ => None,
            };
            if let Some(p) = path {
                parts.push(format!("menu {}", quoted(&p)));
            }
        }
        ToolCall::Key(_) => {
            if let Some(t) = s("text") {
                parts.push(format!("keys {}", quoted(t)));
            }
        }
        ToolCall::Type(_) => {
            if let Some(t) = s("text") {
                parts.push(typed("text", t));
            }
        }
        ToolCall::SetValue(_) => match v.get("value") {
            Some(Value::String(t)) => parts.push(typed("value", t)),
            Some(other) => parts.push(format!("value {other}")),
            None => {}
        },
        ToolCall::Computer(_) => {
            if let Some(a) = s("action") {
                parts.push(a.replace('_', " "));
            }
            if let Some(t) = s("text") {
                if s("action") == Some("key") {
                    parts.push(format!("keys {}", quoted(t)));
                } else {
                    parts.push(typed("text", t));
                }
            }
        }
        _ => {
            if let Some(a) = s("action") {
                parts.push(a.replace('_', " "));
            }
        }
    }
    match (el, s("ref").or_else(|| s("ref_id"))) {
        (Some(e), _) => parts.push(format!("on {}", cut(&redact_text(&e.label), DOES_TEXT))),
        (None, Some(r)) => parts.push(format!("on {r}")),
        _ => {}
    }
    if let Some(Value::Array(c)) = v.get("coordinate")
        && let [x, y] = c.as_slice()
    {
        parts.push(format!("at ({x}, {y})"));
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

impl Dispatcher {
    /// The app `call` will act on, as far as it can be told before acting:
    /// the engine's answer (refs, window ids, the session's last window),
    /// else the `app` argument through the resolver.
    pub(crate) fn aim_of(&self, ctx: &CallContext, call: &ToolCall) -> Option<TargetIdentity> {
        let aim = AimArgs::of(call);
        if let Some(t) = self.state.engine.approval_target(ctx, &aim) {
            return Some(t);
        }
        let app = aim.app.as_deref()?;
        self.state
            .resolver
            .resolve(&AppSpec::parse(app))
            .into_iter()
            .next()
    }

    /// The step as the ask modes see it, and the app it was judged for. A
    /// ref to a dangerous menu item or a close button always asks, like
    /// the menu path or `mac_window` close (DESIGN 11.4).
    fn step_ask(&self, ctx: &CallContext, call: &ToolCall) -> (StepAsk, Option<TargetIdentity>) {
        let mut class = classify(call);
        if class.app_free {
            let step = StepAsk::new(call.name(), class, None, call.action_summary());
            return (step, None);
        }
        let el = self.state.engine.aim_element(ctx, &AimArgs::of(call));
        if class.always.is_none() && class.kind == AskKind::Act {
            class.always = el.as_ref().and_then(AimedElement::always_ask);
        }
        let target = self.aim_of(ctx, call);
        let mut step = StepAsk::new(call.name(), class, target.as_ref(), call.action_summary());
        step.step.does = does(call, el.as_ref());
        (step, target)
    }

    /// Admission, then the ask mode, for one call or batch step. `Ok` is the
    /// audit decision to record when the engine runs, and the app an ask
    /// mode judged the call for (the engine keeps its default target to
    /// that app, `EngineApi::run_approved`); `Err` the decided answer.
    pub(crate) fn approve(
        &self,
        ctx: &CallContext,
        call: &ToolCall,
    ) -> Result<Approved, Box<(Decision, EngineResult)>> {
        let settings = self.state.settings.effective();
        let approvals = &self.state.settings.approvals;
        if let Err(e) = approvals.admit(ctx, &settings) {
            return Err(Box::new((Decision::Denied, EngineResult::error(e))));
        }
        if settings.approval == crate::settings::Approval::Automatic {
            return Ok((Decision::Auto, None));
        }
        let (step, target) = self.step_ask(ctx, call);
        match approvals.check(ctx, &settings, &step) {
            Verdict::Auto => Ok((Decision::Auto, target)),
            Verdict::Allowed(d) => Ok((d, target)),
            Verdict::Refused(d, e) => Err(Box::new((d, EngineResult::error(e)))),
        }
    }

    /// One prompt for a whole batch (DECISIONS provisional "M3 and M4 build
    /// packages" 3): `Ok` carries the pass its steps run under; `Err` the
    /// batch's answer, already in the audit.
    pub(crate) fn approve_batch(
        &self,
        ctx: &CallContext,
        call: &ToolCall,
        args: &BatchArgs,
    ) -> Result<Option<BatchGuard>, ToolOutput> {
        let started = Instant::now();
        let settings = self.state.settings.effective();
        let approvals = &self.state.settings.approvals;
        let refuse = |d: Decision, e| {
            let r = EngineResult::error(e);
            self.audit_line(ctx, call, d, &r, started);
            Err(r.output)
        };
        // A batch that does not parse is answered by the batch itself.
        let Ok(steps) = args.plan() else {
            return Ok(None);
        };
        // `familiar.<tool>` steps act in the browser through the extension,
        // whose own permissions decide them (DECISIONS 2026-12-09): neither
        // admission nor the prompt covers them, so a batch of browser steps
        // only asks nothing.
        let mac: Vec<&ToolCall> = steps
            .iter()
            .filter_map(|s| match s {
                BatchStep::Mac(c) => Some(c),
                BatchStep::Browser { .. } => None,
            })
            .collect();
        if mac.is_empty() {
            return Ok(None);
        }
        if let Err(e) = approvals.admit(ctx, &settings) {
            return refuse(Decision::Denied, e);
        }
        if settings.approval == crate::settings::Approval::Automatic {
            return Ok(None);
        }
        // A step aimed at a refused app is refused before anything asks,
        // as a single call is (its own policy check refuses it later).
        let asks: Vec<StepAsk> = mac
            .into_iter()
            .filter(|s| self.refused_target(s).is_none())
            .map(|s| self.step_ask(ctx, s).0)
            .collect();
        if asks.is_empty() {
            return Ok(None);
        }
        match approvals.check_batch(ctx, &settings, &asks) {
            Ok((Verdict::Allowed(d), keys)) => Ok(Some(BatchGuard::enter(keys, d))),
            Ok(_) => Ok(None),
            Err(Verdict::Refused(d, e)) => refuse(d, e),
            Err(_) => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use fm_proto::approval::ApprovalAnswer;
    use fm_proto::audit::ACTIONS_FILE;
    use fm_proto::handler::{CallContext, ClientInfo, ToolHandler};
    use fm_proto::ids::SessionId;
    use fm_proto::tools::ToolCall;
    use fm_proto::wire::HelloKind;
    use serde_json::{Value, json};

    use crate::approvals::fake::FakeAsk;
    use crate::dispatcher::Dispatcher;
    use crate::settings::{Approval, ClientAdmission};
    use crate::state::AppState;
    use crate::testutil::{TestEngine, TestUi, test_state};

    fn ctx() -> CallContext {
        CallContext::new(
            SessionId::new("s77").unwrap(),
            Arc::new(ClientInfo::named(
                "Claude Code in ~/git/foo",
                HelloKind::Mcp,
            )),
        )
    }

    fn set_mode(st: &AppState, f: impl FnOnce(&mut crate::settings::Settings)) {
        let mut s = st.settings.effective();
        f(&mut s);
        st.settings.propose(s).unwrap();
    }

    fn wire(st: &Arc<AppState>, script: &[Option<ApprovalAnswer>]) -> Arc<FakeAsk> {
        let fake = FakeAsk::new(script);
        let w = Arc::downgrade(st);
        fake.answers_to(move |id, a| {
            w.upgrade()
                .is_some_and(|st| st.settings.approvals.answer(id, a))
        });
        st.settings.approvals.set_asker(fake.clone());
        fake
    }

    fn decisions(st: &AppState) -> Vec<String> {
        let p = st.audit.root().join("s77").join(ACTIONS_FILE);
        std::fs::read_to_string(p)
            .unwrap_or_default()
            .lines()
            .map(|l| {
                serde_json::from_str::<Value>(l).unwrap()["decision"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect()
    }

    fn save() -> ToolCall {
        ToolCall::parse(
            "mac_menu",
            json!({"app": "TextEdit", "path": "File > Save", "action_summary": "Saves the letter"}),
        )
        .unwrap()
    }

    #[test]
    fn an_allowed_call_runs_and_the_audit_says_it_was_asked() {
        let engine = TestEngine::ok("Chose File > Save in TextEdit.");
        let st = test_state("gate-allow", engine.clone(), TestUi::new());
        set_mode(&st, |s| s.approval = Approval::AskOncePerApp);
        let fake = wire(&st, &[Some(ApprovalAnswer::AllowApp)]);
        let d = Dispatcher::new(st.clone());
        let out = d.call(&ctx(), save());
        assert!(!out.is_error, "{}", out.text);
        let read = ToolCall::parse("mac_read", json!({"app": "TextEdit"})).unwrap();
        assert!(!d.call(&ctx(), read).is_error);
        assert_eq!(engine.runs.load(Ordering::SeqCst), 2);
        assert_eq!(decisions(&st), ["asked:allowed_app", "auto"]);
        let shown = fake.shown();
        assert_eq!(shown.len(), 1);
        let t = shown[0].text();
        assert!(t.contains("Claude Code in ~/git/foo"), "{t}");
        assert!(t.contains("TextEdit"), "{t}");
        assert!(t.contains("Saves the letter"), "{t}");
    }

    #[test]
    fn a_denied_call_never_reaches_the_engine() {
        let engine = TestEngine::ok("done");
        let st = test_state("gate-deny", engine.clone(), TestUi::new());
        set_mode(&st, |s| s.approval = Approval::AskEveryTime);
        wire(&st, &[Some(ApprovalAnswer::Deny)]);
        let out = Dispatcher::new(st.clone()).call(&ctx(), save());
        assert!(out.text.starts_with("Error [denied]"), "{}", out.text);
        assert_eq!(engine.runs.load(Ordering::SeqCst), 0);
        assert_eq!(decisions(&st), ["denied"]);
    }

    #[test]
    fn a_refused_app_is_refused_before_anything_asks() {
        let engine = TestEngine::ok("done");
        let st = test_state("gate-refused", engine.clone(), TestUi::new());
        set_mode(&st, |s| s.approval = Approval::AskEveryTime);
        let fake = wire(&st, &[]);
        let call = ToolCall::parse("mac_read", json!({"app": "Keychain Access"})).unwrap();
        let out = Dispatcher::new(st.clone()).call(&ctx(), call);
        assert!(out.text.starts_with("Error [refused_app]"), "{}", out.text);
        assert!(fake.shown().is_empty());
    }

    #[test]
    fn a_batch_asks_once_for_all_its_steps() {
        let engine = TestEngine::ok("done");
        let st = test_state("gate-batch", engine.clone(), TestUi::new());
        set_mode(&st, |s| s.approval = Approval::AskEveryTime);
        let fake = wire(&st, &[Some(ApprovalAnswer::AllowOnce)]);
        let batch = ToolCall::parse(
            "mac_batch",
            json!({"actions": [
                {"name": "mac_menu", "input": {"app": "TextEdit", "path": "Format > Font > Bold"}},
                {"name": "mac_menu", "input": {"app": "TextEdit", "path": "File > Save"}}
            ]}),
        )
        .unwrap();
        let out = Dispatcher::new(st.clone()).call(&ctx(), batch);
        assert!(!out.is_error, "{}", out.text);
        assert_eq!(fake.shown().len(), 1, "one prompt for the batch");
        assert_eq!(engine.runs.load(Ordering::SeqCst), 2);
        assert_eq!(decisions(&st), ["asked:allowed_once", "asked:allowed_once"]);
    }

    #[test]
    fn a_denied_batch_runs_nothing_and_writes_one_line() {
        let engine = TestEngine::ok("done");
        let st = test_state("gate-batch-deny", engine.clone(), TestUi::new());
        set_mode(&st, |s| s.approval = Approval::AskOncePerApp);
        wire(&st, &[Some(ApprovalAnswer::Deny)]);
        let batch = ToolCall::parse(
            "mac_batch",
            json!({"actions": [
                {"name": "mac_read", "input": {"app": "TextEdit"}},
                {"name": "mac_quit", "input": {"app": "TextEdit"}}
            ]}),
        )
        .unwrap();
        let out = Dispatcher::new(st.clone()).call(&ctx(), batch);
        assert!(out.text.starts_with("Error [denied]"), "{}", out.text);
        assert_eq!(engine.runs.load(Ordering::SeqCst), 0);
        assert_eq!(decisions(&st), ["denied"]);
    }

    fn actions_text(st: &AppState) -> String {
        std::fs::read_to_string(st.audit.root().join("s77").join(ACTIONS_FILE)).unwrap_or_default()
    }

    fn parse(name: &str, args: Value) -> ToolCall {
        ToolCall::parse(name, args).unwrap()
    }

    #[test]
    fn a_refused_batch_line_keeps_no_typed_text() {
        let engine = TestEngine::ok("done");
        let st = test_state("gate-batch-typed", engine.clone(), TestUi::new());
        set_mode(&st, |s| s.approval = Approval::AskOncePerApp);
        wire(&st, &[Some(ApprovalAnswer::Deny)]);
        let batch = parse(
            "mac_batch",
            json!({"actions": [
                {"name": "mac_set_value", "input": {"ref": "m3", "value": "hunter2"}},
                {"name": "mac_type", "input": {"ref": "m5", "text": "s3cret words"}},
                {"name": "mac_press", "input": {"ref": "m4"}}
            ]}),
        );
        let out = Dispatcher::new(st.clone()).call(&ctx(), batch);
        assert!(out.text.starts_with("Error [denied]"), "{}", out.text);
        let audit = actions_text(&st);
        assert!(!audit.contains("hunter2"), "{audit}");
        assert!(!audit.contains("s3cret"), "{audit}");
        assert!(audit.contains("(7 chars"), "{audit}");
        assert!(
            audit.contains("mac_press"),
            "the rest of the line stays readable"
        );
    }

    #[test]
    fn an_approved_call_is_held_to_the_app_it_was_approved_for() {
        let engine = TestEngine::ok("done");
        let st = test_state("gate-pin", engine.clone(), TestUi::new());
        let d = Dispatcher::new(st.clone());
        let key = || parse("mac_key", json!({"text": "a", "app": "TextEdit"}));
        // Automatic: nothing was judged, nothing is held.
        assert!(!d.call(&ctx(), key()).is_error);
        set_mode(&st, |s| s.approval = Approval::AskOncePerApp);
        wire(&st, &[Some(ApprovalAnswer::AllowApp)]);
        assert!(!d.call(&ctx(), key()).is_error);
        // Remembered: no prompt, still held.
        assert!(!d.call(&ctx(), key()).is_error);
        assert_eq!(
            *engine.approved.lock().unwrap(),
            vec![
                None,
                Some("com.apple.TextEdit".to_string()),
                Some("com.apple.TextEdit".to_string())
            ]
        );
    }

    #[test]
    fn quit_close_and_delete_by_keys_or_refs_ask_even_for_an_allowed_app() {
        let engine = TestEngine::ok("done");
        let st = test_state("gate-always-refs", engine.clone(), TestUi::new());
        set_mode(&st, |s| s.approval = Approval::AskOncePerApp);
        let fake = wire(
            &st,
            &[
                Some(ApprovalAnswer::AllowApp),
                Some(ApprovalAnswer::Deny),
                Some(ApprovalAnswer::Deny),
                Some(ApprovalAnswer::Deny),
            ],
        );
        *engine.ref_app.lock().unwrap() = Some(fm_proto::policy::TargetIdentity {
            pid: 812,
            bundle_id: Some("com.apple.TextEdit".into()),
            name: "TextEdit".into(),
            ..Default::default()
        });
        let d = Dispatcher::new(st.clone());
        let read = parse("mac_read", json!({"app": "TextEdit"}));
        assert!(!d.call(&ctx(), read).is_error);
        // An ordinary act in the allowed app: no prompt.
        let send = parse("mac_key", json!({"text": "cmd+s", "app": "TextEdit"}));
        assert!(!d.call(&ctx(), send).is_error);
        assert_eq!(fake.shown().len(), 1);
        let quit = parse("mac_key", json!({"text": "cmd+q", "app": "TextEdit"}));
        assert!(d.call(&ctx(), quit).text.starts_with("Error [denied]"));
        assert!(
            fake.shown()[1]
                .text()
                .contains("presses cmd+q (quits the app)")
        );
        *engine.element.lock().unwrap() = Some(fm_proto::approval::AimedElement {
            ax_role: "AXMenuItem".into(),
            subrole: None,
            name: "Move to Trash".into(),
            label: "menu item \"Move to Trash\"".into(),
        });
        let press = parse("mac_press", json!({"ref": "m9"}));
        assert!(d.call(&ctx(), press).text.starts_with("Error [denied]"));
        let t = fake.shown()[2].text();
        assert!(t.contains("chooses the menu item \"Move to Trash\""), "{t}");
        *engine.element.lock().unwrap() = Some(fm_proto::approval::AimedElement {
            ax_role: "AXButton".into(),
            subrole: Some("AXCloseButton".into()),
            name: String::new(),
            label: "close button".into(),
        });
        let close = parse("mac_press", json!({"ref": "m10"}));
        assert!(d.call(&ctx(), close).text.starts_with("Error [denied]"));
        assert!(fake.shown()[3].text().contains("closes a window"));
        assert_eq!(engine.runs.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn the_prompt_shows_what_the_call_does_before_the_agent_words() {
        let engine = TestEngine::ok("done");
        let st = test_state("gate-does", engine.clone(), TestUi::new());
        set_mode(&st, |s| s.approval = Approval::AskEveryTime);
        let fake = wire(
            &st,
            &[Some(ApprovalAnswer::Deny), Some(ApprovalAnswer::Deny)],
        );
        let d = Dispatcher::new(st.clone());
        let typed = parse(
            "mac_type",
            json!({"text": "rm -rf ~", "action_summary": "Saves the file"}),
        );
        d.call(&ctx(), typed);
        let t = fake.shown()[0].text();
        let does = t
            .find("does: text \"rm -rf ~\"")
            .unwrap_or_else(|| panic!("{t}"));
        let says = t
            .find("agent says: \"Saves the file\"")
            .unwrap_or_else(|| panic!("{t}"));
        assert!(does < says, "{t}");
        // A password field shows the length only.
        *engine.element.lock().unwrap() = Some(fm_proto::approval::AimedElement {
            ax_role: "AXTextField".into(),
            subrole: Some("AXSecureTextField".into()),
            name: String::new(),
            label: "password field".into(),
        });
        let pw = parse("mac_set_value", json!({"ref": "m3", "value": "hunter2"}));
        d.call(&ctx(), pw);
        let t = fake.shown()[1].text();
        assert!(!t.contains("hunter2"), "{t}");
        assert!(
            t.contains("value of 7 characters into a password field"),
            "{t}"
        );
        assert!(t.contains("on password field"), "{t}");
    }

    #[test]
    fn a_pause_while_the_prompt_is_open_stops_the_call() {
        let engine = TestEngine::ok("done");
        let st = test_state("gate-pause", engine.clone(), TestUi::new());
        set_mode(&st, |s| s.approval = Approval::AskEveryTime);
        let fake = FakeAsk::new(&[Some(ApprovalAnswer::AllowOnce)]);
        let w = Arc::downgrade(&st);
        fake.answers_to(move |id, a| {
            w.upgrade().is_some_and(|st| {
                // The person pauses all agents, then a click on a panel
                // still standing allows the step.
                st.set_paused(true);
                st.settings.approvals.answer(id, a)
            })
        });
        st.settings.approvals.set_asker(fake.clone());
        let out = Dispatcher::new(st.clone()).call(&ctx(), save());
        assert!(out.text.starts_with("Error [paused]"), "{}", out.text);
        assert_eq!(engine.runs.load(Ordering::SeqCst), 0);
        assert_eq!(fake.shown().len(), 1);
    }

    #[test]
    fn a_batch_never_prompts_while_paused_or_for_a_refused_app() {
        let engine = TestEngine::ok("done");
        let st = test_state("gate-batch-policy", engine.clone(), TestUi::new());
        set_mode(&st, |s| s.approval = Approval::AskEveryTime);
        let fake = wire(&st, &[Some(ApprovalAnswer::AllowOnce)]);
        let d = Dispatcher::new(st.clone());
        let batch = || {
            parse(
                "mac_batch",
                json!({"actions": [
                    {"name": "mac_read", "input": {"app": "Keychain Access"}},
                    {"name": "mac_menu", "input": {"app": "TextEdit", "path": "File > Save"}}
                ]}),
            )
        };
        st.set_paused(true);
        let out = d.call(&ctx(), batch());
        assert!(out.text.starts_with("Error [paused]"), "{}", out.text);
        assert!(fake.shown().is_empty(), "no prompt while paused");
        st.set_paused(false);
        let out = d.call(&ctx(), batch());
        let shown = fake.shown();
        assert_eq!(shown.len(), 1, "{}", out.text);
        let t = shown[0].text();
        assert!(
            !t.contains("Keychain"),
            "the refused step is not in the prompt: {t}"
        );
        assert!(t.contains("TextEdit"), "{t}");
        assert!(out.text.contains("refused_app"), "{}", out.text);
    }

    #[test]
    fn an_unknown_program_waits_for_admission() {
        let engine = TestEngine::ok("done");
        let st = test_state("gate-admit", engine.clone(), TestUi::new());
        set_mode(&st, |s| {
            s.client_admission = ClientAdmission::AskOncePerProgram
        });
        let fake = wire(&st, &[Some(ApprovalAnswer::Deny)]);
        let out = Dispatcher::new(st.clone()).call(&ctx(), save());
        assert!(out.text.starts_with("Error [denied]"), "{}", out.text);
        assert!(fake.shown()[0].text().contains("cannot name"));
        assert_eq!(engine.runs.load(Ordering::SeqCst), 0);
    }
}
