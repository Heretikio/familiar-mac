//! `mac_batch` (DESIGN 6.2, 19.2): steps run in order through the
//! dispatcher, each with the full policy order of a single call (quitting,
//! launched wrongly, paused, refused target), the engine, and its own audit
//! line. The cancel token is checked before each step and the pause flag is
//! checked by each step's policy, so a pause or a cancel stops the batch
//! between steps. The batch stops at the first failure: an error, an
//! Unverifiable verdict from a step that acted, or a `mac_wait_for` whose
//! condition did not hold in time (the engine gives it NoChange). No change
//! from a step that acted does not stop it: many actions that work leave
//! nothing to see (a Submit, a menu item, a copy), so its verdict line goes
//! into that step's summary and the batch goes on. The result is an error
//! when a step failed, or a wait before the last step timed out. A step that
//! ran and only failed verification keeps the error flag off: an error
//! would invite the model to run the whole batch again (a second Submit, a
//! second Send). After a stop, a line says which steps ran and must not be
//! sent again, and where to go on from.
//!
//! Steps other than the last default to `return: none` when their tool has a
//! `return` parameter and the step did not set one; the last step keeps its
//! own default, so its full result is returned. Output: one line per
//! completed step (its first line), each followed by that step's `Note: `
//! lines indented by two spaces (the frontmost app changed, another session
//! acted on the app), then the last step's full result; on a failure, the
//! failing step's index and name, its full error (or its result when it was
//! not verified), then `Steps after this one were not run.`
//!
//! Progress: one notification per step with no total (`step 2 of 3:
//! mac_press`), and a step's own progress (a wait's seconds) passes on with
//! its total dropped, so the values on the call's token stay one count that
//! only goes up, shared with the call's keep-alive ticker.
//!
//! Take-over (M3): the engine is told when the batch starts and ends (on
//! every path), so a take-over lease one step takes is held for the whole
//! batch (DESIGN 8.2) and ends, with the front and cursor given back, when
//! the batch does.
//!
//! A step named `familiar.<tool>` (M5) runs that tool of the Familiar
//! browser extension through the bridge, in the browser session that
//! serves the same agent (`crate::browser_calls`); its result counts like
//! any step's (an error stops the batch). The bridge connection made for
//! the batch is closed when the batch ends.

use fm_proto::os::TOOL_PREFIX;
use std::sync::Arc;
use std::time::Duration;

use fm_proto::handler::{CallContext, ProgressSink};
use fm_proto::results::{ImageBlock, ToolOutput, VerdictCode};
use fm_proto::tools::{BatchArgs, BatchStep, ToolCall};
use serde_json::{Value, json};

use crate::dispatcher::Dispatcher;

/// No step starts after this (DESIGN 5.2: mac_batch 120 s).
pub const BATCH_LIMIT: Duration = Duration::from_secs(120);

/// Tells the engine a batch runs for the session, and that it ended when
/// dropped (also on an early return or a panic).
struct BatchScope<'a> {
    d: &'a Dispatcher,
    ctx: &'a CallContext,
}

impl<'a> BatchScope<'a> {
    fn begin(d: &'a Dispatcher, ctx: &'a CallContext) -> BatchScope<'a> {
        d.state.engine.batch_started(ctx);
        BatchScope { d, ctx }
    }
}

impl Drop for BatchScope<'_> {
    fn drop(&mut self) {
        self.d.state.engine.batch_ended(self.ctx);
    }
}

/// Runs a batch. Invalid steps (count, nesting, a step's arguments) are
/// `invalid_args` naming the step, and nothing runs.
pub fn run(d: &Dispatcher, ctx: &CallContext, args: &BatchArgs) -> ToolOutput {
    let steps = match args.plan() {
        Ok(s) => s,
        Err(e) => return ToolOutput::error(&e),
    };
    let n = steps.len();
    let _lease = BatchScope::begin(d, ctx);
    // Closes a bridge connection a browser step opens, when the batch ends.
    let _bridge = crate::browser_calls::Release::new(d, ctx);
    let mut lines: Vec<String> = Vec::new();
    let mut images: Vec<ImageBlock> = Vec::new();
    for (i, step) in steps.into_iter().enumerate() {
        let listed = fm_proto::os::listed_tool(&step.name());
        let label = format!("Step {} ({listed})", i + 1);
        let inline = format!("step {} ({listed})", i + 1);
        let last = i + 1 == n;
        if ctx.cancel.is_cancelled() {
            lines.push(format!(
                "Stopped before {inline}: the call was cancelled, so this step and the ones after it were not run."
            ));
            return finish(lines, images, true);
        }
        if i > 0 && ctx.started.elapsed() >= BATCH_LIMIT {
            lines.push(format!(
                "Stopped before {inline}: the batch ran past its {} s limit, so this step and the ones after it were not run.",
                BATCH_LIMIT.as_secs()
            ));
            return finish(lines, images, true);
        }
        let prefix = format!("step {} of {n}: {listed}", i + 1);
        ctx.progress.progress((i + 1) as f64, None, Some(&prefix));
        let step_ctx = CallContext {
            session: ctx.session.clone(),
            client: Arc::clone(&ctx.client),
            progress: Arc::new(StepProgress {
                inner: Arc::clone(&ctx.progress),
                prefix,
            }),
            cancel: ctx.cancel.clone(),
            started: ctx.started,
        };
        let is_wait = matches!(step, BatchStep::Mac(ToolCall::WaitFor(_)));
        let r = match step {
            BatchStep::Mac(call) => {
                let call = if last { call } else { quiet(call) };
                d.run_one(&step_ctx, &call)
            }
            // A familiar.<tool> step (M5): through the browser bridge, in
            // this agent's browser session.
            BatchStep::Browser { tool, input } => {
                crate::browser_calls::browser_step(d, &step_ctx, &tool, &input)
            }
        };
        images.extend(r.output.images.iter().cloned());
        let text = r.output.text.trim_end();
        // No change from a step that acted is not a failure: many actions
        // that work leave nothing to see (a Submit, a menu item, a copy).
        // Its verdict line goes into the summary and the batch goes on.
        let no_change = !is_wait && r.audit.verdict == Some(VerdictCode::NoChange);
        let unverified = !no_change && r.audit.verdict.is_some_and(|v| v != VerdictCode::Verified);
        if r.output.is_error || unverified {
            let how = if r.output.is_error {
                "failed"
            } else if is_wait {
                "did not see its condition"
            } else {
                "was not verified"
            };
            lines.push(format!("{label} {how}:"));
            lines.push(text.to_string());
            if !last {
                lines.push("Steps after this one were not run.".into());
            }
            if let Some(g) = guidance(i + 1, n, r.output.is_error, is_wait) {
                lines.push(g);
            }
            // A step that ran and only failed verification is not an error:
            // that would invite sending the whole batch again. A wait that
            // timed out before later steps keeps the batch's error flag.
            return finish(lines, images, r.output.is_error || (is_wait && !last));
        }
        if last {
            lines.push(if text.is_empty() {
                format!("{label}: done.")
            } else {
                format!("{label}: {text}")
            });
        } else {
            let first = text.lines().next().unwrap_or("").trim();
            lines.push(if first.is_empty() {
                format!("{label}: done.")
            } else {
                format!("{label}: {first}")
            });
            // Notes (the frontmost app changed, another session acted on the
            // app) and a No change verdict are what the model must not miss,
            // so they stay.
            lines.extend(
                text.lines()
                    .skip(1)
                    .map(str::trim)
                    .filter(|l| {
                        l.starts_with("Note: ")
                            || (no_change && l.starts_with("No change detected"))
                    })
                    .map(|l| format!("  {l}")),
            );
        }
    }
    finish(lines, images, false)
}

/// What to do after step `k` of `n` stopped the batch: the steps before it
/// ran and must not be sent again (the error's own "call again" is about
/// the step, not the batch), and where to go on from.
fn guidance(k: usize, n: usize, failed: bool, is_wait: bool) -> Option<String> {
    let mut out = match k {
        1 => String::new(),
        2 => "Step 1 ran and its effect stands; do not send it again. ".to_string(),
        _ => format!(
            "Steps 1 to {} ran and their effects stand; do not send them again. ",
            k - 1
        ),
    };
    let from = |s: usize| {
        if s == n {
            format!("step {s} alone")
        } else {
            format!("a new {TOOL_PREFIX}batch with steps {s} to {n}, or single calls")
        }
    };
    if failed {
        out.push_str(&format!(
            "Once the problem is fixed, go on from step {k} ({}).",
            from(k)
        ));
    } else if is_wait {
        out.push_str(&format!(
            "Check the window with {TOOL_PREFIX}read, then go on from step {k} to wait again ({}).",
            from(k)
        ));
    } else if k < n {
        out.push_str(&format!(
            "Step {k} ran; check its effect with {TOOL_PREFIX}read before going on from step {} ({}).",
            k + 1,
            from(k + 1)
        ));
    }
    let out = out.trim_end().to_string();
    (!out.is_empty()).then_some(out)
}

/// A step's progress: passed on to the call's sink without its total (a
/// wait's total is its timeout, not the batch's), prefixed with the step.
struct StepProgress {
    inner: Arc<dyn ProgressSink>,
    prefix: String,
}

impl ProgressSink for StepProgress {
    fn progress(&self, progress: f64, _total: Option<f64>, message: Option<&str>) {
        let message = match message {
            Some(m) => format!("{}, {m}", self.prefix),
            None => self.prefix.clone(),
        };
        self.inner.progress(progress, None, Some(&message));
    }
}

fn finish(lines: Vec<String>, images: Vec<ImageBlock>, is_error: bool) -> ToolOutput {
    ToolOutput {
        text: lines.join("\n"),
        images,
        is_error,
    }
    .capped()
}

/// The step with `return: none` when its tool has `return` and it was not set.
fn quiet(call: ToolCall) -> ToolCall {
    if !call.def().params.iter().any(|p| p.name == "return") {
        return call;
    }
    let mut args = call.args_json();
    let Value::Object(m) = &mut args else {
        return call;
    };
    if m.contains_key("return") {
        return call;
    }
    m.insert("return".into(), json!("none"));
    ToolCall::parse(call.name(), args).unwrap_or(call)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;
    use crate::testutil::{TestEngine, TestUi, test_state};
    use fm_proto::audit::{ACTIONS_FILE, AuditTarget};
    use fm_proto::errors::{ErrorCode, ToolError};
    use fm_proto::handler::{AuditFacts, ClientInfo, EngineApi, EngineResult, ToolHandler};
    use fm_proto::ids::SessionId;
    use fm_proto::tools::ReturnMode;
    use fm_proto::wire::HelloKind;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock, Weak};
    use std::time::Instant;

    type Script = Box<dyn Fn(usize, &ToolCall) -> EngineResult + Send + Sync>;
    type Hook = Box<dyn Fn(usize, &AppState) + Send + Sync>;
    type CtxHook = Box<dyn Fn(usize, &CallContext) + Send + Sync>;

    /// A fake EngineApi that records each call and answers from a script;
    /// `hook` runs during run `n` (1-based) with the app state, to pause.
    struct Scripted {
        script: Script,
        hook: Option<Hook>,
        ctx_hook: Option<CtxHook>,
        state: OnceLock<Weak<AppState>>,
        runs: AtomicUsize,
        calls: Mutex<Vec<ToolCall>>,
        /// `batch_started` and `batch_ended`, and the runs between.
        scope: Mutex<Vec<String>>,
    }

    impl Scripted {
        fn new(script: Script) -> Arc<Scripted> {
            Scripted::with_hook(script, None)
        }
        fn with_hook(script: Script, hook: Option<Hook>) -> Arc<Scripted> {
            Arc::new(Scripted {
                script,
                hook,
                ctx_hook: None,
                state: OnceLock::new(),
                runs: AtomicUsize::new(0),
                calls: Mutex::new(Vec::new()),
                scope: Mutex::new(Vec::new()),
            })
        }
        /// Runs `f` with each step's context, to send progress from a step.
        fn with_ctx_hook(script: Script, f: CtxHook) -> Arc<Scripted> {
            let mut s = Scripted::with_hook(script, None);
            Arc::get_mut(&mut s).unwrap().ctx_hook = Some(f);
            s
        }
        fn calls(&self) -> Vec<ToolCall> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl EngineApi for Scripted {
        fn run(&self, ctx: &CallContext, call: &ToolCall) -> EngineResult {
            let n = self.runs.fetch_add(1, Ordering::SeqCst) + 1;
            self.calls.lock().unwrap().push(call.clone());
            self.scope.lock().unwrap().push(format!("run {n}"));
            if let Some(f) = &self.ctx_hook {
                f(n, ctx);
            }
            if let (Some(h), Some(st)) = (&self.hook, self.state.get().and_then(Weak::upgrade)) {
                h(n, &st);
            }
            (self.script)(n, call)
        }
        fn end_session(&self, _session: &SessionId) {}
        fn ax_trusted(&self) -> bool {
            true
        }
        fn batch_started(&self, _ctx: &CallContext) {
            self.scope.lock().unwrap().push("started".into());
        }
        fn batch_ended(&self, _ctx: &CallContext) {
            self.scope.lock().unwrap().push("ended".into());
        }
    }

    fn facts(verdict: Option<VerdictCode>) -> AuditFacts {
        AuditFacts {
            target: Some(AuditTarget {
                bundle_id: Some("com.apple.TextEdit".into()),
                pid: 812,
                window: Some("w4821".into()),
                title: Some("Untitled 2".into()),
                element: None,
            }),
            route: Some("ax-press".into()),
            verdict,
            ..AuditFacts::default()
        }
    }

    /// An acting step: `Did <tool> step n.` plus changes and a verdict.
    fn acted(n: usize, call: &ToolCall, verdict: VerdictCode) -> EngineResult {
        let changes = if call.return_mode() == ReturnMode::Nothing {
            String::new()
        } else {
            "\nChanges: sheet closed.".into()
        };
        let v = match verdict {
            VerdictCode::Verified => "Verified: the sheet is gone.",
            VerdictCode::NoChange => {
                "No change detected within 1.5 s. Read the window again before repeating."
            }
            VerdictCode::Unverifiable => "Unverifiable: the field reports no value.",
        };
        EngineResult {
            output: ToolOutput::text(format!("Did {} step {n}.{changes}\n{v}", call.name())),
            audit: facts(Some(verdict)),
        }
    }

    fn verified() -> Script {
        Box::new(|n, call| acted(n, call, VerdictCode::Verified))
    }

    /// The state with `engine` in place of the test engine.
    fn state_with(name: &str, engine: Arc<Scripted>) -> Arc<AppState> {
        let st = test_state(name, TestEngine::ok("unused"), TestUi::new());
        let mut st = Arc::try_unwrap(st).ok().expect("only owner");
        st.engine = engine.clone();
        let st = Arc::new(st);
        let _ = engine.state.set(Arc::downgrade(&st));
        st
    }

    fn ctx() -> CallContext {
        CallContext::new(
            SessionId::new("s1234").unwrap(),
            Arc::new(ClientInfo::named(
                "Claude Code in ~/git/foo",
                HelloKind::Mcp,
            )),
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

    fn batch(items: Value) -> ToolCall {
        ToolCall::parse("mac_batch", json!({ "actions": items })).unwrap()
    }

    fn three() -> ToolCall {
        batch(json!([
            {"name": "mac_set_value", "input": {"ref": "m10", "value": "Letter"}},
            {"name": "mac_press", "input": {"ref": "m13", "action_summary": "Saves"}},
            {"name": "mac_press", "input": {"ref": "m20"}},
        ]))
    }

    #[test]
    fn three_steps_run_in_order_with_one_audit_line_each() {
        let engine = Scripted::new(verified());
        let st = state_with("batch-three", engine.clone());
        let d = Dispatcher::new(st.clone());
        let out = d.call(&ctx(), three());
        assert!(!out.is_error, "{}", out.text);
        assert_eq!(
            out.text,
            "Step 1 (mac_set_value): Did mac_set_value step 1.\n\
             Step 2 (mac_press): Did mac_press step 2.\n\
             Step 3 (mac_press): Did mac_press step 3.\n\
             Changes: sheet closed.\n\
             Verified: the sheet is gone."
        );
        let calls = engine.calls();
        assert_eq!(
            calls.iter().map(|c| c.name()).collect::<Vec<_>>(),
            ["mac_set_value", "mac_press", "mac_press"]
        );
        // Steps before the last default to return none; the last keeps changes.
        assert_eq!(calls[0].return_mode(), ReturnMode::Nothing);
        assert_eq!(calls[1].return_mode(), ReturnMode::Nothing);
        assert_eq!(calls[2].return_mode(), ReturnMode::Changes);
        assert_eq!(calls[2].args_json(), json!({"ref": "m20"}));
        let lines = audit_lines(&st);
        assert_eq!(
            lines.len(),
            3,
            "one audit line per step, none for the batch"
        );
        assert_eq!(lines[0]["tool"], "mac_set_value");
        assert_eq!(lines[1]["tool"], "mac_press");
        assert_eq!(lines[1]["summary"], "Saves");
        assert_eq!(lines[1]["args"]["return"], "none");
        assert_eq!(lines[2]["args"]["ref"], "m20");
        assert!(lines.iter().all(|l| l["decision"] == "auto"));
        assert_eq!(st.in_flight.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_return_the_step_set_is_kept() {
        let engine = Scripted::new(verified());
        let st = state_with("batch-return", engine.clone());
        let call = batch(json!([
            {"name": "mac_press", "input": {"ref": "m1", "return": "changes"}},
            {"name": "mac_read", "input": {"app": "TextEdit"}},
            {"name": "mac_press", "input": {"ref": "m2", "return": "none"}},
        ]));
        Dispatcher::new(st).call(&ctx(), call);
        let calls = engine.calls();
        assert_eq!(calls[0].return_mode(), ReturnMode::Changes);
        // mac_read has no return parameter and is left alone.
        assert_eq!(calls[1].args_json(), json!({"app": "TextEdit"}));
        assert_eq!(calls[2].return_mode(), ReturnMode::Nothing);
    }

    #[test]
    fn a_failing_step_stops_the_batch() {
        let engine = Scripted::new(Box::new(|n, call| {
            if n == 2 {
                EngineResult::error(ToolError::new(
                    ErrorCode::StaleRef,
                    "m13 no longer matches an element.",
                ))
            } else {
                acted(n, call, VerdictCode::Verified)
            }
        }));
        let st = state_with("batch-fail", engine.clone());
        let out = Dispatcher::new(st.clone()).call(&ctx(), three());
        assert!(out.is_error);
        let lines: Vec<&str> = out.text.lines().collect();
        assert_eq!(
            lines[0],
            "Step 1 (mac_set_value): Did mac_set_value step 1."
        );
        assert_eq!(lines[1], "Step 2 (mac_press) failed:");
        assert_eq!(
            lines[2],
            "Error [stale_ref]: m13 no longer matches an element."
        );
        assert!(lines[3].starts_with("Next step: call mac_read or mac_find again"));
        assert_eq!(lines[4], "Steps after this one were not run.");
        // The error's own "call again" is about the step, not the batch.
        assert_eq!(
            lines[5],
            "Step 1 ran and its effect stands; do not send it again. Once the problem is fixed, go on from step 2 (a new mac_batch with steps 2 to 3, or single calls)."
        );
        assert_eq!(lines.len(), 6);
        assert_eq!(engine.runs.load(Ordering::SeqCst), 2, "step 3 never ran");
        let audit = audit_lines(&st);
        assert_eq!(audit.len(), 2);
        assert_eq!(audit[1]["result"], "error:stale_ref");
    }

    #[test]
    fn no_change_from_an_action_lets_the_batch_go_on_with_the_verdict_in_its_line() {
        // A Submit that changes nothing visible, then a read: both run.
        let engine = Scripted::new(Box::new(|n, call| match n {
            1 => EngineResult {
                output: ToolOutput::text("window \"Letter\" [w4821]\n  button \"Save\" [m13]"),
                audit: facts(None),
            },
            2 => acted(n, call, VerdictCode::NoChange),
            _ => acted(n, call, VerdictCode::Verified),
        }));
        let st = state_with("batch-nochange", engine.clone());
        let call = batch(json!([
            {"name": "mac_read", "input": {"app": "TextEdit"}},
            {"name": "mac_press", "input": {"ref": "m13"}},
            {"name": "mac_press", "input": {"ref": "m14"}},
        ]));
        let out = Dispatcher::new(st).call(&ctx(), call);
        assert!(!out.is_error, "{}", out.text);
        assert_eq!(
            out.text,
            "Step 1 (mac_read): window \"Letter\" [w4821]\n\
             Step 2 (mac_press): Did mac_press step 2.\n  \
             No change detected within 1.5 s. Read the window again before repeating.\n\
             Step 3 (mac_press): Did mac_press step 3.\n\
             Changes: sheet closed.\n\
             Verified: the sheet is gone."
        );
        assert_eq!(engine.runs.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn an_unverifiable_action_stops_the_batch_without_an_error_flag() {
        let engine = Scripted::new(Box::new(|n, call| match n {
            2 => acted(n, call, VerdictCode::Unverifiable),
            _ => acted(n, call, VerdictCode::Verified),
        }));
        let st = state_with("batch-unverifiable", engine.clone());
        let out = Dispatcher::new(st).call(&ctx(), three());
        assert!(!out.is_error, "{}", out.text);
        assert_eq!(
            out.text,
            "Step 1 (mac_set_value): Did mac_set_value step 1.\n\
             Step 2 (mac_press) was not verified:\n\
             Did mac_press step 2.\n\
             Unverifiable: the field reports no value.\n\
             Steps after this one were not run.\n\
             Step 1 ran and its effect stands; do not send it again. Step 2 ran; check its effect with mac_read before going on from step 3 (step 3 alone)."
        );
        assert_eq!(engine.runs.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_failing_last_step_says_nothing_about_later_steps() {
        let engine = Scripted::new(Box::new(|n, call| {
            acted(n, call, VerdictCode::Unverifiable)
        }));
        let st = state_with("batch-last", engine);
        let call = batch(json!([{"name": "mac_type", "input": {"text": "hi"}}]));
        let out = Dispatcher::new(st).call(&ctx(), call);
        // The last step's own flag: unverified is not an error.
        assert!(!out.is_error);
        assert!(
            out.text
                .starts_with("Step 1 (mac_type) was not verified:\n")
        );
        assert!(!out.text.contains("Steps after"), "{}", out.text);
    }

    #[test]
    fn pausing_during_step_one_gives_paused_for_step_two() {
        let engine = Scripted::with_hook(
            verified(),
            Some(Box::new(|n, st| {
                if n == 1 {
                    st.set_paused(true);
                }
            })),
        );
        let st = state_with("batch-pause", engine.clone());
        let out = Dispatcher::new(st.clone()).call(&ctx(), three());
        assert!(out.is_error);
        assert!(
            out.text
                .contains("Step 2 (mac_press) failed:\nError [paused]:"),
            "{}",
            out.text
        );
        assert!(
            out.text.ends_with(
                "Steps after this one were not run.\nStep 1 ran and its effect stands; do not send it again. Once the problem is fixed, go on from step 2 (a new mac_batch with steps 2 to 3, or single calls)."
            ),
            "{}",
            out.text
        );
        assert_eq!(engine.runs.load(Ordering::SeqCst), 1, "step 2 never ran");
        let audit = audit_lines(&st);
        assert_eq!(audit.len(), 2);
        assert_eq!(audit[1]["decision"], "denied");
        assert_eq!(audit[1]["result"], "error:paused");
    }

    #[test]
    fn a_step_on_a_refused_app_gives_refused_app_and_stops() {
        let engine = Scripted::new(verified());
        let st = state_with("batch-refused", engine.clone());
        let call = batch(json!([
            {"name": "mac_press", "input": {"ref": "m1"}},
            {"name": "mac_menu_list", "input": {"app": "Keychain Access"}},
            {"name": "mac_press", "input": {"ref": "m2"}},
        ]));
        let out = Dispatcher::new(st.clone()).call(&ctx(), call);
        assert!(out.is_error);
        assert!(
            out.text
                .contains("Step 2 (mac_menu_list) failed:\nError [refused_app]:"),
            "{}",
            out.text
        );
        assert_eq!(engine.runs.load(Ordering::SeqCst), 1);
        let audit = audit_lines(&st);
        assert_eq!(audit.len(), 2);
        assert_eq!(audit[1]["decision"], "refused");
    }

    #[test]
    fn a_cancelled_token_stops_between_steps() {
        let c = ctx();
        let token = c.cancel.clone();
        let engine = Scripted::new(Box::new(move |n, call| {
            if n == 1 {
                token.cancel();
            }
            acted(n, call, VerdictCode::Verified)
        }));
        let st = state_with("batch-cancel", engine.clone());
        let out = Dispatcher::new(st.clone()).call(&c, three());
        assert!(out.is_error);
        assert_eq!(
            out.text,
            "Step 1 (mac_set_value): Did mac_set_value step 1.\n\
             Stopped before step 2 (mac_press): the call was cancelled, so this step and the ones after it were not run."
        );
        assert_eq!(engine.runs.load(Ordering::SeqCst), 1);
        assert_eq!(audit_lines(&st).len(), 1);
    }

    #[test]
    fn no_step_starts_after_the_time_limit() {
        let mut c = ctx();
        c.started = Instant::now()
            .checked_sub(BATCH_LIMIT + Duration::from_secs(1))
            .unwrap();
        let engine = Scripted::new(verified());
        let st = state_with("batch-limit", engine.clone());
        let out = Dispatcher::new(st).call(&c, three());
        assert!(out.is_error);
        assert!(
            out.text
                .contains("Stopped before step 2 (mac_press): the batch ran past its 120 s limit"),
            "{}",
            out.text
        );
        assert_eq!(engine.runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn images_come_back_in_step_order() {
        let engine = Scripted::new(Box::new(|n, call| {
            let mut r = acted(n, call, VerdictCode::Verified);
            r.output.images.push(ImageBlock {
                mime_type: "image/png".into(),
                data: format!("img{n}"),
            });
            r
        }));
        let st = state_with("batch-images", engine);
        let out = Dispatcher::new(st).call(&ctx(), three());
        let data: Vec<&str> = out.images.iter().map(|i| i.data.as_str()).collect();
        assert_eq!(data, ["img1", "img2", "img3"]);
    }

    #[test]
    fn invalid_batches_run_nothing() {
        let engine = Scripted::new(verified());
        let st = state_with("batch-invalid", engine.clone());
        let d = Dispatcher::new(st.clone());
        let one = json!({"name": "mac_context"});
        for (items, want) in [
            (json!([]), "1 to 25 actions, not 0"),
            (json!(vec![one.clone(); 26]), "not 26"),
            (
                json!([one.clone(), {"name": "mac_batch", "input": {"actions": [one]}}]),
                "step 2 (mac_batch): a batch cannot contain mac_batch",
            ),
            (
                json!([{"name": "mac_press", "input": {"ref": 3}}]),
                "step 1 (mac_press): mac_press arguments do not match",
            ),
        ] {
            let out = d.call(&ctx(), batch(items));
            assert!(out.is_error);
            assert!(
                out.text.starts_with("Error [invalid_args]: "),
                "{}",
                out.text
            );
            assert!(out.text.contains(want), "{want}: {}", out.text);
        }
        assert_eq!(engine.runs.load(Ordering::SeqCst), 0);
        assert!(audit_lines(&st).is_empty());
        assert_eq!(st.in_flight.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_engine_hears_when_a_batch_starts_and_ends_so_a_lease_spans_it() {
        let engine = Scripted::new(verified());
        let st = state_with("batch-takeover", engine.clone());
        let call = batch(json!([
            {"name": "mac_press", "input": {"ref": "m1", "takeover": true}},
            {"name": "mac_press", "input": {"ref": "m2"}},
        ]));
        let out = Dispatcher::new(st.clone()).call(&ctx(), call);
        assert!(!out.is_error, "{}", out.text);
        assert_eq!(engine.runs.load(Ordering::SeqCst), 2);
        assert_eq!(
            *engine.scope.lock().unwrap(),
            vec!["started", "run 1", "run 2", "ended"]
        );
        // A batch that stops early ends too.
        let engine = Scripted::new(Box::new(|_, _| {
            EngineResult::error(fm_proto::errors::ToolError::new(
                fm_proto::errors::ErrorCode::UserActive,
                "the user moved the mouse.",
            ))
        }));
        let st = state_with("batch-takeover-fail", engine.clone());
        let call = batch(json!([
            {"name": "mac_press", "input": {"ref": "m1", "takeover": true}},
            {"name": "mac_press", "input": {"ref": "m2"}},
        ]));
        let out = Dispatcher::new(st).call(&ctx(), call);
        assert!(out.is_error, "{}", out.text);
        assert_eq!(
            *engine.scope.lock().unwrap(),
            vec!["started", "run 1", "ended"]
        );
    }

    #[test]
    fn the_engine_refuses_a_batch_with_invalid_args() {
        use fm_ax_api::fake::{FakeAx, FakeClock, FakePlatform};
        use fm_proto::policy::RefusedRules;
        let engine = fm_engine::Engine::new(
            Arc::new(FakeAx::new()),
            Arc::new(FakePlatform::new()),
            Arc::new(FakeClock::new()),
            Arc::new(RefusedRules::defaults()),
        );
        let r = engine.run(&ctx(), &three());
        assert!(r.output.is_error);
        assert_eq!(
            r.output.text.lines().next().unwrap(),
            "Error [invalid_args]: mac_batch runs in the dispatcher, not the engine."
        );
    }

    /// A wait step's result: met (Verified) or timed out (NoChange), as the
    /// engine reports it.
    fn waited(met: bool) -> EngineResult {
        let (text, verdict) = if met {
            (
                "Condition met after 1 s in TextEdit (w4821): text \"Exporting\" is gone.",
                VerdictCode::Verified,
            )
        } else {
            (
                "Condition not met within 10 s in TextEdit (w4821): text \"Exporting\" still shown. Call mac_read to see the window now, or wait again with a longer timeout_s (up to 30).",
                VerdictCode::NoChange,
            )
        };
        let mut audit = facts(Some(verdict));
        audit.route = Some("ax-wait".into());
        EngineResult {
            output: ToolOutput::text(text),
            audit,
        }
    }

    fn export_then_close() -> ToolCall {
        batch(json!([
            {"name": "mac_press", "input": {"ref": "m30", "action_summary": "Exports"}},
            {"name": "mac_wait_for", "input": {"text_gone": "Exporting"}},
            {"name": "mac_press", "input": {"ref": "m40", "action_summary": "Closes"}},
        ]))
    }

    #[test]
    fn a_wait_that_times_out_stops_the_batch() {
        let engine = Scripted::new(Box::new(|n, call| match n {
            2 => waited(false),
            _ => acted(n, call, VerdictCode::Verified),
        }));
        let st = state_with("batch-wait-timeout", engine.clone());
        let out = Dispatcher::new(st.clone()).call(&ctx(), export_then_close());
        assert!(out.is_error, "{}", out.text);
        assert_eq!(
            out.text,
            "Step 1 (mac_press): Did mac_press step 1.\n\
             Step 2 (mac_wait_for) did not see its condition:\n\
             Condition not met within 10 s in TextEdit (w4821): text \"Exporting\" still shown. Call mac_read to see the window now, or wait again with a longer timeout_s (up to 30).\n\
             Steps after this one were not run.\n\
             Step 1 ran and its effect stands; do not send it again. Check the window with mac_read, then go on from step 2 to wait again (a new mac_batch with steps 2 to 3, or single calls)."
        );
        assert_eq!(engine.runs.load(Ordering::SeqCst), 2, "Close never ran");
        let audit = audit_lines(&st);
        assert_eq!(audit.len(), 2);
        assert_eq!(audit[1]["verdict"], "no_change");
    }

    #[test]
    fn a_wait_that_times_out_as_the_last_step_is_reported_but_not_an_error() {
        let engine = Scripted::new(Box::new(|n, call| match n {
            2 => waited(false),
            _ => acted(n, call, VerdictCode::Verified),
        }));
        let st = state_with("batch-wait-last", engine);
        let call = batch(json!([
            {"name": "mac_press", "input": {"ref": "m30"}},
            {"name": "mac_wait_for", "input": {"text_gone": "Exporting"}},
        ]));
        let out = Dispatcher::new(st).call(&ctx(), call);
        // Every step ran: like a single mac_wait_for, the timeout is text.
        assert!(!out.is_error, "{}", out.text);
        assert!(
            out.text
                .contains("Step 2 (mac_wait_for) did not see its condition:\n"),
            "{}",
            out.text
        );
        assert!(!out.text.contains("Steps after"), "{}", out.text);
    }

    #[test]
    fn a_wait_whose_condition_held_lets_the_batch_go_on() {
        let engine = Scripted::new(Box::new(|n, call| match n {
            2 => waited(true),
            _ => acted(n, call, VerdictCode::Verified),
        }));
        let st = state_with("batch-wait-met", engine.clone());
        let out = Dispatcher::new(st).call(&ctx(), export_then_close());
        assert!(!out.is_error, "{}", out.text);
        assert!(
            out.text.contains(
                "\nStep 2 (mac_wait_for): Condition met after 1 s in TextEdit (w4821): text \"Exporting\" is gone.\n"
            ),
            "{}",
            out.text
        );
        assert_eq!(engine.runs.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn notes_from_a_middle_step_reach_the_model() {
        let engine = Scripted::new(Box::new(|n, call| {
            let mut r = acted(n, call, VerdictCode::Verified);
            if n == 2 {
                r.output.text.push_str(
                    "\nNote: the frontmost app changed from Terminal to TextEdit during the action.\n\
                     Note: another agent session (s9f2c) acted on TextEdit 4 s ago.",
                );
            }
            r
        }));
        let st = state_with("batch-notes", engine);
        let out = Dispatcher::new(st).call(&ctx(), three());
        assert!(!out.is_error, "{}", out.text);
        assert_eq!(
            out.text,
            "Step 1 (mac_set_value): Did mac_set_value step 1.\n\
             Step 2 (mac_press): Did mac_press step 2.\n\
             \x20 Note: the frontmost app changed from Terminal to TextEdit during the action.\n\
             \x20 Note: another agent session (s9f2c) acted on TextEdit 4 s ago.\n\
             Step 3 (mac_press): Did mac_press step 3.\n\
             Changes: sheet closed.\n\
             Verified: the sheet is gone."
        );
    }

    /// One progress notification: value, total, message.
    type Sent = (f64, Option<f64>, Option<String>);

    /// Records every progress notification a call sends.
    #[derive(Default)]
    struct Recorded(Mutex<Vec<Sent>>);

    impl ProgressSink for Recorded {
        fn progress(&self, progress: f64, total: Option<f64>, message: Option<&str>) {
            self.0
                .lock()
                .unwrap()
                .push((progress, total, message.map(String::from)));
        }
    }

    #[test]
    fn progress_has_no_total_and_a_steps_own_total_is_dropped() {
        let engine = Scripted::with_ctx_hook(
            verified(),
            Box::new(|n, c| {
                if n == 2 {
                    // A wait reports elapsed seconds against its timeout.
                    c.progress
                        .progress(5.0, Some(10.0), Some("waiting for the condition"));
                }
            }),
        );
        let st = state_with("batch-progress", engine);
        let rec = Arc::new(Recorded::default());
        let mut c = ctx();
        c.progress = rec.clone();
        let out = Dispatcher::new(st).call(&c, three());
        assert!(!out.is_error, "{}", out.text);
        let got = rec.0.lock().unwrap().clone();
        assert_eq!(
            got,
            vec![
                (1.0, None, Some("step 1 of 3: mac_set_value".into())),
                (2.0, None, Some("step 2 of 3: mac_press".into())),
                (
                    5.0,
                    None,
                    Some("step 2 of 3: mac_press, waiting for the condition".into())
                ),
                (3.0, None, Some("step 3 of 3: mac_press".into())),
            ]
        );
    }
}
