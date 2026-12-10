//! Narrow close and quit for refused apps (DECISIONS 28, DESIGN 6.2, 11.3):
//! `mac_window` close presses the window's own close button and reads
//! nothing else; `mac_quit` asks the app to quit through the platform,
//! never through accessibility; a fixed entry stays refused; everything
//! else on a refused app stays refused. Also `mac_quit` on an ordinary app.
//!
//! The Writer snapshot (pid 900, windows w9000 "Report.txt" and w9001
//! "Notes") is made a refused app by adding its bundle id to the list.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use fm_ax_api::Platform;
use fm_ax_api::fake::{FakeAx, FakeClock, FakePlatform};
use fm_ax_api::snapshot::SnapNode;
use fm_engine::Engine;
use fm_proto::errors::ErrorCode;
use fm_proto::policy::RefusedRules;
use fm_proto::results::VerdictCode;
use serde_json::json;

const WRITER: i32 = 900;
const REPORT_WIN: u64 = 90002;
const REPORT_CLOSE: u64 = 90010;
const REPORT_TEXT: u64 = 90020;
const NOTES_WIN: u64 = 90003;
const NOTES_CLOSE: u64 = 90030;

/// Rules that refuse Writer as a whole, like a password manager.
fn writer_refused() -> RefusedRules {
    let mut r = RefusedRules::defaults();
    r.add_app("com.example.Writer", "Writer");
    r
}

fn engine_with(h: &H, rules: RefusedRules) -> Engine<FakeAx, FakePlatform, FakeClock> {
    Engine::with_config(
        h.ax.clone(),
        h.platform.clone(),
        h.clock.clone(),
        Arc::new(rules),
        H::config(),
    )
}

/// Pressing `button` closes window `win` (its node and its CG window id).
fn closes(h: &H, button: u64, win: u64, id: u32) {
    let p = h.platform.clone();
    h.ax.on_perform(button, "AXPress", move |t| {
        t.remove(win);
        let mut ws = p.windows();
        ws.retain(|w| w.id != id);
        p.set_windows(ws);
    });
}

/// Every attribute name the engine read from or wrote to `el`.
fn names_on(h: &H, el: u64) -> Vec<String> {
    h.ax.calls()
        .iter()
        .filter(|c| c.el == el)
        .filter_map(|c| c.name.clone())
        .collect()
}

#[test]
fn a_refused_apps_window_closes_by_its_close_button_alone() {
    let h = H::new(&["window_writer"]);
    closes(&h, REPORT_CLOSE, REPORT_WIN, 9000);
    let e = engine_with(&h, writer_refused());
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": "w9000", "action": "close"}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert_eq!(
        t,
        "Pressed the close button of window w9000 in Writer by AX press.\n\
         Changes: window w9000 closed.\n\
         Verified: the window closed.\n\
         Note: Writer is on the always-refused list. Only that window's close button was pressed; nothing in it was read."
    );
    assert_eq!(h.ax.performs(), vec![(REPORT_CLOSE, "AXPress".to_string())]);
    // Nothing of the window's content: no title, no value, no text area.
    for c in h.ax.calls() {
        let n = c.name.clone().unwrap_or_default();
        assert!(!n.contains("AXTitle") && !n.contains("AXValue"), "{c:?}");
        assert_ne!(c.el, REPORT_TEXT, "{c:?}");
    }
    // The window itself: its frame and minimized state (to match the id),
    // and where its close button is; the button: role, subrole, enabled.
    for n in names_on(&h, REPORT_WIN) {
        assert!(
            [
                "AXFrame,AXPosition,AXSize,AXMinimized",
                "AXCloseButton",
                "AXChildren"
            ]
            .contains(&n.as_str()),
            "{n}"
        );
    }
    for n in names_on(&h, REPORT_CLOSE) {
        assert!(
            ["AXRole,AXSubrole,AXEnabled", "AXPress"].contains(&n.as_str()),
            "{n}"
        );
    }
    assert!(r.audit.refused.is_none(), "not a refusal: it was done");
    assert_eq!(r.audit.route.as_deref(), Some("close-button-refused-app"));
    assert_eq!(r.audit.verdict, Some(VerdictCode::Verified));
    let target = r.audit.target.clone().unwrap();
    assert_eq!(target.window.as_deref(), Some("w9000"));
    assert!(target.title.is_none());
    assert_eq!(target.element.unwrap().role, "close button");
}

#[test]
fn a_close_button_found_only_among_the_children_works_too() {
    let h = H::new(&["window_writer"]);
    // Notes has its button as a child; take the attribute away as well.
    h.ax.with_tree(|t| t.set(NOTES_WIN, "AXCloseButton", serde_json::Value::Null));
    closes(&h, NOTES_CLOSE, NOTES_WIN, 9001);
    let e = engine_with(&h, writer_refused());
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": "w9001", "action": "close"}),
    );
    assert!(t.contains("Verified: the window closed."), "{t}");
    assert_eq!(h.ax.performs(), vec![(NOTES_CLOSE, "AXPress".to_string())]);
}

#[test]
fn a_window_that_stays_is_left_to_the_user() {
    let h = H::new(&["window_writer"]);
    // The app answers with a save sheet: the window stays.
    h.ax.on_perform(REPORT_CLOSE, "AXPress", |t| {
        t.add_child(
            REPORT_WIN,
            SnapNode::new(90050, "AXSheet").attr("AXDescription", json!("Save changes?")),
        )
        .unwrap();
    });
    let e = engine_with(&h, writer_refused());
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": "w9000", "action": "close"}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(t.contains("Changes: none detected."), "{t}");
    assert!(
        t.contains("Unverifiable: window w9000 is still open after 1.5 s, and Familiar for Mac does not read a refused app's windows, so it cannot tell whether Writer is asking the user something (for example whether to save changes)."),
        "{t}"
    );
    assert!(
        t.contains("Note: if Writer is asking, ask the user to answer it; Familiar for Mac never touches it."),
        "{t}"
    );
    // The sheet was never read or pressed.
    assert!(
        h.ax.calls().iter().all(|c| c.el != 90050),
        "{:?}",
        h.ax.calls()
    );
    assert_eq!(h.ax.performs(), vec![(REPORT_CLOSE, "AXPress".to_string())]);
    assert_eq!(r.audit.verdict, Some(VerdictCode::Unverifiable));
}

#[test]
fn a_disabled_close_button_is_not_pressed() {
    let h = H::new(&["window_writer"]);
    h.ax.with_tree(|t| t.set(REPORT_CLOSE, "AXEnabled", json!(false)));
    let e = engine_with(&h, writer_refused());
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": "w9000", "action": "close"}),
        ErrorCode::NotSettable,
    );
    assert!(
        t.contains("is disabled: Writer may be asking the user something"),
        "{t}"
    );
    assert!(h.ax.performs().is_empty());
}

#[test]
fn everything_else_on_a_refused_window_stays_refused() {
    let h = H::new(&["window_writer"]);
    let e = engine_with(&h, writer_refused());
    let c = ctx("s1");
    for action in ["minimize", "raise", "zoom", "fullscreen"] {
        let r = call(
            &e,
            &c,
            "mac_window",
            json!({"window": "w9000", "action": action}),
        );
        assert!(
            r.output
                .text
                .starts_with("Error [refused_app]: Writer is on the always-refused list."),
            "{action}: {}",
            r.output.text
        );
        // The error says what is still allowed.
        assert!(r.output.text.contains("mac_quit"), "{}", r.output.text);
    }
    for (tool, args) in [
        ("mac_read", json!({"window": "w9000"})),
        ("mac_find", json!({"query": "close", "app": "Writer"})),
        ("mac_menu", json!({"app": "Writer", "path": "File > Close"})),
        ("mac_menu_list", json!({"app": "Writer"})),
    ] {
        fails(&e, &c, tool, args, ErrorCode::RefusedApp);
    }
    assert!(h.ax.performs().is_empty() && h.ax.sets().is_empty());
}

#[test]
fn a_fixed_entry_is_never_closed_or_quit() {
    let mut h = H::new(&["textedit"]);
    h.add_plain_app(
        950,
        "com.apple.loginwindow",
        "loginwindow",
        Some(fm_ax_api::Rect::new(0.0, 0.0, 800.0, 600.0)),
    );
    let e = h.engine();
    let c = ctx("s1");
    let t = fails(
        &e,
        &c,
        "mac_window",
        json!({"window": "w9500", "action": "close"}),
        ErrorCode::RefusedApp,
    );
    assert!(!t.contains("mac_quit"), "{t}");
    fails(
        &e,
        &c,
        "mac_quit",
        json!({"app": "pid:950"}),
        ErrorCode::RefusedApp,
    );
    assert!(h.platform.terminated().is_empty());
    assert!(h.ax.performs().is_empty());
}

#[test]
fn a_refused_system_settings_pane_window_can_be_closed() {
    let h = H::new(&["settings_privacy"]);
    h.ax.with_tree(|t| {
        t.add_child(
            3002,
            SnapNode::new(3090, "AXButton")
                .attr("AXSubrole", json!("AXCloseButton"))
                .attr("AXEnabled", json!(true))
                .attr("AXFrame", json!([208, 106, 14, 16]))
                .action("AXPress"),
        )
        .unwrap();
    });
    closes(&h, 3090, 3002, 5001);
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": "w5001", "action": "close"}),
    );
    assert!(
        t.starts_with("Pressed the close button of window w5001 in System Settings by AX press."),
        "{t}"
    );
    assert!(t.contains("Verified: the window closed."), "{t}");
    assert!(
        t.contains("Note: The System Settings pane \"Privacy & Security\" is on the always-refused list. Only that window's close button was pressed"),
        "{t}"
    );
    assert_eq!(h.ax.performs(), vec![(3090, "AXPress".to_string())]);
}

#[test]
fn quit_asks_the_platform_and_sees_the_app_go() {
    let h = H::new(&["textedit", "finder"]);
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_quit",
        json!({"app": "Finder", "action_summary": "Quits Finder"}),
    );
    let t = &r.output.text;
    assert_eq!(
        t,
        "Asked Finder (com.apple.finder) pid:400 to quit by NSRunningApplication terminate, as its Quit menu item does.\n\
         Changes: Finder quit.\n\
         Verified: Finder is no longer running."
    );
    assert_eq!(h.platform.terminated(), vec![400]);
    // Through the platform, never through accessibility.
    assert!(h.ax.performs().is_empty() && h.ax.sets().is_empty());
    assert_eq!(r.audit.route.as_deref(), Some("terminate"));
    assert_eq!(r.audit.verdict, Some(VerdictCode::Verified));
}

#[test]
fn quit_of_a_refused_app_reads_nothing_of_it() {
    let h = H::new(&["window_writer"]);
    let e = engine_with(&h, writer_refused());
    let r = call(&e, &ctx("s1"), "mac_quit", json!({"app": "Writer"}));
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(t.contains("Verified: Writer is no longer running."), "{t}");
    assert!(
        t.contains("Note: Writer is on the always-refused list. Only the quit request was sent; nothing in Writer was read or pressed."),
        "{t}"
    );
    assert_eq!(h.platform.terminated(), vec![WRITER]);
    // Not one accessibility call reached the app.
    assert!(h.ax.calls().is_empty(), "{:?}", h.ax.calls());
    assert_eq!(r.audit.route.as_deref(), Some("terminate-refused-app"));
    assert!(r.audit.refused.is_none());
}

#[test]
fn a_refused_app_that_stays_is_asking_the_user_and_is_not_read() {
    let h = H::new(&["window_writer"]);
    h.platform.set_terminate_stays(true);
    let e = engine_with(&h, writer_refused());
    let r = call(&e, &ctx("s1"), "mac_quit", json!({"app": "Writer"}));
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(
        t.contains("Unverifiable: Writer is still running after 5 s. Writer is on the always-refused list, so Familiar for Mac does not read its windows, so it cannot tell whether Writer is asking the user something (for example whether to save changes)."),
        "{t}"
    );
    assert!(
        t.contains("Note: if Writer is asking the user something, ask the user to answer it in Writer; Familiar for Mac never touches it."),
        "{t}"
    );
    assert!(h.ax.calls().is_empty(), "{:?}", h.ax.calls());
    assert_eq!(r.audit.verdict, Some(VerdictCode::Unverifiable));
}

#[test]
fn an_ordinary_app_that_asks_to_save_reports_the_sheet() {
    let h = H::new(&["window_writer"]);
    h.platform.set_terminate_stays(true);
    let w = Wrap::new(&h);
    // The save sheet shows a moment after the quit request.
    w.at(Duration::from_millis(100), |t| {
        t.add_child(
            REPORT_WIN,
            SnapNode::new(90050, "AXSheet").attr("AXDescription", json!("Save changes?")),
        )
        .unwrap();
    });
    let e = h.engine_over(w, H::config());
    let r = call(&e, &ctx("s1"), "mac_quit", json!({"app": "Writer"}));
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(
        t.contains("Changes: sheet \"Save changes?\" opened on window \"Report.txt\" (w9000)."),
        "{t}"
    );
    assert!(t.contains("Verified: a sheet opened."), "{t}");
    assert!(
        t.contains("Note: Writer is asking before it quits: answer the sheet (mac_read with window w9000 shows its buttons)."),
        "{t}"
    );
    assert!(h.ax.performs().is_empty());
}

#[test]
fn an_ordinary_app_that_stays_without_a_sheet_is_no_change() {
    let h = H::new(&["window_writer"]);
    h.platform.set_terminate_stays(true);
    let e = h.engine();
    let r = call(&e, &ctx("s1"), "mac_quit", json!({"app": "Writer"}));
    assert_eq!(r.audit.verdict, Some(VerdictCode::NoChange));
    assert!(
        r.output
            .text
            .contains("No change detected within 5 s. Writer is still running."),
        "{}",
        r.output.text
    );
}

#[test]
fn a_quit_macos_declines_is_not_settable() {
    let h = H::new(&["window_writer"]);
    h.platform
        .set_terminate_result(Err("macOS declined the request to quit the app".into()));
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_quit",
        json!({"app": "Writer"}),
        ErrorCode::NotSettable,
    );
    assert!(
        t.contains("the other way is mac_menu with path \"Writer > Quit Writer\""),
        "{t}"
    );
    // Writer is still running.
    assert!(h.platform.running_apps().iter().any(|a| a.pid == WRITER));
}

#[test]
fn quit_of_an_app_that_is_not_running_has_nothing_to_do() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let r = call(&e, &ctx("s1"), "mac_quit", json!({"app": "1Password"}));
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(
        t.starts_with("Nothing to quit: \"1Password\" is not running."),
        "{t}"
    );
    assert!(t.contains("do not open it to quit it"), "{t}");
    assert!(t.contains("Running apps: TextEdit"), "{t}");
    assert!(!t.contains("mac_open"), "{t}");
    assert!(h.platform.terminated().is_empty());
    assert_eq!(r.audit.route.as_deref(), Some("not-running"));
    assert_eq!(r.audit.verdict, Some(VerdictCode::Verified));
}
