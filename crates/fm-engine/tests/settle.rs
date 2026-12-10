//! Settling on AX notifications after an action (M2, DESIGN 6.1, 19.2):
//! a verdict comes once the app's notifications go quiet, "No change" still
//! takes the full 1.5 s, an app that cannot be observed is polled as in M1,
//! and the whole M1 suite passes with observation off.

// The M1 suites below each bring their own copy of `common`.
#![allow(clippy::duplicate_mod)]

mod common;

// The M1 suites, compiled in again so `fallback_passes_every_old_test` can
// run them in a child process with FakeAx unobservable.
#[path = "actions.rs"]
mod m1_actions;
#[path = "menu.rs"]
mod m1_menu;
#[path = "refs.rs"]
mod m1_refs;
#[path = "wait.rs"]
mod m1_wait;

use std::time::Duration;

use common::*;
use fm_ax_api::names::notification as n;
use fm_ax_api::snapshot::SnapNode;
use fm_proto::results::VerdictCode;
use serde_json::json;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// Subscribes the engine to the app ahead of time (a short wait). An
/// action subscribes with its before snapshot anyway; this keeps the tests
/// about pacing apart from that.
fn subscribe<E: fm_proto::handler::EngineApi>(e: &E, app: &str) {
    ok(
        e,
        &ctx("warm"),
        "mac_wait_for",
        json!({"app": app, "text": "", "timeout_s": 0.1}),
    );
}

/// Times one call on the FakeClock.
fn timed<E: fm_proto::handler::EngineApi>(
    h: &H,
    e: &E,
    tool: &str,
    args: serde_json::Value,
) -> (fm_proto::handler::EngineResult, Duration) {
    let before = h.clock.elapsed();
    let r = call(e, &ctx("s1"), tool, args);
    (r, h.clock.elapsed() - before)
}

#[test]
fn a_sheet_closing_settles_well_inside_the_window() {
    let h = H::new(&["textedit"]);
    h.ax.set_observable(true);
    h.ax.on_perform(13, "AXPress", |t| {
        t.remove(9);
        t.set(2, "AXTitle", json!("Letter.rtf"));
    });
    let e = h.engine();
    let a = ok(&e, &ctx("s1"), "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    subscribe(&e, "TextEdit");
    let (r, spent) = timed(&h, &e, "mac_press", json!({"ref": save}));
    let t = &r.output.text;
    assert!(
        t.lines()
            .nth(1)
            .unwrap()
            .starts_with("Changes: sheet \"Save As\" closed; window title now \"Letter.rtf\""),
        "{t}"
    );
    assert_eq!(t.lines().nth(2), Some("Verified: the sheet is gone."));
    assert_eq!(r.audit.verdict, Some(VerdictCode::Verified));
    let cfg = H::config();
    assert!(spent < cfg.verify_window, "{spent:?}");
    // Checked once the notifications had been quiet for settle_quiet.
    assert_eq!(spent, cfg.settle_quiet);
}

#[test]
fn the_first_action_on_an_app_is_heard_too() {
    let h = H::new(&["textedit"]);
    h.ax.set_observable(true);
    h.ax.on_perform(13, "AXPress", |t| t.remove(9));
    let e = h.engine();
    let a = ok(&e, &ctx("s1"), "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    let (r, spent) = timed(&h, &e, "mac_press", json!({"ref": save}));
    assert_eq!(r.audit.verdict, Some(VerdictCode::Verified));
    // Subscribed with the before snapshot: seen at once, and read again
    // once the sheet's notifications went quiet, not a whole poll later.
    assert_eq!(spent, H::config().settle_quiet);
}

#[test]
fn no_change_still_takes_the_whole_window() {
    let h = H::new(&["fixture_form"]);
    h.ax.set_observable(true);
    let e = h.engine();
    let a = ok(
        &e,
        &ctx("s1"),
        "mac_read",
        json!({"app": "Familiar Fixture"}),
    );
    let help = ref_of(&a, "button \"Help\"");
    subscribe(&e, "Familiar Fixture");
    let (r, spent) = timed(&h, &e, "mac_press", json!({"ref": help}));
    let t = &r.output.text;
    assert!(t.contains("\nChanges: none detected.\n"), "{t}");
    assert!(
        t.contains("No change detected within 1.5 s. Call mac_read to check the window"),
        "{t}"
    );
    assert_eq!(r.audit.verdict, Some(VerdictCode::NoChange));
    assert_eq!(spent, ms(1500));
}

#[test]
fn notifications_without_a_visible_change_are_still_no_change() {
    let h = H::new(&["fixture_form"]);
    h.ax.set_observable(true);
    // The press makes the app send a notification but nothing shown changes.
    let ax = h.ax.clone();
    h.ax.on_perform(1035, "AXPress", move |_| {});
    let e = h.engine();
    let a = ok(
        &e,
        &ctx("s1"),
        "mac_read",
        json!({"app": "Familiar Fixture"}),
    );
    let help = ref_of(&a, "button \"Help\"");
    subscribe(&e, "Familiar Fixture");
    ax.emit(1035, n::AXLayoutChanged);
    let (r, spent) = timed(&h, &e, "mac_press", json!({"ref": help}));
    assert_eq!(r.audit.verdict, Some(VerdictCode::NoChange));
    assert_eq!(spent, ms(1500));
}

#[test]
fn a_new_element_after_a_set_value_settles() {
    let h = H::new(&["fixture_form"]);
    h.ax.set_observable(true);
    // Typing a name makes a hint appear below the field.
    h.ax.on_set(1011, "AXValue", |t, v| {
        t.set(1011, "AXValue", json!(v.as_str().unwrap()));
        t.add_child(
            1002,
            SnapNode::new(1600, "AXStaticText")
                .attr("AXValue", json!("Looks good"))
                .attr("AXFrame", json!([200, 500, 80, 20])),
        )
        .unwrap();
    });
    let e = h.engine();
    let a = ok(
        &e,
        &ctx("s1"),
        "mac_read",
        json!({"app": "Familiar Fixture"}),
    );
    let name = ref_of(&a, "text field \"Name:\"");
    subscribe(&e, "Familiar Fixture");
    let (r, spent) = timed(
        &h,
        &e,
        "mac_set_value",
        json!({"ref": name, "value": "Ann"}),
    );
    assert!(!r.output.is_error, "{}", r.output.text);
    assert_eq!(
        r.audit.verdict,
        Some(VerdictCode::Verified),
        "{}",
        r.output.text
    );
    assert!(
        r.output.text.contains("1 element appeared"),
        "{}",
        r.output.text
    );
    assert!(spent < H::config().verify_window, "{spent:?}");
}

#[test]
fn an_unobservable_app_is_polled_as_in_m1() {
    let h = H::new(&["textedit"]);
    h.ax.set_observable(false);
    h.ax.on_perform(13, "AXPress", |t| t.remove(9));
    let e = h.engine();
    let a = ok(&e, &ctx("s1"), "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    subscribe(&e, "TextEdit");
    let (r, spent) = timed(&h, &e, "mac_press", json!({"ref": save}));
    assert_eq!(r.audit.verdict, Some(VerdictCode::Verified));
    assert_eq!(spent, H::config().poll);
}

#[test]
fn a_menu_item_without_a_window_settles() {
    let h = H::new(&["fixture_form"]);
    h.ax.set_observable(true);
    // Quitting closes the only window.
    h.ax.on_perform(1093, "AXPress", |t| t.remove(1002));
    let e = h.engine();
    subscribe(&e, "Familiar Fixture");
    let (r, spent) = timed(
        &h,
        &e,
        "mac_menu",
        json!({"app": "Familiar Fixture", "path": "Fixture > Quit Familiar Fixture"}),
    );
    assert_eq!(
        r.audit.verdict,
        Some(VerdictCode::Verified),
        "{}",
        r.output.text
    );
    assert!(spent < H::config().verify_window, "{spent:?}");
}

/// Runs the M1 suites compiled into this binary again in a child process
/// with `FM_FAKE_AX_OBSERVABLE=0`, so every FakeAx refuses to subscribe and
/// every action and wait takes the polling fallback.
#[test]
fn fallback_passes_every_old_test() {
    const VAR: &str = "FM_FAKE_AX_OBSERVABLE";
    if std::env::var_os(VAR).is_some() {
        return; // the child itself
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["m1_", "--quiet"])
        .env(VAR, "0")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    let passed: usize = text
        .lines()
        .find_map(|l| {
            l.strip_prefix("test result: ok. ")
                .and_then(|r| r.split(' ').next())
                .and_then(|n| n.parse().ok())
        })
        .unwrap_or(0);
    assert!(passed >= 60, "only {passed} ran:\n{text}");
}
