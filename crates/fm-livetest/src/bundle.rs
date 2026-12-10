//! Bundle tests that need no permission (DESIGN 15.1, 20.5): the dev bundle
//! in `--fake-backend` mode, launched through LaunchServices on a scratch
//! socket, driven through the real helper (`call`, `status`, `mcp`) and the
//! tests/protocol client; and the fixture launched with `open -g -j`.
//! While a component is still a stub, its tests are skipped with a message
//! naming it.

use std::time::Duration;

use serde_json::{Value, json};

use crate::ctx::{Ctx, Launch, tail};
use crate::mcp::Session;
use crate::parse::{error_code, find_ref, stub_crate};
use crate::report::{Outcome, Report};

/// How many tools this build ships (11 in M1; more as M2 lands).
pub fn shipped_tools() -> usize {
    fm_proto::tools::SHIPPED.len()
}

/// How a tool answer counts: a stub is a skip; a catalogued error with its
/// next step is an answer; `internal` or a malformed error is a failure.
pub fn judge(text: &str, is_error: bool, must_contain: Option<&str>) -> Outcome {
    if let Some(c) = stub_crate(text) {
        return Outcome::Skip(format!("{c} is still a stub"));
    }
    if is_error {
        return match error_code(text) {
            Some("internal") | None => {
                Outcome::Fail(format!("unexpected error: {}", tail(text, 3)))
            }
            Some(code) if text.contains("Next step:") => {
                if must_contain.is_some() {
                    Outcome::Fail(format!(
                        "expected a result, got Error [{code}]: {}",
                        tail(text, 2)
                    ))
                } else {
                    Outcome::Pass(format!("answered Error [{code}]"))
                }
            }
            Some(code) => Outcome::Fail(format!("Error [{code}] without a next step")),
        };
    }
    match must_contain {
        Some(s) if !text.contains(s) => Outcome::Fail(format!("no {s:?} in: {}", tail(text, 4))),
        _ => Outcome::pass(),
    }
}

fn helper_stub(o: &crate::proc::Output) -> Option<String> {
    stub_crate(&o.all()).filter(|c| c == "fm-helper")
}

pub fn run(ctx: &Ctx, r: &mut Report) {
    fixture_checks(ctx, r);
    fixture_selftest(ctx, r);

    // The helper on its own, with no app behind the socket.
    let v = ctx.helper(&["version"], Duration::from_secs(10));
    r.add(
        "helper: version",
        crate::report::expect(
            v.ok() && v.stdout.starts_with("familiar-mac "),
            tail(&v.all(), 3),
        ),
    );
    app_down(ctx, r);

    let snapshot = ctx.repo.join("crates/fm-ax-api/testdata/textedit.json");
    let app = match ctx.launch_app(Some(&snapshot)) {
        Ok(a) => {
            r.pass("app: launched through LaunchServices in fake-backend mode, socket bound");
            a
        }
        Err(Launch::Stub(c)) => {
            for name in [
                "app: launch in fake-backend mode",
                "helper: status",
                "helper: call",
                "mcp: app up",
                "mcp: drop and reconnect",
                "protocol client",
            ] {
                r.skip(
                    name,
                    format!("{c} is still a stub (the dev app exits at once)"),
                );
            }
            return;
        }
        Err(Launch::Failed(m)) => {
            r.fail("app: launch in fake-backend mode", m);
            return;
        }
    };

    status(ctx, r);
    cli_call(ctx, r);
    app_up(ctx, r, &snapshot);
    protocol_client(ctx, r);
    ctx.stop_app(&app);
    onboarding_on_screen(ctx, r, &snapshot);
}

/// Started hidden (`open -g -j`, as the helper and setup start it), the app
/// still shows its onboarding window on screen: ordering a window front does
/// not unhide a hidden app by itself.
fn onboarding_on_screen(ctx: &Ctx, r: &mut Report, snapshot: &std::path::Path) {
    let name = "app: the onboarding window is on screen after a hidden launch";
    let app = match ctx.launch_app_env(
        Some(snapshot),
        &[("FAMILIAR_MAC_SHOW_ONBOARDING", "1".to_string())],
    ) {
        Ok(a) => a,
        Err(Launch::Stub(c)) => {
            r.skip(name, format!("{c} is still a stub"));
            return;
        }
        Err(Launch::Failed(m)) => {
            r.fail(name, m);
            return;
        }
    };
    let mut seen: Vec<Value> = Vec::new();
    let big_on_screen = |w: &Value| {
        w.get("on_screen") == Some(&Value::Bool(true))
            && w.pointer("/bounds/2")
                .and_then(Value::as_f64)
                .is_some_and(|width| width >= 400.0)
    };
    let shown = crate::proc::wait_until(Duration::from_secs(10), || {
        seen = app
            .pids
            .iter()
            .flat_map(|p| {
                ctx.probe(&["windows", "--pid", &p.to_string()])
                    .and_then(|v| v.as_array().cloned())
                    .unwrap_or_default()
            })
            .collect();
        seen.iter().any(big_on_screen)
    });
    r.add(
        name,
        crate::report::expect(shown, format!("windows of the app: {seen:?}")),
    );
    ctx.stop_app(&app);
}

/// The fixture launched with `open -g -j`: its ready line, its windows in
/// CGWindowList under its pid, and the frontmost app untouched.
fn fixture_checks(ctx: &Ctx, r: &mut Report) {
    let before = ctx.front();
    let f = match ctx.launch_fixture(&[]) {
        Ok(f) => f,
        Err(e) => {
            r.fail("fixture: ready line after open -g -j", e);
            return;
        }
    };
    r.pass("fixture: ready line after open -g -j");
    let want: Vec<i64> = f
        .ready
        .pointer("/value/windows")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|w| w.get("number").and_then(Value::as_i64))
                .collect()
        })
        .unwrap_or_default();
    let pid = f.pid.to_string();
    let mut listed: Vec<i64> = Vec::new();
    crate::proc::wait_until(Duration::from_secs(5), || {
        listed = ctx
            .probe(&["windows", "--pid", &pid])
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|w| w.get("id").and_then(Value::as_i64))
            .collect();
        !want.is_empty() && want.iter().all(|w| listed.contains(w))
    });
    r.add(
        "fixture: its windows are in CGWindowList under its pid",
        crate::report::expect(
            !want.is_empty() && want.iter().all(|w| listed.contains(w)),
            format!("ready listed {want:?}, CGWindowList has {listed:?} for pid {pid}"),
        ),
    );
    let after = ctx.front();
    r.add(
        "fixture: launching it left the frontmost app alone",
        crate::report::expect(before == after, format!("{before:?} became {after:?}")),
    );
    f.stop();
}

/// The signed fixture's own selftest (hardened runtime, web form from the
/// bundle's Resources). Its windows are transparent and it posts nothing to
/// other processes.
fn fixture_selftest(ctx: &Ctx, r: &mut Report) {
    let exe = ctx.fixture.join("Contents/MacOS/familiar-fixture");
    let log = ctx.run.join("fixture-selftest.jsonl");
    let o = crate::proc::run(
        std::process::Command::new(&exe)
            .arg("--selftest")
            .arg("--log")
            .arg(&log),
        Duration::from_secs(90),
    );
    r.add(
        "fixture: --selftest in the signed bundle",
        crate::report::expect(o.ok(), tail(&o.all(), 8)),
    );
}

fn app_down(ctx: &Ctx, r: &mut Report) {
    let _ = std::fs::remove_file(&ctx.sock);
    let mut s = match Session::start(&ctx.helper, &ctx.env()) {
        Ok(s) => s,
        Err(e) => {
            r.fail("mcp: app down", e);
            return;
        }
    };
    match s.initialize() {
        Ok(v) => {
            let name = v.pointer("/serverInfo/name").and_then(Value::as_str);
            r.add(
                "mcp: initialize with the app down",
                crate::report::expect(name == Some("familiar-mac"), format!("serverInfo: {v}")),
            );
        }
        Err(e) => {
            let why = stub_crate(&format!("{e}\n{}", s.stderr()));
            match why {
                Some(c) => r.skip("mcp: app down", format!("{c} is still a stub")),
                None => r.fail("mcp: initialize with the app down", e),
            }
            return;
        }
    }
    match s.tool_names() {
        Ok(t) => r.add(
            "mcp: tools/list with the app down",
            crate::report::expect(
                t.len() == shipped_tools() && t.iter().all(|n| n.starts_with("mac_")),
                format!("{} tools: {t:?}", t.len()),
            ),
        ),
        Err(e) => r.fail("mcp: tools/list with the app down", e),
    }
}

fn status(ctx: &Ctx, r: &mut Report) {
    let o = ctx.helper(&["status", "--json"], Duration::from_secs(20));
    if let Some(c) = helper_stub(&o) {
        r.skip("helper: status", format!("{c} is still a stub"));
        return;
    }
    let v: Option<Value> = serde_json::from_str(o.stdout.trim()).ok();
    r.add(
        "helper: status --json answers with an object",
        crate::report::expect(
            o.ok() && v.as_ref().is_some_and(Value::is_object),
            tail(&o.all(), 4),
        ),
    );
}

fn cli_call(ctx: &Ctx, r: &mut Report) {
    let o = ctx.helper(&["call", "mac_context", "{}"], Duration::from_secs(30));
    if let Some(c) = stub_crate(&o.all()) {
        r.skip("helper: call mac_context", format!("{c} is still a stub"));
        return;
    }
    r.add(
        "helper: call mac_context",
        judge(&o.all(), !o.ok(), Some("TextEdit")),
    );
}

/// One tool call in the session, judged; returns the text.
fn tool(s: &mut Session, r: &mut Report, name: &str, args: Value, must: Option<&str>) -> String {
    match s.call(name, args.clone(), Duration::from_secs(60)) {
        Ok((text, err)) => {
            r.add(&format!("tool {name} {args}"), judge(&text, err, must));
            text
        }
        Err(e) => {
            r.fail(&format!("tool {name} {args}"), e);
            String::new()
        }
    }
}

fn app_up(ctx: &Ctx, r: &mut Report, snapshot: &std::path::Path) {
    let mut s = match Session::start(&ctx.helper, &ctx.env()) {
        Ok(s) => s,
        Err(e) => {
            r.fail("mcp: app up", e);
            return;
        }
    };
    if let Err(e) = s.initialize() {
        match stub_crate(&format!("{e}\n{}", s.stderr())) {
            Some(c) => r.skip("mcp: app up", format!("{c} is still a stub")),
            None => r.fail("mcp: initialize with the app up", e),
        }
        return;
    }
    match s.tool_names() {
        Ok(t) => r.add(
            "mcp: tools/list with the app up",
            crate::report::expect(
                t.len() == shipped_tools(),
                format!("{} tools: {t:?}", t.len()),
            ),
        ),
        Err(e) => r.fail("mcp: tools/list with the app up", e),
    }

    // Each M1 tool against FakeAx (the TextEdit snapshot).
    let app = json!("TextEdit");
    tool(&mut s, r, "mac_context", json!({}), Some("TextEdit"));
    tool(
        &mut s,
        r,
        "mac_read",
        json!({"app": app}),
        Some("Untitled 2"),
    );
    let found = tool(
        &mut s,
        r,
        "mac_find",
        json!({"query": "Save", "app": app}),
        Some("[m"),
    );
    tool(
        &mut s,
        r,
        "mac_get_text",
        json!({"app": app}),
        Some("Dear Sam"),
    );
    let fields = tool(
        &mut s,
        r,
        "mac_find",
        json!({"query": "Save As", "app": app, "role": "text field"}),
        None,
    );
    let area = tool(
        &mut s,
        r,
        "mac_find",
        json!({"query": "text area", "app": app}),
        None,
    );
    let bold = tool(
        &mut s,
        r,
        "mac_find",
        json!({"query": "Bold", "app": app}),
        None,
    );
    match find_ref(&fields, "save as") {
        Some(m) => {
            tool(
                &mut s,
                r,
                "mac_set_value",
                json!({"ref": m, "value": "Letter"}),
                None,
            );
        }
        None => r.skip(
            "tool mac_set_value",
            "mac_find gave no ref for the Save As field",
        ),
    }
    match find_ref(&area, "text area") {
        Some(m) => {
            tool(&mut s, r, "mac_type", json!({"text": "Hi", "ref": m}), None);
        }
        None => r.skip("tool mac_type", "mac_find gave no ref for the text area"),
    }
    match find_ref(&bold, "bold") {
        Some(m) => {
            tool(
                &mut s,
                r,
                "mac_computer",
                json!({"action": "left_click", "ref": m}),
                None,
            );
        }
        None => r.skip("tool mac_computer", "mac_find gave no ref for Bold"),
    }
    tool(&mut s, r, "mac_menu_list", json!({"app": app}), None);
    tool(
        &mut s,
        r,
        "mac_wait_for",
        json!({"app": app, "text": "Dear Sam", "timeout_s": 2}),
        None,
    );
    tool(&mut s, r, "mac_open", json!({"app": app}), None);
    match find_ref(&found, "button save") {
        Some(m) => {
            tool(&mut s, r, "mac_press", json!({"ref": m}), None);
        }
        None => r.skip("tool mac_press", "mac_find gave no ref for the Save button"),
    }

    // Socket drop and reconnect: the app goes away under a live session, then
    // comes back; the session survives and works again.
    let _ = ctx.helper(&["quit"], Duration::from_secs(15));
    let sock = ctx.sock.clone();
    crate::proc::wait_until(Duration::from_secs(10), || !sock.exists());
    match s.call("mac_context", json!({}), Duration::from_secs(40)) {
        Ok((text, err)) => {
            let code = error_code(&text).unwrap_or("");
            r.add(
                "mcp: a call while the app is gone reports it",
                crate::report::expect(
                    err && ["app_not_running", "app_restarted"].contains(&code),
                    format!("got: {}", tail(&text, 3)),
                ),
            );
        }
        Err(e) => r.fail("mcp: a call while the app is gone reports it", e),
    }
    match ctx.launch_app(Some(snapshot)) {
        Ok(_) => match s.call("mac_context", json!({}), Duration::from_secs(40)) {
            Ok((text, err)) => r.add(
                "mcp: reconnects after the app restarts",
                judge(&text, err, Some("TextEdit")),
            ),
            Err(e) => r.fail("mcp: reconnects after the app restarts", e),
        },
        Err(Launch::Stub(c)) => r.skip(
            "mcp: reconnects after the app restarts",
            format!("{c} is still a stub"),
        ),
        Err(Launch::Failed(m)) => r.fail("mcp: relaunch for reconnect", m),
    }
    s.drain(Duration::from_secs(2));
    if s.notifications
        .iter()
        .any(|n| n == "notifications/tools/list_changed")
    {
        r.pass("mcp: notifications/tools/list_changed reached the client");
    } else {
        // The client listed the tools earlier, so the helper tells it to
        // list again when it reconnects to the restarted app.
        r.fail(
            "mcp: notifications/tools/list_changed reached the client",
            "none arrived after the reconnect to the restarted app",
        );
    }
}

fn protocol_client(ctx: &Ctx, r: &mut Report) {
    let dir = ctx.repo.join("tests/protocol");
    let pkg = std::fs::read_to_string(dir.join("package.json")).unwrap_or_default();
    if !dir.join("node_modules").is_dir() || !pkg.contains("\"test:bundle\"") {
        r.skip(
            "protocol client against the dev bundle",
            "tests/protocol has no test:bundle script with node_modules yet (mcp package)",
        );
        return;
    }
    let mut cmd = std::process::Command::new("npm");
    cmd.args(["run", "-s", "test:bundle"]).current_dir(&dir);
    for (k, v) in ctx.env() {
        cmd.env(k, v);
    }
    cmd.env("FM_HELPER", &ctx.helper);
    let o = crate::proc::run(&mut cmd, Duration::from_secs(300));
    r.add(
        "protocol client against the dev bundle",
        crate::report::expect(o.ok(), tail(&o.all(), 10)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn judging_answers() {
        assert_eq!(
            judge(
                "Error [internal]: stub: fm-engine is not built yet\nNext step: x",
                true,
                None
            ),
            Outcome::Skip("fm-engine is still a stub".into())
        );
        assert!(matches!(
            judge("Error [internal]: boom\nNext step: x", true, None),
            Outcome::Fail(_)
        ));
        assert!(matches!(
            judge(
                "Error [not_settable]: no\nNext step: use mac_type",
                true,
                None
            ),
            Outcome::Pass(_)
        ));
        assert!(matches!(
            judge(
                "Error [not_settable]: no\nNext step: x",
                true,
                Some("TextEdit")
            ),
            Outcome::Fail(_)
        ));
        assert!(matches!(
            judge("Error [stale_ref]: gone", true, None),
            Outcome::Fail(_)
        ));
        assert_eq!(
            judge("TextEdit (pid 812)", false, Some("TextEdit")),
            Outcome::pass()
        );
        assert!(matches!(
            judge("Finder", false, Some("TextEdit")),
            Outcome::Fail(_)
        ));
    }
}
