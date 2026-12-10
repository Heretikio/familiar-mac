//! The browser extension's side of Familiar for Mac (M5 contract):
//!
//! - `familiar/browser/window` and `familiar/browser/input`, the two
//!   `familiar/*` methods mcp sessions may call (the browser's MCP server
//!   reaches them through `familiar-mac mcp`). They pass the same gates as
//!   a tool call (quitting, launched wrongly, paused), get an audit line
//!   each, and light the menu icon like any action. They are not put
//!   through client admission or an ask mode: the browser extension's own
//!   permissions govern them (DECISIONS 2026-12-09). Refused apps and
//!   refused windows still hold (the engine checks them). `window` answers JSON;
//!   `input` answers an MCP tool result with a verdict.
//! - `familiar.<tool>` steps of `mac_batch`, sent over the browser bridge
//!   in the browser session that serves the same agent, with no admission
//!   or ask mode either.
//! - The note `mac_context` gets when the bridge answers: which windows show
//!   Familiar's tabs (DESIGN 10.2), from `window_map {}`.

use std::time::{Duration, Instant};

use fm_proto::audit::{AuditRecord, Decision, Mode, now_rfc3339, result_field};
use fm_proto::bridge;
use fm_proto::browser::{self, BrowserTarget, METHOD_INPUT, METHOD_WINDOW};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{AuditFacts, CallContext, EngineResult};
use fm_proto::ids::SessionId;
use fm_proto::results::{ImageBlock, ToolOutput};
use serde_json::{Value, json};

use crate::dispatcher::{Dispatcher, error_code_of, recent_line_text};
use crate::redact::{TypedText, redact_args_as};
use crate::state::{InFlight, UiEvent};

/// How long the `mac_context` note may wait for `window_map`.
const NOTE_TIMEOUT: Duration = Duration::from_secs(2);

/// The gates every call passes before anything runs (the dispatcher's).
fn gate(d: &Dispatcher) -> Option<ToolError> {
    crate::dispatcher::gate_error(&d.state)
}

/// The parts of the facts worth an audit line (not titles or URLs in full).
fn target_args(t: &BrowserTarget) -> Value {
    json!({
        "browser": t.browser.name,
        "tab": t.tab.tab_id,
    })
}

#[allow(clippy::too_many_arguments)]
fn audit(
    d: &Dispatcher,
    ctx: &CallContext,
    tool: &str,
    args: Value,
    decision: Decision,
    facts: &AuditFacts,
    result: String,
    started: Instant,
) {
    let st = &d.state;
    let mut args = args;
    let mut changes: Vec<String> = facts
        .changes
        .iter()
        .map(|c| crate::redact::redact_text(c))
        .collect();
    if st.settings.effective().audit_lengths_only {
        // As for tool calls: typed text also shows in the change lines.
        args = crate::dispatcher::lengths_only(&args);
        changes = changes
            .iter()
            .map(|c| crate::dispatcher::change_lengths_only(c))
            .collect();
    }
    let rec = AuditRecord {
        t: now_rfc3339(),
        seq: 0,
        tool: tool.to_string(),
        args,
        target: facts.target.clone(),
        route: facts.route.clone(),
        decision,
        mode: Mode::Background,
        result,
        verdict: facts.verdict,
        changes,
        ms: started.elapsed().as_millis() as u64,
        summary: None,
        activation: facts.activation.clone(),
        screenshot: None,
    };
    if let Err(e) = st.audit.append(&ctx.session, rec) {
        st.log
            .log(&format!("audit: cannot write for {}: {e}", ctx.session));
    }
}

/// The menu after an action: the session acted, the Recent line, the pulse.
fn acted(d: &Dispatcher, ctx: &CallContext, app: Option<String>, what: &str, out: &ToolOutput) {
    let st = &d.state;
    st.sessions
        .note_action(&ctx.session, app.as_deref(), Instant::now());
    st.set_recent(recent_line_text(what, out));
    st.ui.send(UiEvent::Acting {
        session: ctx.session.clone(),
        app,
    });
}

/// `familiar/browser/window` and `familiar/browser/input`.
pub(crate) fn admin(
    d: &Dispatcher,
    ctx: &CallContext,
    method: &str,
    params: Value,
) -> Result<Value, ToolError> {
    let _guard = InFlight::new(&d.state.in_flight);
    let started = Instant::now();
    match method {
        METHOD_WINDOW => {
            let t = browser::parse_target(&params)?;
            if let Some(e) = gate(d) {
                let facts = AuditFacts::default();
                audit(
                    d,
                    ctx,
                    method,
                    target_args(&t),
                    Decision::Denied,
                    &facts,
                    result_field(Some(e.code)),
                    started,
                );
                return Err(e);
            }
            let r = d.state.engine.browser_window(ctx, &t);
            let (facts, result) = match &r {
                Ok((_, f)) => (f.clone(), result_field(None)),
                Err(e) => (AuditFacts::default(), result_field(Some(e.code))),
            };
            audit(
                d,
                ctx,
                method,
                target_args(&t),
                Decision::Auto,
                &facts,
                result,
                started,
            );
            let (answer, _) = r?;
            Ok(serde_json::to_value(answer).unwrap_or(Value::Null))
        }
        METHOD_INPUT => {
            // Answered as a tool result, errors included, so the browser
            // side shows the agent the catalogue error with its next step.
            let a = match browser::parse_input(&params) {
                Ok(a) => a,
                Err(e) => return Ok(fm_mcp::output_result(ToolOutput::error(&e))),
            };
            let mut args = target_args(&a.target);
            if let Value::Object(m) = &mut args {
                m.insert("action".into(), json!(a.action.as_str()));
                if let Some(c) = a.coordinate {
                    m.insert("coordinate".into(), json!(c));
                }
                if let Some(t) = &a.text {
                    m.insert("text".into(), json!(t));
                }
                if let Some(x) = &a.modifiers {
                    m.insert("modifiers".into(), json!(x));
                }
            }
            if let Some(e) = gate(d) {
                let facts = AuditFacts::default();
                let args = redact_args_as(&args, TypedText::LengthOnly);
                audit(
                    d,
                    ctx,
                    method,
                    args,
                    Decision::Denied,
                    &facts,
                    result_field(Some(e.code)),
                    started,
                );
                return Ok(fm_mcp::output_result(ToolOutput::error(&e)));
            }
            let r: EngineResult = d.state.engine.browser_input(ctx, &a);
            let typed = if r.audit.password_input {
                TypedText::Password
            } else if r.audit.text_target_checked {
                TypedText::Keep
            } else {
                TypedText::LengthOnly
            };
            let decision = if r.audit.refused.is_some() {
                Decision::Refused
            } else {
                Decision::Auto
            };
            let error = r.audit.error.or_else(|| {
                r.output
                    .is_error
                    .then(|| error_code_of(&r.output.text))
                    .flatten()
            });
            audit(
                d,
                ctx,
                method,
                redact_args_as(&args, typed),
                decision,
                &r.audit,
                result_field(error),
                started,
            );
            let app = r.audit.target.as_ref().map(|t| {
                d.state
                    .resolver
                    .name_of(t.pid)
                    .or_else(|| t.bundle_id.clone())
                    .unwrap_or_else(|| format!("pid {}", t.pid))
            });
            acted(d, ctx, app, "browser input", &r.output);
            Ok(fm_mcp::output_result(r.output))
        }
        other => Err(ToolError::new(
            ErrorCode::InvalidArgs,
            format!("there is no browser method {other:?}."),
        )),
    }
}

/// The agent's pid and its ancestors, from the helper's parent chain (the
/// chain starts at the helper itself).
fn agent_pids(ctx: &CallContext) -> Vec<i32> {
    ctx.client.chain.iter().skip(1).map(|s| s.pid).collect()
}

/// One `familiar.<tool>` step of `mac_batch`.
pub(crate) fn browser_step(
    d: &Dispatcher,
    ctx: &CallContext,
    tool: &str,
    input: &Value,
) -> EngineResult {
    let started = Instant::now();
    let name = format!("{}{tool}", bridge::BATCH_PREFIX);
    let args = redact_args_as(input, TypedText::LengthOnly);
    let fail = |e: ToolError, decision: Decision| {
        let r = EngineResult::error(e);
        audit(
            d,
            ctx,
            &name,
            args.clone(),
            decision,
            &r.audit,
            result_field(r.audit.error),
            started,
        );
        r
    };
    if let Some(e) = gate(d) {
        return fail(e, Decision::Denied);
    }
    let b = &d.state.bridge;
    let session = match b.pair(
        ctx.session.as_str(),
        Some(ctx.session.as_str()),
        &agent_pids(ctx),
    ) {
        Ok(s) => s,
        Err(e) => return fail(e.to_tool_error(), Decision::Auto),
    };
    let result = match b.request(&session, tool, input, crate::bridge::REQUEST_TIMEOUT) {
        Ok(v) => v,
        Err(e) => return fail(e.to_tool_error(), Decision::Auto),
    };
    let mut out = ToolOutput::text(bridge::result_text(&result));
    out.is_error = bridge::result_is_error(&result);
    if let Some(blocks) = result.get("content").and_then(Value::as_array) {
        for blk in blocks {
            if blk.get("type").and_then(Value::as_str) == Some("image")
                && let (Some(data), Some(mime)) = (
                    blk.get("data").and_then(Value::as_str),
                    blk.get("mimeType").and_then(Value::as_str),
                )
            {
                out.images.push(ImageBlock {
                    mime_type: mime.to_string(),
                    data: data.to_string(),
                });
            }
        }
    }
    // The browser's own error code, when it gave one.
    let code = out.is_error.then(|| {
        out.text
            .strip_prefix("Error [")
            .and_then(|r| r.split_once(']'))
            .map(|(c, _)| c.to_string())
            .unwrap_or_else(|| "browser".to_string())
    });
    let facts = AuditFacts {
        route: Some(format!("bridge:{session}")),
        ..AuditFacts::default()
    };
    let result = match &code {
        Some(c) => format!("error:{c}"),
        None => result_field(None),
    };
    audit(d, ctx, &name, args, Decision::Auto, &facts, result, started);
    acted(d, ctx, Some("browser".into()), &name, &out);
    EngineResult {
        output: out,
        audit: facts,
    }
}

/// Closes the bridge connection a batch's browser steps opened, when the
/// batch ends.
pub(crate) struct Release<'a> {
    d: &'a Dispatcher,
    session: SessionId,
}

impl<'a> Release<'a> {
    pub(crate) fn new(d: &'a Dispatcher, ctx: &CallContext) -> Release<'a> {
        Release {
            d,
            session: ctx.session.clone(),
        }
    }
}

impl Drop for Release<'_> {
    fn drop(&mut self) {
        self.d.state.bridge.release(self.session.as_str());
    }
}

/// The `mac_context` note naming the windows that show Familiar's tabs, when
/// the bridge answers; `None` otherwise (quietly: the bridge is optional).
pub(crate) fn familiar_tabs_note(d: &Dispatcher, ctx: &CallContext) -> Option<String> {
    let map = d.state.bridge.window_map(NOTE_TIMEOUT).ok()?;
    let browser_facts = map.get("browser").cloned().unwrap_or(Value::Null);
    let mut lines = Vec::new();
    for w in map.get("windows").and_then(Value::as_array)? {
        let Some(tab) = w.get("activeTab").filter(|t| !t.is_null()) else {
            continue;
        };
        if tab.get("familiar").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let Ok(t) =
            browser::parse_target(&json!({"browser": browser_facts, "window": w, "tab": tab}))
        else {
            continue;
        };
        let Ok((answer, _)) = d.state.engine.browser_window(ctx, &t) else {
            continue;
        };
        let Some(id) = answer.window else { continue };
        let mut l = format!(
            "{id} shows Familiar tab {}",
            t.tab.tab_id.unwrap_or_default()
        );
        if let Some(g) = t.group() {
            l.push_str(&format!(" ({g})"));
        }
        lines.push(l);
        if lines.len() == 8 {
            break;
        }
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!(
        "Familiar tabs: {}. For those pages the familiar server's read_page gives a richer tree; use {}read for the browser's own controls and native dialogs.",
        lines.join("; "),
        fm_proto::os::TOOL_PREFIX
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use fm_proto::audit::{ACTIONS_FILE, ChainStep};
    use fm_proto::handler::{ClientInfo, ToolHandler};
    use fm_proto::tools::ToolCall;
    use fm_proto::wire::HelloKind;
    use serde_json::{Value, json};

    use super::*;
    use crate::bridge::fake::{FakeHost, json_result};
    use crate::state::AppState;
    use crate::testutil::{TestEngine, TestUi, test_state};

    const AGENT: i32 = 4242;

    fn ctx(kind: HelloKind) -> CallContext {
        let mut c = ClientInfo::named("Claude Code in ~/git/foo", kind);
        c.chain = vec![
            ChainStep {
                pid: 9001,
                path: "/x/familiar-mac".into(),
                identifier: None,
            },
            ChainStep {
                pid: AGENT,
                path: "/usr/local/bin/claude".into(),
                identifier: None,
            },
        ];
        CallContext::new(SessionId::new("s1234").unwrap(), Arc::new(c))
    }

    fn audit_lines(st: &AppState) -> Vec<Value> {
        let p = st.audit.root().join("s1234").join(ACTIONS_FILE);
        std::fs::read_to_string(p)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn facts() -> Value {
        json!({
            "browser": {"name": "Chrome", "displayName": "Chrome", "deviceId": "d1", "extensionVersion": "1.0.0"},
            "window": {"windowId": 7, "bounds": {"left": 100, "top": 60, "width": 1100, "height": 760},
                       "focused": true, "state": "normal", "incognito": false, "title": "Inbox", "url": "https://mail.example/",
                       "activeTab": null, "familiarTabs": []},
            "tab": {"tabId": 42, "title": "Inbox", "url": "https://mail.example/", "active": true, "familiar": true,
                    "group": "Familiar: pi", "session": "agent-browser", "inSession": true, "zoom": 1.0}
        })
    }

    fn host_for(st: &AppState) -> FakeHost {
        let sock = std::path::PathBuf::from(st.bridge.env().pipe.clone().unwrap());
        FakeHost::start(
            &sock,
            Arc::new(|s: &str, tool: &Value, a: &Value| match tool.as_str() {
                Some("clients_list") => json_result(json!({"clients": [
                    {"clientId": "1", "session": "agent-browser", "name": "pi", "pid": 70, "ppid": AGENT, "client": null, "bypass": false, "connectedAt": 5, "self": false},
                    {"clientId": "2", "session": "familiar-mac", "name": "Familiar for Mac", "pid": 9, "ppid": null, "client": "familiar-mac", "bypass": false, "connectedAt": 6, "self": true}
                ]})),
                Some("window_map") => json_result(
                    json!({"browser": facts()["browser"], "session": s, "windows": [
                        {"windowId": 7, "bounds": facts()["window"]["bounds"], "focused": true, "state": "normal", "title": "Inbox", "url": "https://mail.example/",
                         "activeTab": facts()["tab"], "familiarTabs": []},
                        {"windowId": 8, "bounds": {"left": 0, "top": 0, "width": 10, "height": 10}, "title": "Other", "url": "https://o.example/",
                         "activeTab": {"tabId": 9, "title": "Other", "url": "https://o.example/", "active": true, "familiar": false}, "familiarTabs": []}
                    ]}),
                ),
                Some("navigate") => {
                    json!({"content": [{"type": "text", "text": format!("Navigated to {} as {s}", a["url"].as_str().unwrap_or(""))}]})
                }
                Some("read_page") => {
                    json!({"content": [{"type": "text", "text": "Error [tab_not_shown]: tab 4 is hidden"}], "isError": true})
                }
                _ => json!({"__error": "unknown tool"}),
            }),
        )
    }

    #[test]
    fn window_is_answered_for_mcp_sessions_with_an_audit_line() {
        let st = test_state("bc-window", TestEngine::ok("x"), TestUi::new());
        let d = Dispatcher::new(st.clone());
        let v = d
            .admin(&ctx(HelloKind::Mcp), METHOD_WINDOW, facts())
            .unwrap();
        assert_eq!(v, json!({"window": "w4821", "pid": 640, "dialogs": []}));
        let lines = audit_lines(&st);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["tool"], METHOD_WINDOW);
        assert_eq!(lines[0]["args"], json!({"browser": "Chrome", "tab": 42}));
        assert_eq!(lines[0]["result"], "ok");
        // Other admin methods stay command-line only.
        let e = d
            .admin(&ctx(HelloKind::Mcp), "familiar/status", Value::Null)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgs);
        // Bad facts are an error of the method.
        let e = d
            .admin(&ctx(HelloKind::Mcp), METHOD_WINDOW, json!({"tab": 5}))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgs);
    }

    #[test]
    fn input_answers_a_tool_result_and_records_typed_text_by_length() {
        let st = test_state(
            "bc-input",
            TestEngine::ok("Pressed link \"Next\""),
            TestUi::new(),
        );
        let d = Dispatcher::new(st.clone());
        let mut p = facts();
        p["action"] = json!("type");
        p["text"] = json!("secret words");
        let v = d.admin(&ctx(HelloKind::Mcp), METHOD_INPUT, p).unwrap();
        assert_eq!(v["isError"], false);
        assert_eq!(v["content"][0]["text"], "Pressed link \"Next\"");
        let lines = audit_lines(&st);
        assert_eq!(lines[0]["tool"], METHOD_INPUT);
        assert_eq!(lines[0]["args"]["action"], "type");
        let args = lines[0]["args"].to_string();
        assert!(!args.contains("secret words"), "{args}");
        assert!(args.contains("12 chars"), "{args}");
        assert!(st.recent().is_some());
        // A bad action is a tool result error, not a method error.
        let mut p = facts();
        p["action"] = json!("drag");
        let v = d.admin(&ctx(HelloKind::Mcp), METHOD_INPUT, p).unwrap();
        assert_eq!(v["isError"], true);
        assert!(
            v["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("Error [invalid_args]")
        );
    }

    #[test]
    fn paused_refuses_both_methods() {
        let engine = TestEngine::ok("x");
        let st = test_state("bc-paused", engine.clone(), TestUi::new());
        st.set_paused(true);
        let d = Dispatcher::new(st.clone());
        let e = d
            .admin(&ctx(HelloKind::Mcp), METHOD_WINDOW, facts())
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Paused);
        let mut p = facts();
        p["action"] = json!("left_click");
        p["coordinate"] = json!([1, 2]);
        let v = d.admin(&ctx(HelloKind::Mcp), METHOD_INPUT, p).unwrap();
        assert!(
            v["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("Error [paused]")
        );
        assert_eq!(engine.runs.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(audit_lines(&st)[0]["decision"], "denied");
    }

    fn wire(
        st: &Arc<AppState>,
        script: &[Option<fm_proto::approval::ApprovalAnswer>],
    ) -> Arc<crate::approvals::fake::FakeAsk> {
        let fake = crate::approvals::fake::FakeAsk::new(script);
        let w = Arc::downgrade(st);
        fake.answers_to(move |id, a| {
            w.upgrade()
                .is_some_and(|st| st.settings.approvals.answer(id, a))
        });
        st.settings.approvals.set_asker(fake.clone());
        fake
    }

    /// Asks every time and admits new programs only after asking; any
    /// prompt or admission panel shown is denied, so a call that asked
    /// fails instead of waiting.
    fn asking_state(
        name: &str,
        engine: Arc<TestEngine>,
    ) -> (Arc<AppState>, Arc<crate::approvals::fake::FakeAsk>) {
        use fm_proto::approval::ApprovalAnswer;
        let st = test_state(name, engine, TestUi::new());
        let mut s = st.settings.effective();
        s.approval = crate::settings::Approval::AskEveryTime;
        s.client_admission = crate::settings::ClientAdmission::AskOncePerProgram;
        st.settings.propose(s).unwrap();
        let fake = wire(&st, &[Some(ApprovalAnswer::Deny); 4]);
        (st, fake)
    }

    fn chrome_input(action: &str, extra: Value) -> Value {
        let mut p = facts();
        p["browser"]["name"] = json!("Google Chrome");
        p["browser"]["displayName"] = json!("Google Chrome");
        p["action"] = json!(action);
        if let Value::Object(m) = extra {
            for (k, v) in m {
                p[k] = v;
            }
        }
        p
    }

    #[test]
    fn browser_methods_pass_neither_admission_nor_an_ask_mode() {
        // DECISIONS 2026-12-09: the browser extension's own permissions
        // govern familiar/browser/* calls, so nothing here asks, not even
        // for a quit shortcut.
        let engine = TestEngine::ok("Pressed keys");
        let (st, fake) = asking_state("bc-noask", engine.clone());
        let d = Dispatcher::new(st.clone());
        let c = ctx(HelloKind::Mcp);
        let v = d.admin(&c, METHOD_WINDOW, facts()).unwrap();
        assert_eq!(v["window"], "w4821");
        let click = chrome_input("left_click", json!({"coordinate": [1, 2]}));
        let v = d.admin(&c, METHOD_INPUT, click).unwrap();
        assert_eq!(v["isError"], false, "{v}");
        let quit = chrome_input("key", json!({"text": "q", "modifiers": "super"}));
        let v = d.admin(&c, METHOD_INPUT, quit).unwrap();
        assert_eq!(v["isError"], false, "{v}");
        assert!(fake.shown().is_empty(), "{:?}", fake.shown());
        assert_eq!(engine.runs.load(std::sync::atomic::Ordering::SeqCst), 3);
        let lines = audit_lines(&st);
        assert_eq!(lines.len(), 3);
        assert!(lines.iter().all(|l| l["decision"] == "auto"), "{lines:?}");
        // A pause still stops them.
        st.set_paused(true);
        let e = d.admin(&c, METHOD_WINDOW, facts()).unwrap_err();
        assert_eq!(e.code, ErrorCode::Paused);
    }

    #[test]
    fn a_mac_tool_call_still_passes_admission() {
        let engine = TestEngine::ok("done");
        let (st, fake) = asking_state("bc-mac-asks", engine.clone());
        let d = Dispatcher::new(st.clone());
        let call = ToolCall::parse("mac_press", json!({"ref": "m13"})).unwrap();
        let out = d.call(&ctx(HelloKind::Mcp), call);
        assert!(out.is_error, "{}", out.text);
        assert_eq!(fake.shown().len(), 1);
        assert_eq!(engine.runs.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    fn batch(actions: Value) -> ToolCall {
        ToolCall::parse("mac_batch", json!({ "actions": actions })).unwrap()
    }

    #[test]
    fn a_familiar_step_runs_in_the_agents_browser_session() {
        let st = test_state(
            "bc-batch",
            TestEngine::ok("Pressed button \"Save\""),
            TestUi::new(),
        );
        let host = host_for(&st);
        let d = Dispatcher::new(st.clone());
        let out = d.call(
            &ctx(HelloKind::Mcp),
            batch(json!([
                {"name": "familiar.navigate", "input": {"tabId": 4, "url": "https://example.com"}},
                {"name": "mac_press", "input": {"ref": "m13"}}
            ])),
        );
        assert!(!out.is_error, "{}", out.text);
        assert!(
            out.text.contains(
                "Step 1 (familiar.navigate): Navigated to https://example.com as agent-browser"
            ),
            "{}",
            out.text
        );
        let reqs = host.requests();
        assert_eq!(reqs[0].1, "clients_list");
        assert_eq!(reqs[0].0, "familiar-mac");
        assert_eq!(
            reqs[1],
            (
                "agent-browser".into(),
                "navigate".into(),
                json!({"tabId": 4, "url": "https://example.com"})
            )
        );
        // The connection made for the step is closed with the batch.
        assert_eq!(st.bridge.open_sessions(), vec!["familiar-mac".to_string()]);
        let hellos = host.hellos();
        assert!(
            hellos
                .iter()
                .all(|h| h["client"] == "familiar-mac" && h.get("bypass").is_none()),
            "{hellos:?}"
        );
        let lines = audit_lines(&st);
        assert_eq!(lines[0]["tool"], "familiar.navigate");
        assert_eq!(lines[0]["route"], "bridge:agent-browser");
        assert_eq!(lines[1]["tool"], "mac_press");
    }

    #[test]
    fn a_batch_of_familiar_steps_asks_nothing() {
        let (st, fake) = asking_state("bc-batch-noask", TestEngine::ok("x"));
        let host = host_for(&st);
        let d = Dispatcher::new(st.clone());
        let out = d.call(
            &ctx(HelloKind::Mcp),
            batch(json!([
                {"name": "familiar.navigate", "input": {"tabId": 4, "url": "https://example.com"}}
            ])),
        );
        assert!(!out.is_error, "{}", out.text);
        assert!(fake.shown().is_empty(), "{:?}", fake.shown());
        assert_eq!(host.requests()[1].1, "navigate");
        // With a Mac step in it, the batch is admitted and asked as before.
        let out = d.call(
            &ctx(HelloKind::Mcp),
            batch(json!([
                {"name": "familiar.navigate", "input": {"tabId": 4, "url": "https://example.com"}},
                {"name": "mac_press", "input": {"ref": "m13"}}
            ])),
        );
        assert!(out.is_error, "{}", out.text);
        assert_eq!(fake.shown().len(), 1);
    }

    #[test]
    fn a_browser_error_stops_the_batch() {
        let st = test_state("bc-batch-err", TestEngine::ok("x"), TestUi::new());
        let _host = host_for(&st);
        let d = Dispatcher::new(st.clone());
        let out = d.call(
            &ctx(HelloKind::Mcp),
            batch(json!([
                {"name": "familiar.read_page", "input": {"tabId": 4}},
                {"name": "mac_press", "input": {"ref": "m13"}}
            ])),
        );
        assert!(out.is_error);
        assert!(
            out.text
                .contains("Step 1 (familiar.read_page) failed:\nError [tab_not_shown]"),
            "{}",
            out.text
        );
        assert!(
            out.text.contains("Steps after this one were not run."),
            "{}",
            out.text
        );
        assert_eq!(audit_lines(&st)[0]["result"], "error:tab_not_shown");
    }

    #[test]
    fn without_a_bridge_a_familiar_step_is_browser_unavailable() {
        let st = test_state("bc-batch-none", TestEngine::ok("x"), TestUi::new());
        let d = Dispatcher::new(st.clone());
        let out = d.call(
            &ctx(HelloKind::Mcp),
            batch(json!([{"name": "familiar.navigate", "input": {"url": "https://example.com"}}])),
        );
        assert!(out.is_error);
        assert!(
            out.text.contains(
                "Error [browser_unavailable]: no browser with the Familiar extension is connected"
            ),
            "{}",
            out.text
        );
        // An agent the bridge does not know.
        let _host = host_for(&st);
        let mut c = ClientInfo::named("other agent", HelloKind::Mcp);
        c.chain = vec![];
        let other = CallContext::new(SessionId::new("s1234").unwrap(), Arc::new(c));
        let out = d.call(
            &other,
            batch(json!([{"name": "familiar.navigate", "input": {}}])),
        );
        assert!(
            out.text.contains("has no session for this agent"),
            "{}",
            out.text
        );
    }

    #[test]
    fn mac_context_names_the_windows_with_familiar_tabs() {
        let st = test_state(
            "bc-note",
            TestEngine::ok("Apps:\n- Google Chrome"),
            TestUi::new(),
        );
        let d = Dispatcher::new(st.clone());
        let call = ToolCall::parse("mac_context", json!({})).unwrap();
        // No bridge: no note.
        let out = d.call(&ctx(HelloKind::Mcp), call.clone());
        assert!(!out.text.contains("Familiar tabs"), "{}", out.text);
        let _host = host_for(&st);
        let out = d.call(&ctx(HelloKind::Mcp), call);
        assert!(
            out.text.ends_with("Familiar tabs: w4821 shows Familiar tab 42 (Familiar: pi). For those pages the familiar server's read_page gives a richer tree; use mac_read for the browser's own controls and native dialogs."),
            "{}",
            out.text
        );
        let st2 = st.bridge.status();
        assert_eq!(st2["source"], "env");
    }
}
