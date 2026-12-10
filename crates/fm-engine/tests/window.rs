//! `mac_window` (DESIGN 6.2, 8.1, 8.2): each action makes the right AX call
//! and reads the window back; Verified, No change and Unverifiable; the save
//! sheet on close; take-over, refusal, stale window and argument errors.
//!
//! The snapshot `window_writer.json` is an app "Writer" (pid 900) with two
//! windows: "Report.txt" (w9000, node 90002) with title bar buttons as window
//! attributes, and "Notes" (w9001, node 90003) with its buttons only as children.

mod common;

use std::sync::Arc;

use common::*;
use fm_ax_api::fake::{FakeOp, FakePlatform, FakeTree};
use fm_ax_api::snapshot::SnapNode;
use fm_ax_api::{AxErr, AxValue, Platform, Rect};
use fm_proto::errors::ErrorCode;
use fm_proto::results::VerdictCode;
use serde_json::{Value, json};

const REPORT: &str = "w9000";
const NOTES: &str = "w9001";

fn writer() -> H {
    H::new(&["window_writer"])
}

/// Sets the window's AXFrame and its CGWindowList bounds together, the way
/// the system reports a moved or resized window.
fn set_frame(t: &mut FakeTree, p: &FakePlatform, node: u64, id: u32, r: Rect) {
    t.set(node, "AXFrame", json!([r.x, r.y, r.w, r.h]));
    let mut ws = p.windows();
    for w in ws.iter_mut().filter(|w| w.id == id) {
        w.bounds = r;
    }
    p.set_windows(ws);
}

fn frame(t: &FakeTree, node: u64) -> Rect {
    let v: Vec<f64> = serde_json::from_value(t.get(node, "AXFrame").unwrap().clone()).unwrap();
    Rect::new(v[0], v[1], v[2], v[3])
}

/// The ref right after `prefix` on `line`.
fn ref_after(line: &str, prefix: &str) -> String {
    let i = line
        .find(prefix)
        .unwrap_or_else(|| panic!("no {prefix:?} in {line:?}"));
    let rest = &line[i + prefix.len()..];
    rest[..rest.find(']').unwrap()].to_string()
}

fn lines(t: &str) -> Vec<&str> {
    t.lines().collect()
}

#[test]
fn resize_sets_ax_size_and_reports_the_new_frame_verified() {
    let h = writer();
    let p: Arc<FakePlatform> = h.platform.clone();
    h.ax.on_set(90002, "AXSize", move |t, v| {
        let AxValue::Size(w, hh) = v else {
            panic!("{v:?}")
        };
        let f = frame(t, 90002);
        set_frame(t, &p, 90002, 9000, Rect::new(f.x, f.y, *w, *hh));
    });
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "resize", "width": 900, "height": 700}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    let l = lines(t);
    assert_eq!(
        l[0],
        "Resized window \"Report.txt\" (w9000) of Writer to 900x700 by AX size."
    );
    assert_eq!(l[1], "Changes: frame now (100, 100) 900x700.");
    assert_eq!(l[2], "Verified: the window frame reads (100, 100) 900x700.");
    assert_eq!(
        l[3],
        "Window now: frame (100, 100) 900x700 points, not minimized, not full screen, front window of Writer; CGWindowList: on screen, bounds (100, 100) 900x700."
    );
    assert_eq!(
        h.ax.sets(),
        vec![(90002, "AXSize".to_string(), AxValue::Size(900.0, 700.0))]
    );
    assert!(h.ax.performs().is_empty());
    assert_eq!(r.audit.route.as_deref(), Some("ax-size"));
    assert_eq!(r.audit.verdict, Some(VerdictCode::Verified));
    assert_eq!(
        r.audit.target.as_ref().unwrap().window.as_deref(),
        Some(REPORT)
    );
}

#[test]
fn move_sets_ax_position_and_reports_the_new_frame_verified() {
    let h = writer();
    let p: Arc<FakePlatform> = h.platform.clone();
    h.ax.on_set(90002, "AXPosition", move |t, v| {
        let AxValue::Point(x, y) = v else {
            panic!("{v:?}")
        };
        let f = frame(t, 90002);
        set_frame(t, &p, 90002, 9000, Rect::new(*x, *y, f.w, f.h));
    });
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "move", "x": -1200, "y": 40.5}),
    );
    let l = lines(&t);
    assert_eq!(
        l[0],
        "Moved window \"Report.txt\" (w9000) of Writer to (-1200, 40.5) by AX position."
    );
    assert_eq!(l[1], "Changes: frame now (-1200, 41) 800x600.");
    assert!(
        l[2].starts_with("Verified: the window frame reads (-1200, 41)"),
        "{t}"
    );
    assert!(
        t.contains("CGWindowList: on screen, bounds (-1200, 41) 800x600."),
        "{t}"
    );
    assert_eq!(
        h.ax.sets(),
        vec![(
            90002,
            "AXPosition".to_string(),
            AxValue::Point(-1200.0, 40.5)
        )]
    );
}

#[test]
fn a_position_the_window_ignores_is_unverifiable() {
    let h = writer();
    // The write "succeeds" and nothing changes.
    h.ax.on_set(90002, "AXPosition", |_, _| {});
    let e = h.engine();
    let before = h.clock.elapsed();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "move", "x": 10, "y": 20}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(t.contains("\nChanges: none detected.\n"), "{t}");
    assert!(
        t.contains("Unverifiable: the window still reads (100, 100) 800x600, so it may ignore accessibility writes"),
        "{t}"
    );
    assert_eq!(r.audit.verdict, Some(VerdictCode::Unverifiable));
    // The read-back was polled for the verify window, on the FakeClock.
    assert!(h.clock.elapsed() - before >= std::time::Duration::from_millis(1500));
}

#[test]
fn a_size_the_app_limits_is_unverifiable_and_says_what_it_reads() {
    let h = writer();
    let p: Arc<FakePlatform> = h.platform.clone();
    h.ax.on_set(90002, "AXSize", move |t, _| {
        let f = frame(t, 90002);
        set_frame(t, &p, 90002, 9000, Rect::new(f.x, f.y, 1000.0, 650.0));
    });
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "resize", "width": 5000, "height": 650}),
    );
    assert!(t.contains("Changes: frame now (100, 100) 1000x650."), "{t}");
    assert!(
        t.contains("Unverifiable: the window now reads (100, 100) 1000x650, not what was asked"),
        "{t}"
    );
}

#[test]
fn minimize_then_restore() {
    let h = writer();
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(
        &e,
        &c,
        "mac_window",
        json!({"window": REPORT, "action": "minimize"}),
    );
    let l = lines(&t);
    assert_eq!(
        l[0],
        "Minimized window \"Report.txt\" (w9000) of Writer by AX minimized."
    );
    assert_eq!(l[1], "Changes: now minimized.");
    assert_eq!(l[2], "Verified: the window reads minimized.");
    assert!(l[3].contains(", minimized, not full screen"), "{t}");
    // Minimizing again changes nothing and says so.
    let again = ok(
        &e,
        &c,
        "mac_window",
        json!({"window": REPORT, "action": "minimize"}),
    );
    assert!(
        again.starts_with(
            "window \"Report.txt\" (w9000) of Writer was already minimized; nothing was changed."
        ),
        "{again}"
    );
    let t = ok(
        &e,
        &c,
        "mac_window",
        json!({"window": REPORT, "action": "restore"}),
    );
    let l = lines(&t);
    assert_eq!(
        l[0],
        "Restored window \"Report.txt\" (w9000) of Writer by AX minimized."
    );
    assert_eq!(l[1], "Changes: no longer minimized.");
    assert_eq!(
        l[2],
        "Verified: the window reads not minimized and not full screen."
    );
    assert_eq!(
        h.ax.sets(),
        vec![
            (90002, "AXMinimized".to_string(), AxValue::Bool(true)),
            (90002, "AXMinimized".to_string(), AxValue::Bool(false)),
        ]
    );
}

#[test]
fn a_minimize_the_window_ignores_is_unverifiable() {
    let h = writer();
    h.ax.on_set(90002, "AXMinimized", |_, _| {});
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "minimize"}),
    );
    assert_eq!(r.audit.verdict, Some(VerdictCode::Unverifiable));
    assert!(
        r.output.text.contains(
            "Unverifiable: the window still reads not minimized, not full screen, so it may ignore accessibility writes"
        ),
        "{}",
        r.output.text
    );
}

#[test]
fn restore_leaves_full_screen_first() {
    let h = writer();
    h.ax.with_tree(|t| t.set(90002, "AXFullScreen", json!(true)));
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "restore"}),
    );
    assert!(
        t.starts_with(
            "Took window \"Report.txt\" (w9000) of Writer out of full screen by AX full screen."
        ),
        "{t}"
    );
    assert!(t.contains("Changes: no longer full screen."), "{t}");
    assert_eq!(
        h.ax.sets(),
        vec![(90002, "AXFullScreen".to_string(), AxValue::Bool(false))]
    );
}

#[test]
fn fullscreen_through_the_attribute() {
    let h = writer();
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "fullscreen"}),
    );
    let t = &r.output.text;
    let l = lines(t);
    assert_eq!(
        l[0],
        "Set window \"Report.txt\" (w9000) of Writer to full screen by AX full screen."
    );
    assert_eq!(l[1], "Changes: now full screen.");
    assert_eq!(l[2], "Verified: the window reads full screen.");
    assert_eq!(
        h.ax.sets(),
        vec![(90002, "AXFullScreen".to_string(), AxValue::Bool(true))]
    );
    assert!(h.ax.performs().is_empty());
    assert_eq!(r.audit.route.as_deref(), Some("ax-full-screen"));
}

#[test]
fn fullscreen_falls_back_to_the_full_screen_button() {
    let h = writer();
    let p: Arc<FakePlatform> = h.platform.clone();
    // Notes has no AXFullScreen attribute and its button only as a child.
    h.ax.on_perform(90032, "AXPress", move |t| {
        t.set(90003, "AXFullScreen", json!(true));
        set_frame(t, &p, 90003, 9001, Rect::new(0.0, 0.0, 1512.0, 982.0));
    });
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": NOTES, "action": "fullscreen"}),
    );
    let t = &r.output.text;
    let l = lines(t);
    assert_eq!(
        l[0],
        "Pressed the full screen button of window \"Notes\" (w9001) in Writer by AX press."
    );
    assert_eq!(l[1], "Changes: frame now (0, 0) 1512x982; now full screen.");
    assert_eq!(l[2], "Verified: the window reads full screen.");
    assert_eq!(h.ax.performs(), vec![(90032, "AXPress".to_string())]);
    assert!(h.ax.sets().is_empty());
    assert_eq!(r.audit.route.as_deref(), Some("ax-press"));

    // The attribute refusing the write also falls back to the button.
    let h = writer();
    h.ax.fail(FakeOp::Set, 90002, AxErr::AttributeUnsupported);
    h.ax.on_perform(90013, "AXPress", |t| {
        t.set(90002, "AXFullScreen", json!(true))
    });
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "fullscreen"}),
    );
    assert!(
        t.starts_with("Pressed the full screen button of window \"Report.txt\""),
        "{t}"
    );
    assert!(t.contains("Verified: the window reads full screen."), "{t}");
    assert_eq!(h.ax.performs(), vec![(90013, "AXPress".to_string())]);
}

fn save_sheet() -> SnapNode {
    serde_json::from_value(json!({
        "id": 90050, "role": "AXSheet",
        "attrs": {"AXDescription": "Save changes?", "AXFrame": [200, 122, 500, 180],
                  "AXDefaultButton": {"el": 90053}, "AXCancelButton": {"el": 90052}},
        "children": [
            {"id": 90051, "role": "AXButton", "attrs": {"AXTitle": "Don't Save", "AXFrame": [220, 260, 100, 24]}, "actions": ["AXPress"]},
            {"id": 90052, "role": "AXButton", "attrs": {"AXTitle": "Cancel", "AXFrame": [480, 260, 80, 24]}, "actions": ["AXPress"]},
            {"id": 90053, "role": "AXButton", "attrs": {"AXTitle": "Save", "AXFrame": [580, 260, 80, 24]}, "actions": ["AXPress"]}
        ]
    }))
    .unwrap()
}

#[test]
fn close_reports_the_save_sheet_with_its_button_refs() {
    let h = writer();
    h.ax.on_perform(90010, "AXPress", |t| {
        t.add_child(90002, save_sheet()).unwrap();
    });
    let e = h.engine();
    let c = ctx("s1");
    let r = call(
        &e,
        &c,
        "mac_window",
        json!({"window": REPORT, "action": "close", "action_summary": "Closes the report"}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    let l = lines(t);
    assert_eq!(
        l[0],
        "Pressed the close button of window \"Report.txt\" (w9000) in Writer by AX press."
    );
    assert!(
        l[1].starts_with("Changes: sheet \"Save changes?\" [m"),
        "{t}"
    );
    assert!(l[1].contains("] opened"), "{t}");
    assert_eq!(l[2], "Verified: a sheet opened.");
    let sheet = ref_of(l[1], "sheet");
    assert!(
        l[3].starts_with(&format!("Sheet \"Save changes?\" [{sheet}] buttons: ")),
        "{t}"
    );
    let dont = ref_after(l[3], "\"Don't Save\" [");
    let cancel = ref_after(l[3], "\"Cancel\" [");
    let save = ref_after(l[3], "\"Save\" [");
    assert!(
        l[3].contains(&format!("\"Cancel\" [{cancel}] (cancel)")),
        "{t}"
    );
    assert!(
        l[3].contains(&format!("\"Save\" [{save}] (default)")),
        "{t}"
    );
    assert!(l[3].ends_with(". Answer it with mac_press."), "{t}");
    assert!(
        t.contains("Window now: frame (100, 100) 800x600 points"),
        "{t}"
    );
    assert_eq!(h.ax.performs(), vec![(90010, "AXPress".to_string())]);
    assert_eq!(r.audit.verdict, Some(VerdictCode::Verified));
    assert!(r.audit.changes.iter().any(|c| c.contains("opened")));

    // The refs work: answering the sheet with mac_press.
    h.ax.on_perform(90051, "AXPress", |t| t.remove(90002));
    let t = ok(&e, &c, "mac_press", json!({"ref": dont}));
    assert!(t.contains("Verified: the window closed."), "{t}");
}

#[test]
fn close_of_a_window_that_goes_away_reports_it_closed() {
    let h = writer();
    h.ax.on_perform(90030, "AXPress", |t| t.remove(90003));
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": NOTES, "action": "close"}),
    );
    let t = &r.output.text;
    let l = lines(t);
    assert_eq!(
        l[0],
        "Pressed the close button of window \"Notes\" (w9001) in Writer by AX press."
    );
    assert_eq!(l[1], "Changes: window \"Notes\" closed.");
    assert_eq!(l[2], "Verified: the window closed.");
    assert_eq!(l[3], "Window now: closed.");
    assert_eq!(h.ax.performs(), vec![(90030, "AXPress".to_string())]);
}

#[test]
fn close_while_a_sheet_is_open_is_blocked() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": "w4821", "action": "close"}),
        ErrorCode::BlockedByDialog,
    );
    assert!(t.contains("sheet \"Save As\""), "{t}");
    assert!(t.contains("\"Save\" [m"), "{t}");
    assert!(t.contains("(default)"), "{t}");
    assert!(h.ax.performs().is_empty());
}

#[test]
fn close_that_changes_nothing_is_no_change() {
    let h = writer();
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": NOTES, "action": "close"}),
    );
    assert_eq!(r.audit.verdict, Some(VerdictCode::NoChange));
    assert!(
        r.output.text.contains("No change detected within 1.5 s."),
        "{}",
        r.output.text
    );
}

#[test]
fn zoom_presses_the_zoom_button() {
    let h = writer();
    let p: Arc<FakePlatform> = h.platform.clone();
    h.ax.on_perform(90011, "AXPress", move |t| {
        set_frame(t, &p, 90002, 9000, Rect::new(0.0, 25.0, 1512.0, 957.0));
    });
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "zoom"}),
    );
    let l = lines(&t);
    assert_eq!(
        l[0],
        "Pressed the zoom button of window \"Report.txt\" (w9000) in Writer by AX press."
    );
    assert_eq!(l[1], "Changes: frame now (0, 25) 1512x957.");
    assert_eq!(l[2], "Verified: the window frame reads (0, 25) 1512x957.");
    assert_eq!(h.ax.performs(), vec![(90011, "AXPress".to_string())]);

    // Nothing happens: No change, with a next step.
    let h = writer();
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "zoom"}),
    );
    assert_eq!(r.audit.verdict, Some(VerdictCode::NoChange));
    assert!(
        r.output
            .text
            .contains("No change detected within 1.5 s. Call mac_context"),
        "{}",
        r.output.text
    );
}

#[test]
fn raise_orders_within_the_app_and_leaves_the_frontmost_app() {
    // TextEdit is frontmost; Writer is in the background.
    let h = H::new(&["textedit", "window_writer"]);
    h.ax.on_perform(90003, "AXRaise", |t| {
        let app = t.root(900).unwrap();
        t.set(app, "AXWindows", json!([{"el": 90003}, {"el": 90002}]));
        t.set(90003, "AXMain", json!(true));
        t.set(90002, "AXMain", json!(false));
    });
    let e = h.engine();
    let front = frontmost(&h.platform);
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": NOTES, "action": "raise"}),
    );
    let t = &r.output.text;
    let l = lines(t);
    assert_eq!(
        l[0],
        "Raised window \"Notes\" (w9001) within Writer by AX raise, without activating Writer."
    );
    assert_eq!(l[1], "Changes: now the front window of Writer.");
    assert_eq!(
        l[2],
        "Verified: the window is now the front window of its app."
    );
    assert!(
        t.contains("Note: the frontmost app is unchanged (TextEdit); the window was raised only within Writer."),
        "{t}"
    );
    assert_eq!(frontmost(&h.platform), front);
    assert_eq!(h.ax.performs(), vec![(90003, "AXRaise".to_string())]);
    assert_eq!(r.audit.route.as_deref(), Some("ax-raise"));
}

#[test]
fn raise_that_changes_nothing_is_no_change() {
    let h = writer();
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": NOTES, "action": "raise"}),
    );
    assert_eq!(r.audit.verdict, Some(VerdictCode::NoChange));
    let t = &r.output.text;
    assert!(t.contains("No change detected within 1.5 s."), "{t}");
    // No claim that it was raised next to a No change verdict.
    assert!(!t.contains("was raised only within"), "{t}");
}

#[test]
fn raise_move_or_zoom_on_a_minimized_window_says_restore_first() {
    let h = writer();
    h.ax.with_tree(|t| t.set(90003, "AXMinimized", json!(true)));
    // A minimized window ignores the position write.
    h.ax.on_set(90003, "AXPosition", |_, _| {});
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": NOTES, "action": "raise"}),
    );
    assert_eq!(r.audit.verdict, Some(VerdictCode::NoChange));
    assert!(
        r.output.text.contains(
            "The window is minimized: call mac_window with action restore first, then raise again"
        ),
        "{}",
        r.output.text
    );
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": NOTES, "action": "move", "x": 10, "y": 20}),
    );
    assert_eq!(r.audit.verdict, Some(VerdictCode::Unverifiable));
    assert!(
        r.output.text.contains(
            "Unverifiable: the window is minimized, so the change does not show; call mac_window with action restore first, then move again"
        ),
        "{}",
        r.output.text
    );

    // Full screen: zoom is told the same.
    let h = writer();
    h.ax.with_tree(|t| t.set(90002, "AXFullScreen", json!(true)));
    h.ax.on_perform(90011, "AXPress", |_| {});
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "zoom"}),
    );
    assert_eq!(r.audit.verdict, Some(VerdictCode::NoChange));
    assert!(
        r.output.text.contains(
            "The window is full screen: call mac_window with action restore first, then zoom again"
        ),
        "{}",
        r.output.text
    );
}

#[test]
fn focus_needs_takeover_without_a_retry_line_and_writes_nothing() {
    let h = writer();
    let e = h.engine();
    h.ax.clear_calls();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "focus"}),
    );
    let t = &r.output.text;
    assert!(t.starts_with("Error [needs_takeover]"), "{t}");
    // With takeover: true the gate answers (take-over is off here).
    let t2 = fails(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "focus", "takeover": true}),
        ErrorCode::NeedsTakeover,
    );
    assert!(t2.contains("take-over is off"), "{t2}");
    assert!(t.contains("action raise"), "{t}");
    assert!(!t.contains("\"takeover\":true"), "{t}");
    assert!(!t.contains("Retry with take-over:"), "{t}");
    assert!(t.contains("off in Familiar for Mac's settings"), "{t}");
    assert!(t.contains("window \"Report.txt\" (w9000)"), "{t}");
    // The window is resolved (AX reads), but nothing is written.
    assert!(h.ax.sets().is_empty(), "{:?}", h.ax.sets());
    assert!(h.ax.performs().is_empty(), "{:?}", h.ax.performs());
    assert_eq!(
        r.audit.target.as_ref().unwrap().window.as_deref(),
        Some(REPORT)
    );
}

#[test]
fn focus_resolves_the_window_first_refused_stale_and_browser_refs() {
    let mut h = writer();
    h.add_plain_app(
        950,
        "com.apple.keychainaccess",
        "Keychain Access",
        Some(Rect::new(50.0, 50.0, 600.0, 400.0)),
    );
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": "w9500", "action": "focus"}),
    );
    assert!(
        r.output.text.starts_with("Error [refused_app]"),
        "{}",
        r.output.text
    );
    assert!(r.audit.refused.is_some());
    fails(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": "w999999", "action": "focus"}),
        ErrorCode::WindowNotFound,
    );
    fails(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": "ref_7", "action": "focus"}),
        ErrorCode::BrowserRef,
    );
    assert!(h.ax.sets().is_empty() && h.ax.performs().is_empty());
}

#[test]
fn a_window_of_a_refused_app_is_refused() {
    let mut h = writer();
    h.add_plain_app(
        950,
        "com.apple.keychainaccess",
        "Keychain Access",
        Some(Rect::new(50.0, 50.0, 600.0, 400.0)),
    );
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": "w9500", "action": "minimize"}),
    );
    assert!(
        r.output.text.starts_with("Error [refused_app]"),
        "{}",
        r.output.text
    );
    assert!(r.audit.refused.is_some());
    assert!(h.ax.sets().is_empty() && h.ax.performs().is_empty());
}

#[test]
fn a_stale_window_is_window_not_found() {
    let h = writer();
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": "w424242", "action": "raise"}),
        ErrorCode::WindowNotFound,
    );
    assert!(t.contains("w424242 is not an open window"), "{t}");
    // A browser ref is named as such.
    fails(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": "ref_12", "action": "raise"}),
        ErrorCode::BrowserRef,
    );
}

#[test]
fn missing_or_bad_numbers_are_invalid_args_with_an_example() {
    let h = writer();
    let e = h.engine();
    h.ax.clear_calls();
    let c = ctx("s1");
    let t = fails(
        &e,
        &c,
        "mac_window",
        json!({"window": REPORT, "action": "resize", "width": 900}),
        ErrorCode::InvalidArgs,
    );
    assert!(
        t.contains("resize needs width and height in points."),
        "{t}"
    );
    assert!(
        t.contains("Expected: {window: string, action: raise|minimize|"),
        "{t}"
    );
    assert!(
        t.contains(r#"Example: {"window":"w4821","action":"resize","width":900,"height":700}"#),
        "{t}"
    );
    let t = fails(
        &e,
        &c,
        "mac_window",
        json!({"window": REPORT, "action": "move", "x": 10}),
        ErrorCode::InvalidArgs,
    );
    assert!(
        t.contains(r#"Example: {"window":"w4821","action":"move","x":100,"y":80}"#),
        "{t}"
    );
    for bad in [
        json!({"window": REPORT, "action": "resize", "width": 0, "height": 700}),
        json!({"window": REPORT, "action": "resize", "width": 900, "height": -5}),
        json!({"window": REPORT, "action": "resize", "width": 900, "height": 700, "x": 1}),
        json!({"window": REPORT, "action": "move", "x": 1, "y": 2, "width": 3}),
        json!({"window": REPORT, "action": "zoom", "x": 1}),
    ] {
        fails(&e, &c, "mac_window", bad, ErrorCode::InvalidArgs);
    }
    assert!(h.ax.calls().is_empty());
}

#[test]
fn a_window_without_a_close_button_is_not_settable() {
    let h = writer();
    h.ax.with_tree(|t| {
        t.set(90002, "AXCloseButton", Value::Null);
        t.remove(90010);
    });
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "close"}),
        ErrorCode::NotSettable,
    );
    assert!(
        t.contains("it has no close button; try mac_menu with File > Close"),
        "{t}"
    );
}

#[test]
fn return_none_drops_changes_and_return_tree_adds_the_tree() {
    let h = writer();
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(
        &e,
        &c,
        "mac_window",
        json!({"window": REPORT, "action": "minimize", "return": "none"}),
    );
    assert!(!t.contains("Changes:"), "{t}");
    assert!(t.contains("Verified: the window reads minimized."), "{t}");
    let t = ok(
        &e,
        &c,
        "mac_window",
        json!({"window": REPORT, "action": "restore", "return": "tree"}),
    );
    assert!(
        t.contains("window \"Report.txt\" [w9000] app=Writer"),
        "{t}"
    );
    assert!(t.contains("text area [m"), "{t}");
}

#[test]
fn every_result_stays_under_the_byte_cap_with_a_long_title() {
    let h = writer();
    h.ax.with_tree(|t| t.set(90002, "AXTitle", json!("x".repeat(40_000))));
    let e = h.engine();
    // `call` checks the byte cap and the error format on every result.
    for action in ["raise", "minimize", "restore", "zoom", "fullscreen"] {
        call(
            &e,
            &ctx("s1"),
            "mac_window",
            json!({"window": REPORT, "action": action, "return": "tree"}),
        );
    }
}

#[test]
fn a_busy_app_while_checking_settable_is_not_not_settable() {
    let h = writer();
    h.ax.fail(FakeOp::Settable, 90002, AxErr::CannotComplete);
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "move", "x": 10, "y": 20}),
    );
    let t = &r.output.text;
    assert!(t.starts_with("Error [ax_timeout]"), "{t}");
    assert!(t.contains("Writer did not answer in time."), "{t}");
    // Fullscreen does not fall back to the button on a busy app.
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "fullscreen"}),
    );
    assert!(
        r.output.text.starts_with("Error [ax_timeout]"),
        "{}",
        r.output.text
    );
    assert!(h.ax.sets().is_empty() && h.ax.performs().is_empty());
}

#[test]
fn restore_claims_only_what_the_window_reads() {
    // Notes does not report full screen: already restored, said honestly.
    let h = writer();
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": NOTES, "action": "restore"}),
    );
    let t = &r.output.text;
    assert!(
        t.starts_with("window \"Notes\" (w9001) of Writer was already restored (not minimized; it does not report full screen); nothing was changed."),
        "{t}"
    );
    assert!(h.ax.sets().is_empty());

    // A window that does not report minimized is written, and an
    // unreadable result is Unverifiable, never Verified.
    let h = writer();
    h.ax.with_tree(|t| t.set(90002, "AXMinimized", Value::Null));
    h.ax.on_set(90002, "AXMinimized", |_, _| {});
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": REPORT, "action": "restore"}),
    );
    assert_eq!(
        r.audit.verdict,
        Some(VerdictCode::Unverifiable),
        "{}",
        r.output.text
    );
    assert!(
        r.output
            .text
            .contains("Unverifiable: the window does not report whether it is minimized."),
        "{}",
        r.output.text
    );
    assert_eq!(
        h.ax.sets(),
        vec![(90002, "AXMinimized".to_string(), AxValue::Bool(false))]
    );
}

#[test]
fn fullscreen_and_leaving_it_note_the_space_change() {
    let h = writer();
    let e = h.engine();
    let c = ctx("s1");
    let note = "Note: full screen gives the window its own Space; macOS may switch the user's display to or from that Space and bring Writer forward, so the user's view can change.";
    let t = ok(
        &e,
        &c,
        "mac_window",
        json!({"window": REPORT, "action": "fullscreen"}),
    );
    assert!(t.contains(note), "{t}");
    let t = ok(
        &e,
        &c,
        "mac_window",
        json!({"window": REPORT, "action": "restore"}),
    );
    assert!(t.contains(note), "{t}");
    let t = ok(
        &e,
        &c,
        "mac_window",
        json!({"window": REPORT, "action": "minimize"}),
    );
    assert!(!t.contains("its own Space"), "{t}");
}

#[test]
fn a_window_on_another_space_says_so() {
    let h = writer();
    // Listed by CGWindowList off screen, missing from AXWindows: a
    // full-screen window on another Space.
    let mut ws = h.platform.windows();
    ws.push(fm_ax_api::CgWindow {
        id: 9002,
        pid: 900,
        bounds: Rect::new(0.0, 0.0, 1512.0, 982.0),
        layer: 0,
        on_screen: false,
        order: 5,
    });
    h.platform.set_windows(ws);
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": "w9002", "action": "restore"}),
        ErrorCode::WindowNotFound,
    );
    assert!(
        t.contains("w9002 of Writer is listed off screen and Writer does not list it through accessibility: it is probably on another Space, for example full screen in its own Space."),
        "{t}"
    );
    assert!(t.contains("Ask the user to switch to that Space"), "{t}");
    // A window that is not listed at all keeps the plain message.
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": "w424242", "action": "restore"}),
        ErrorCode::WindowNotFound,
    );
    assert!(t.contains("w424242 is not an open window"), "{t}");
}
