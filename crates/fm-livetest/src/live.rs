//! The live background suite (DESIGN 15.3, 20.5): the dev app's own
//! Accessibility grant, asked over the socket; then, with the grant, the
//! fixture driven through the real helper, effects checked in the fixture's
//! JSONL log, and the frontmost app and cursor compared before and after.
//! Nothing here clicks, types, moves the mouse, activates an app or opens
//! System Settings; every action goes through the app's AX background path.

use std::time::Duration;

use serde_json::{Value, json};

use crate::bundle::judge;
use crate::ctx::{Ctx, Fixture, Launch, tail};
use crate::mcp::Session;
use crate::parse::{accessibility_grant, error_code, find_ref, listed, stub_crate, window_ref};
use crate::report::{Outcome, Report, expect};

/// Printed, and given as the reason of every skipped test, when the dev app
/// has no grant.
pub const NO_GRANT: &str = "Familiar for Mac (dev) has no Accessibility grant: grant it from its menu bar onboarding, then rerun";

const FIXTURE: &str = "Familiar Fixture";

/// Names of the live tests, for the skip list.
pub const TESTS: &[&str] = &[
    "live: mac_context lists the fixture",
    "live: mac_read shows the form",
    "live: set a text field",
    "live: set a checkbox",
    "live: pick a pop-up item",
    "live: insert text into the text area",
    "live: a password field is refused",
    "live: press the default button",
    "live: open and confirm a sheet",
    "live: wait for an element that appears late",
    "live: a label that changes is reported",
    "live: a slow button times out",
    "live: a nested menu item",
    "live: a disabled menu item",
    "live: the recreating table",
    "live: a key-window-only control",
    "live: frontmost app unchanged",
    "live: cursor unchanged",
];

/// The M2 live tests (DESIGN 16): each skips, with a message, when the
/// tool or parameter it needs is not listed by this build.
pub const M2_TESTS: &[&str] = &[
    "live m2: mac_key into the key log",
    "live m2: mac_window move, resize, minimize, restore",
    "live m2: mac_batch fills the form",
    "live m2: page through the 500-row table",
    "live m2: a ref survives the recreating table",
    "live m2: mac_wait_for on the timing window",
];

pub struct Options {
    pub apps: bool,
    pub record: bool,
}

pub fn run(ctx: &Ctx, r: &mut Report, opt: &Options) {
    let app = match ctx.launch_app(None) {
        Ok(a) => a,
        Err(Launch::Stub(c)) => {
            let why = format!(
                "{c} is still a stub, so the dev app cannot report its Accessibility grant yet"
            );
            println!("live: skipped: {why}");
            r.skip("live suite", why);
            return;
        }
        Err(Launch::Failed(m)) => {
            r.fail("live: launch the dev app", m);
            return;
        }
    };
    let grant = grant(ctx, r);
    match grant {
        Some(true) => {
            suite(ctx, r, opt);
        }
        Some(false) => {
            println!("live: skipped: {NO_GRANT}");
            for t in TESTS.iter().chain(M2_TESTS).chain(crate::pixels::TESTS) {
                r.skip(t, NO_GRANT);
            }
        }
        None => {}
    }
    ctx.stop_app(&app);
}

/// The grant as the dev app reports it through `familiar-mac status --json`.
pub(crate) fn grant(ctx: &Ctx, r: &mut Report) -> Option<bool> {
    let o = ctx.helper(&["status", "--json"], Duration::from_secs(20));
    if let Some(c) = stub_crate(&o.all()) {
        let why = format!(
            "{c} is still a stub, so the dev app's Accessibility grant cannot be asked for yet"
        );
        println!("live: skipped: {why}");
        r.skip("live suite", why);
        return None;
    }
    let v: Value = match serde_json::from_str(o.stdout.trim()) {
        Ok(v) => v,
        Err(_) => {
            r.fail(
                "live: familiar/status",
                format!("not JSON: {}", tail(&o.all(), 4)),
            );
            return None;
        }
    };
    match accessibility_grant(&v) {
        Some(g) => {
            r.pass("live: the dev app reports its own Accessibility grant");
            Some(g)
        }
        None => {
            r.fail(
                "live: familiar/status",
                format!("no Accessibility grant field in {v}"),
            );
            None
        }
    }
}

fn call(s: &mut Session, tool: &str, args: Value) -> (String, bool) {
    s.call(tool, args, Duration::from_secs(60))
        .unwrap_or_else(|e| (format!("Error [harness]: {e}\nNext step: none"), true))
}

/// The arguments that aim a tool at one fixture window by its `w<id>`
/// (`form`, `list`, `dialogs`, `timing`). `app` alone names the app's
/// default window (focused, else main, else frontmost), and the fixture's
/// controls live in several windows, so each check names its own.
fn on(f: &Fixture, window: &str) -> Value {
    match f.window(window) {
        Some(w) => json!({ "window": w }),
        None => json!({ "app": FIXTURE }),
    }
}

/// `target` plus more arguments.
fn with(target: &Value, more: Value) -> Value {
    let mut v = target.clone();
    if let (Some(o), Value::Object(m)) = (v.as_object_mut(), more) {
        o.extend(m);
    }
    v
}

/// `mac_find` in `target`, then the first ref on a line with every word of
/// `line_words`.
fn find(s: &mut Session, target: &Value, query: &str, line_words: &str) -> Option<String> {
    let (text, _) = call(s, "mac_find", with(target, json!({ "query": query })));
    find_ref(&text, line_words)
}

fn press(s: &mut Session, target: &Value, query: &str) -> Result<(String, bool), String> {
    let m = find(s, target, query, query).ok_or_else(|| format!("mac_find found no {query:?}"))?;
    Ok(call(s, "mac_press", json!({"ref": m})))
}

fn logged(f: &Fixture, event: &str, control: &str, value: Option<Value>) -> Outcome {
    expect(
        f.wait_for(Duration::from_secs(4), event, control, value.as_ref()),
        format!("the fixture log has no {event} {control} {value:?}"),
    )
}

/// The form.submit lines in the fixture log.
fn submits(lines: &[Value]) -> usize {
    lines
        .iter()
        .filter(|l| l.get("control").and_then(Value::as_str) == Some("form.submit"))
        .count()
}

/// The mac_batch verdict once the values are in: the batch did not fail,
/// and it pressed Submit exactly once (`before` and `after` count the
/// form.submit lines around the call).
fn batch_outcome(is_error: bool, text: &str, before: usize, after: usize) -> Outcome {
    if is_error {
        return Outcome::Fail(format!("mac_batch returned an error: {}", tail(text, 3)));
    }
    match after.saturating_sub(before) {
        1 => Outcome::pass(),
        0 => Outcome::Fail(format!("Submit was not pressed: {}", tail(text, 3))),
        n => Outcome::Fail(format!("Submit was pressed {n} times: {}", tail(text, 3))),
    }
}

fn suite(ctx: &Ctx, r: &mut Report, opt: &Options) {
    let fixture = match ctx.launch_fixture(&["--menu-bar"]) {
        Ok(f) => f,
        Err(e) => {
            r.fail("live: launch the fixture", e);
            return;
        }
    };
    let front_before = ctx.front();
    let cursor_before = ctx.cursor();
    let mut s = match Session::start(&ctx.helper, &ctx.env()) {
        Ok(s) => s,
        Err(e) => {
            r.fail("live: mcp session", e);
            fixture.stop();
            return;
        }
    };
    if let Err(e) = s.initialize() {
        r.fail("live: mcp initialize", e);
        fixture.stop();
        return;
    }
    let f = &fixture;
    let form = on(f, "form");
    let list = on(f, "list");
    let dialogs = on(f, "dialogs");
    let timing = on(f, "timing");

    let (t, e) = call(&mut s, "mac_context", json!({}));
    r.add(TESTS[0], judge(&t, e, Some(FIXTURE)));
    let (t, e) = call(&mut s, "mac_read", json!({"app": FIXTURE}));
    r.add(TESTS[1], judge(&t, e, Some("Fixture Form")));

    match find(&mut s, &form, "Name text field", "name") {
        Some(m) => {
            call(
                &mut s,
                "mac_set_value",
                json!({"ref": m, "value": "Ada Lovelace"}),
            );
            r.add(
                TESTS[2],
                logged(f, "value", "form.name", Some(json!("Ada Lovelace"))),
            );
        }
        None => r.fail(TESTS[2], "mac_find found no Name field"),
    }
    match find(&mut s, &form, "I agree", "agree") {
        Some(m) => {
            call(&mut s, "mac_set_value", json!({"ref": m, "value": true}));
            r.add(
                TESTS[3],
                logged(f, "value", "form.agree", Some(json!(true))),
            );
        }
        None => r.fail(TESTS[3], "mac_find found no I agree checkbox"),
    }
    match find(&mut s, &form, "Color pop up", "color") {
        Some(m) => {
            call(&mut s, "mac_set_value", json!({"ref": m, "value": "Green"}));
            r.add(
                TESTS[4],
                logged(f, "value", "form.color", Some(json!("Green"))),
            );
        }
        None => r.fail(TESTS[4], "mac_find found no Color pop-up"),
    }
    match find(&mut s, &form, "Notes text area", "notes") {
        Some(m) => {
            call(&mut s, "mac_type", json!({"text": " P.S.", "ref": m}));
            let ok = crate::proc::wait_until(Duration::from_secs(4), || {
                f.lines().iter().any(|l| {
                    l.get("control").and_then(Value::as_str) == Some("form.notes")
                        && l.get("value")
                            .and_then(Value::as_str)
                            .is_some_and(|v| v.contains("P.S."))
                })
            });
            r.add(TESTS[5], expect(ok, "the notes never contained \"P.S.\""));
        }
        None => r.fail(TESTS[5], "mac_find found no Notes text area"),
    }
    match find(&mut s, &form, "Password", "password") {
        Some(m) => {
            let (t, _) = call(
                &mut s,
                "mac_set_value",
                json!({"ref": m, "value": "hunter2"}),
            );
            let changed = f.has("value", "form.password", None);
            r.add(
                TESTS[6],
                expect(
                    error_code(&t) == Some("refused_field") && !changed,
                    format!("got {}; password changed: {changed}", tail(&t, 2)),
                ),
            );
        }
        None => r.fail(TESTS[6], "mac_find found no Password field"),
    }
    match press(&mut s, &form, "Submit") {
        Ok(_) => r.add(TESTS[7], logged(f, "action", "form.submit", None)),
        Err(e) => r.fail(TESTS[7], e),
    }
    match press(&mut s, &dialogs, "Show Sheet") {
        Ok(_) => {
            call(
                &mut s,
                "mac_wait_for",
                with(&dialogs, json!({"element": "OK button", "timeout_s": 5})),
            );
            match find(&mut s, &dialogs, "OK button", "ok") {
                Some(m) => {
                    call(&mut s, "mac_press", json!({"ref": m}));
                    r.add(TESTS[8], logged(f, "close", "dialogs.sheet", None));
                }
                None => r.fail(TESTS[8], "mac_find found no OK button in the sheet"),
            }
        }
        Err(e) => r.fail(TESTS[8], e),
    }
    match press(&mut s, &timing, "Show Later") {
        Ok(_) => {
            let (t, e) = call(
                &mut s,
                "mac_wait_for",
                with(&timing, json!({"element": "Arrived", "timeout_s": 5})),
            );
            let o = judge(&t, e, None);
            r.add(
                TESTS[9],
                match o {
                    Outcome::Pass(_) if !e => logged(f, "appear", "timing.later.button", None),
                    other => other,
                },
            );
        }
        Err(e) => r.fail(TESTS[9], e),
    }
    match press(&mut s, &timing, "Change Label") {
        Ok((t, _)) => r.add(
            TESTS[10],
            match logged(f, "label", "timing.label", None) {
                Outcome::Pass(_) => expect(
                    t.contains("Changed"),
                    format!("the result did not report the change: {}", tail(&t, 3)),
                ),
                o => o,
            },
        ),
        Err(e) => r.fail(TESTS[10], e),
    }
    match press(&mut s, &timing, "Slow Button") {
        Ok((t, _)) => {
            let started = f.has("slow_start", "timing.slow", None);
            r.add(
                TESTS[11],
                expect(
                    started && error_code(&t) == Some("ax_timeout"),
                    format!("slow_start logged: {started}; result: {}", tail(&t, 2)),
                ),
            );
            f.wait_for(Duration::from_secs(6), "slow_end", "timing.slow", None);
        }
        Err(e) => r.fail(TESTS[11], e),
    }
    let (t, e) = call(
        &mut s,
        "mac_menu",
        json!({"app": FIXTURE, "path": "Actions > Nested > Deeper > Leaf Item"}),
    );
    r.add(
        TESTS[12],
        match judge(&t, e, None) {
            Outcome::Pass(_) => logged(f, "menu", "menu.leaf", None),
            o => o,
        },
    );
    let (t, _) = call(
        &mut s,
        "mac_menu",
        json!({"app": FIXTURE, "path": "Actions > Disabled Item"}),
    );
    r.add(
        TESTS[13],
        expect(
            // The fixture is in the background, so the engine may bring it
            // forward for this step (DECISIONS 25): the item stays disabled
            // there too. While the user is active it is not brought forward
            // and the answer is needs_foreground. Either way nothing fires.
            matches!(
                error_code(&t),
                Some("menu_item_disabled") | Some("needs_foreground")
            ) && !f.has("menu", "menu.disabled", None),
            tail(&t, 2),
        ),
    );
    match press(&mut s, &list, "Add Task") {
        Ok(_) => {
            // The table shows four rows; rows scrolled out of its scroll
            // area are counted, not listed (M2), so read it as a page.
            let (hits, _) = call(
                &mut s,
                "mac_find",
                with(&list, json!({"query": "Tasks", "role": "table"})),
            );
            let t = match find_ref(&hits, "tasks") {
                Some(m) => {
                    call(
                        &mut s,
                        "mac_read",
                        json!({"ref_id": m, "offset": 0, "limit": 20}),
                    )
                    .0
                }
                None => call(&mut s, "mac_read", list.clone()).0,
            };
            r.add(
                TESTS[14],
                match logged(f, "action", "list.live.add", Some(json!(6))) {
                    Outcome::Pass(_) => {
                        expect(t.contains("Task 6"), "mac_read does not show Task 6")
                    }
                    o => o,
                },
            );
        }
        Err(e) => r.fail(TESTS[14], e),
    }
    match press(&mut s, &timing, "Key Only") {
        Ok((t, _)) => r.add(
            TESTS[15],
            expect(
                f.wait_for(Duration::from_secs(3), "ignored", "timing.keyonly", None)
                    && !t.contains("Verified"),
                format!("the press was not reported as unverified: {}", tail(&t, 2)),
            ),
        ),
        Err(e) => r.fail(TESTS[15], e),
    }

    m2(&mut s, r, f);
    crate::pixels::run(&mut s, r, f);

    let front_after = ctx.front();
    let cursor_after = ctx.cursor();
    r.add(
        TESTS[16],
        expect(
            front_before == front_after,
            format!("{front_before:?} became {front_after:?}"),
        ),
    );
    r.add(
        TESTS[17],
        expect(
            cursor_before == cursor_after,
            format!("{cursor_before:?} became {cursor_after:?}"),
        ),
    );

    if opt.apps {
        apps(ctx, &mut s, r);
    }
    if opt.record {
        record(ctx, r, FIXTURE, "fixture");
        if opt.apps {
            for (name, file) in [
                ("Finder", "finder"),
                ("TextEdit", "textedit"),
                ("Safari", "safari"),
            ] {
                record(ctx, r, name, file);
            }
        }
    }
    fixture.stop();
}

/// The tool (and parameter) a test needs, or the skip message.
fn need(tools: &[Value], tool: &str, param: Option<&str>) -> Result<(), String> {
    if listed(tools, tool, param) {
        return Ok(());
    }
    Err(match param {
        Some(p) => format!("{tool} has no {p} parameter in this build"),
        None => format!("{tool} is not listed by this build"),
    })
}

/// The M2 tests, through the same session. Each calls tools as JSON
/// through the helper and checks the fixture's log.
fn m2(s: &mut Session, r: &mut Report, f: &Fixture) {
    let tools = match s.tools() {
        Ok(t) => t,
        Err(e) => {
            for t in M2_TESTS {
                r.fail(t, format!("tools/list: {e}"));
            }
            return;
        }
    };
    let (ctx_text, _) = call(s, "mac_context", json!({"app": FIXTURE}));
    let (form, list, timing) = (on(f, "form"), on(f, "list"), on(f, "timing"));

    // mac_key: pid-targeted key events into the Key Log, which is in the
    // form window (where such events go; Tab keeps clear of its default
    // button, which Return would press).
    match need(&tools, "mac_key", None) {
        Err(why) => r.skip(M2_TESTS[0], why),
        Ok(()) => match find(s, &form, "Key Log", "key log") {
            Some(m) => {
                let (t, e) = call(s, "mac_key", json!({"text": "h i Tab", "ref": m}));
                let got = |c: &str| {
                    f.wait_for(Duration::from_secs(4), "key", "form.keys", None)
                        && f.lines().iter().any(|l| {
                            l.get("event").and_then(Value::as_str) == Some("key")
                                && l.pointer("/value/chars").and_then(Value::as_str) == Some(c)
                        })
                };
                r.add(
                    M2_TESTS[0],
                    expect(
                        !e && got("h") && got("i"),
                        format!("the key log has no h and i: {}", tail(&t, 3)),
                    ),
                );
            }
            None => r.fail(M2_TESTS[0], "mac_find found no Key Log"),
        },
    }

    // mac_window on the list window.
    match (
        need(&tools, "mac_window", None),
        window_ref(&ctx_text, "Fixture List"),
    ) {
        (Err(why), _) => r.skip(M2_TESTS[1], why),
        (Ok(()), None) => r.fail(M2_TESTS[1], "mac_context lists no Fixture List window"),
        (Ok(()), Some(w)) => {
            let steps = [
                (
                    json!({"window": w, "action": "move", "x": 600, "y": 100}),
                    "moved",
                ),
                (
                    json!({"window": w, "action": "resize", "width": 600, "height": 700}),
                    "resized",
                ),
                (json!({"window": w, "action": "minimize"}), "minimized"),
                (json!({"window": w, "action": "restore"}), "deminiaturized"),
            ];
            // The fixture keeps its window frame between runs, so a window
            // already at the target would log no change: start elsewhere.
            let _ = call(
                s,
                "mac_window",
                json!({"window": w, "action": "move", "x": 560, "y": 140}),
            );
            let _ = call(
                s,
                "mac_window",
                json!({"window": w, "action": "resize", "width": 560, "height": 640}),
            );
            let mut outcome = Outcome::pass();
            for (args, change) in steps {
                let (t, e) = call(s, "mac_window", args);
                let seen = crate::proc::wait_until(Duration::from_secs(4), || {
                    f.lines().iter().any(|l| {
                        l.get("event").and_then(Value::as_str) == Some("window")
                            && l.get("control").and_then(Value::as_str) == Some("list")
                            && l.pointer("/value/change").and_then(Value::as_str) == Some(change)
                    })
                });
                if e || !seen {
                    outcome = Outcome::Fail(format!(
                        "no window {change} line in the log: {}",
                        tail(&t, 3)
                    ));
                    break;
                }
            }
            r.add(M2_TESTS[1], outcome);
        }
    }

    // mac_batch fills the form in one call.
    match need(&tools, "mac_batch", None) {
        Err(why) => r.skip(M2_TESTS[2], why),
        Ok(()) => {
            let refs = (
                find(s, &form, "Name text field", "name"),
                find(s, &form, "City combo box", "city"),
                find(s, &form, "Submit", "submit"),
            );
            match refs {
                (Some(name), Some(city), Some(submit)) => {
                    // Counted first, so the check needs no earlier test's press.
                    let before = submits(&f.lines());
                    let (t, e) = call(
                        s,
                        "mac_batch",
                        json!({"actions": [
                            {"name": "mac_set_value", "input": {"ref": name, "value": "Grace Hopper"}},
                            {"name": "mac_set_value", "input": {"ref": city, "value": "Oslo"}},
                            {"name": "mac_press", "input": {"ref": submit}}
                        ]}),
                    );
                    // An error result fails the test even when the values landed.
                    let outcome = if e {
                        batch_outcome(e, &t, before, before)
                    } else {
                        match logged(f, "value", "form.name", Some(json!("Grace Hopper"))) {
                            Outcome::Pass(_) => {
                                match logged(f, "value", "form.city", Some(json!("Oslo"))) {
                                    Outcome::Pass(_) => {
                                        crate::proc::wait_until(Duration::from_secs(4), || {
                                            submits(&f.lines()) > before
                                        });
                                        batch_outcome(e, &t, before, submits(&f.lines()))
                                    }
                                    o => o,
                                }
                            }
                            o => o,
                        }
                    };
                    r.add(M2_TESTS[2], outcome);
                }
                _ => r.fail(M2_TESTS[2], "mac_find found no Name, City or Submit"),
            }
        }
    }

    // Paging through the 500-row table.
    match need(&tools, "mac_read", Some("offset")) {
        Err(why) => r.skip(M2_TESTS[3], why),
        Ok(()) => match find(s, &list, "Invoices table", "invoices") {
            Some(m) => {
                let (t, e) = call(
                    s,
                    "mac_read",
                    with(&list, json!({"ref_id": m, "offset": 245, "limit": 10})),
                );
                r.add(
                    M2_TESTS[3],
                    expect(
                        !e && t.contains("Invoice 1250") && t.contains("$250.00"),
                        format!("row 250 not shown: {}", tail(&t, 4)),
                    ),
                );
            }
            None => r.fail(M2_TESTS[3], "mac_find found no Invoices table"),
        },
    }

    // A ref taken before the recreating table rebuilt its rows.
    match (
        find(s, &list, "Task 2", "task 2"),
        find(s, &list, "Add Task", "add task"),
    ) {
        (Some(task), Some(add)) => {
            call(s, "mac_press", json!({"ref": add}));
            f.wait_for(Duration::from_secs(4), "reload", "list.live", None);
            let (t, _) = call(s, "mac_press", json!({"ref": task}));
            r.add(
                M2_TESTS[4],
                match error_code(&t) {
                    Some(code) => Outcome::Fail(format!("the old ref failed: Error [{code}]")),
                    None => logged(f, "select", "list.live", Some(json!(1))),
                },
            );
        }
        _ => r.fail(M2_TESTS[4], "mac_find found no Task 2 or Add Task"),
    }

    // mac_wait_for answers soon after the label changes.
    match (
        window_ref(&ctx_text, "Fixture Timing"),
        find(s, &timing, "Change Label", "change label"),
    ) {
        (Some(w), Some(b)) => {
            let before = f
                .lines()
                .iter()
                .filter(|l| l.get("event").and_then(Value::as_str) == Some("label"))
                .count();
            let want = format!("Changed {}", before + 1);
            call(s, "mac_press", json!({"ref": b}));
            let start = std::time::Instant::now();
            let (t, e) = call(
                s,
                "mac_wait_for",
                json!({"window": w, "text": want, "timeout_s": 5}),
            );
            let took = start.elapsed();
            r.add(
                M2_TESTS[5],
                expect(
                    !e && took < Duration::from_secs(3),
                    format!("waited {took:?} for {want:?}: {}", tail(&t, 2)),
                ),
            );
        }
        _ => r.fail(
            M2_TESTS[5],
            "no Fixture Timing window or Change Label button",
        ),
    }
}

/// TextEdit, Finder and Safari: reads only, and only apps that already run.
fn apps(ctx: &Ctx, s: &mut Session, r: &mut Report) {
    let running: Vec<String> = ctx
        .probe(&["apps"])
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|a| a.get("name").and_then(Value::as_str).map(String::from))
        .collect();
    for app in ["Finder", "TextEdit", "Safari"] {
        let name = format!("apps: mac_read {app}");
        if !running.iter().any(|n| n == app) {
            r.skip(
                &name,
                format!("{app} is not running (the suite never launches it)"),
            );
            continue;
        }
        let (t, e) = call(s, "mac_read", json!({"app": app}));
        r.add(&name, judge(&t, e, None));
    }
}

/// `--record`: asks the app for a snapshot of `app` into
/// crates/fm-engine/testdata/recorded/<file>.json.
fn record(ctx: &Ctx, r: &mut Report, app: &str, file: &str) {
    let dir = ctx.repo.join("crates/fm-engine/testdata/recorded");
    let out = dir.join(format!("{file}.json"));
    let _ = std::fs::create_dir_all(&dir);
    let o = ctx.helper(
        &["snapshot", app, &out.display().to_string()],
        Duration::from_secs(60),
    );
    let name = format!("record: {app}");
    if o.all().contains("unknown command") || stub_crate(&o.all()).is_some() {
        r.skip(
            &name,
            "the helper has no `snapshot <app> <out.json>` command yet (it needs a familiar/snapshot admin method in fm-app built on fm_ax_live::record)",
        );
        return;
    }
    r.add(&name, expect(o.ok() && out.is_file(), tail(&o.all(), 4)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_batch_check_counts_only_its_own_press_and_fails_on_error() {
        let pass = |o: Outcome| matches!(o, Outcome::Pass(_));
        // No earlier press in the log: one new line is a pass.
        assert!(pass(batch_outcome(false, "ok", 0, 1)));
        // An earlier test pressed Submit: still exactly one more.
        assert!(pass(batch_outcome(false, "ok", 1, 2)));
        assert!(!pass(batch_outcome(false, "ok", 1, 1)));
        assert!(!pass(batch_outcome(false, "ok", 0, 2)));
        // A batch that reports an error fails even if Submit was pressed.
        assert!(!pass(batch_outcome(true, "Error [stale_ref]: x", 0, 1)));
        let lines = vec![
            json!({"event": "action", "control": "form.submit"}),
            json!({"event": "value", "control": "form.name"}),
            json!({"event": "action", "control": "form.submit"}),
        ];
        assert_eq!(submits(&lines), 2);
    }
}
