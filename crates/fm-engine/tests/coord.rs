//! Coordinate actions through the delivery ladder (DESIGN 8.1, 9.2) on
//! FakeAx and FakePlatform: AX first, pid-posted mouse events next,
//! `needs_takeover` last (no retry line while take-over cannot work); refusals, moved and
//! resized windows, and the event sequences of each pointer action.

mod common;

use common::*;
use fm_ax_api::capture::Display;
use fm_ax_api::mouse::{MouseButton, MouseEvent, MouseKind};
use fm_ax_api::{Platform, Rect};
use fm_proto::errors::ErrorCode;
use serde_json::{Value, json};

fn pixels() -> H {
    let h = H::new(&["pixels_canvas"]);
    h.platform.set_displays(vec![Display {
        id: 1,
        frame: Rect::new(0.0, 0.0, 1512.0, 982.0),
        scale: 2.0,
        main: true,
    }]);
    h.platform.set_screen_capture_allowed(true);
    h
}

fn shot(e: &impl fm_proto::handler::EngineApi, c: &fm_proto::handler::CallContext, w: &str) {
    ok(
        e,
        c,
        "mac_computer",
        json!({"action": "screenshot", "window": w}),
    );
}

/// The canvas reacts to clicks: its label counts them.
fn canvas_reacts(h: &H) {
    let ax = h.ax.clone();
    h.platform.on_mouse(move |_, evs| {
        if evs.iter().any(|e| e.kind == MouseKind::Up) {
            ax.with_tree(|t| t.set(9005, "AXValue", json!("Clicks: 1")));
        }
    });
}

fn last_post(h: &H) -> (i32, Vec<MouseEvent>) {
    h.platform.mouse_posted().last().cloned().expect("a post")
}

#[test]
fn a_coordinate_on_a_button_presses_it_through_accessibility() {
    let h = pixels();
    canvas_reacts(&h);
    let e = h.engine();
    let c = ctx("s1");
    shot(&e, &c, "w9000");
    // Save is at (120, 60) global, (20, 10) in window points.
    let t = ok(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "coordinate": [40, 20]}),
    );
    assert!(t.starts_with("Pressed button \"Save\" [m"), "{t}");
    assert!(
        t.contains("Note: (40, 20) in s1 is button \"Save\" [m"),
        "{t}"
    );
    assert!(h.ax.performs().contains(&(9003, "AXPress".to_string())));
    assert!(h.platform.mouse_posted().is_empty());
    // A right click there opens its context menu through AX.
    ok(
        &e,
        &c,
        "mac_computer",
        json!({"action": "right_click", "coordinate": [40, 20]}),
    );
    assert!(h.ax.performs().contains(&(9003, "AXShowMenu".to_string())));
    assert!(h.platform.mouse_posted().is_empty());
}

#[test]
fn a_click_with_a_ref_is_mac_press() {
    let h = pixels();
    let e = h.engine();
    let c = ctx("s1");
    let tree = ok(&e, &c, "mac_read", json!({"window": "w9000"}));
    let m = ref_of(&tree, "button \"Clear\"");
    let t = ok(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "ref": m}),
    );
    assert!(t.starts_with("Pressed button \"Clear\""), "{t}");
    assert!(h.ax.performs().contains(&(9004, "AXPress".to_string())));
}

#[test]
fn a_hit_on_a_refused_window_is_refused_with_nothing_posted() {
    let mut h = pixels();
    canvas_reacts(&h);
    h.add_plain_app(
        77,
        "com.1password.1password",
        "1Password",
        Some(Rect::new(300.0, 300.0, 400.0, 300.0)),
    );
    let e = h.engine();
    let c = ctx("s1");
    ok(
        &e,
        &c,
        "mac_computer",
        json!({"action": "screenshot", "display": "main"}),
    );
    fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "coordinate": [350, 350]}),
        ErrorCode::RefusedApp,
    );
    assert!(h.platform.mouse_posted().is_empty());
    assert!(h.ax.performs().is_empty());
}

#[test]
fn a_canvas_gets_pid_posted_events_and_is_verified_by_the_tree() {
    let h = pixels();
    canvas_reacts(&h);
    let e = h.engine();
    let c = ctx("s1");
    shot(&e, &c, "w9000");
    let r = call(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "coordinate": [450, 400]}),
    );
    assert!(!r.output.is_error, "{}", r.output.text);
    let t = &r.output.text;
    assert!(
        t.starts_with("Clicked (450, 400) in s1 in Sketch Pad (w9000) by mouse events posted to the app (the real cursor did not move)."),
        "{t}"
    );
    assert!(t.contains("Verified:"), "{t}");
    let (pid, evs) = last_post(&h);
    assert_eq!(pid, 900);
    assert_eq!(evs.len(), 2);
    for (ev, kind) in evs.iter().zip([MouseKind::Down, MouseKind::Up]) {
        assert_eq!(ev.kind, kind);
        assert_eq!((ev.x, ev.y), (550.0, 450.0));
        assert_eq!(ev.window, Some(9000));
        assert_eq!(ev.clicks, 1);
        assert_eq!(ev.button, MouseButton::Left);
    }
    assert_eq!(r.audit.route.as_deref(), Some("pid-mouse"));
    assert!(h.ax.performs().is_empty());
}

#[test]
fn no_change_needs_takeover_with_the_exact_retry_and_marks_the_app() {
    let h = pixels();
    h.platform.on_mouse(|_, _| {});
    // The retry line is given while take-over is on and can work.
    h.platform.set_can_post_global(true);
    let e = h.engine_gate(fm_proto::approval::TakeoverGate::Allowed);
    let c = ctx("s1");
    shot(&e, &c, "w9000");
    let t = fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "double_click", "coordinate": [450, 400], "modifiers": "shift"}),
        ErrorCode::NeedsTakeover,
    );
    assert!(
        t.ends_with(
            r#"Retry with take-over: mac_computer {"action":"double_click","coordinate":[450.0,400.0],"screenshot_id":"s1","modifiers":"shift","takeover":true}"#
        ),
        "{t}"
    );
    // mac_context marks the app for this session only.
    let line = |c| {
        ok(&e, c, "mac_context", json!({}))
            .lines()
            .find(|l| l.starts_with("Sketch Pad"))
            .unwrap()
            .to_string()
    };
    assert!(line(&c).contains("background=unreliable"), "{}", line(&c));
    assert!(!line(&ctx("s2")).contains("background=unreliable"));
    // With take-over off in settings: no retry line, the message says so,
    // and takeover: true is refused by the gate (tests/takeover.rs has the
    // route itself).
    let off = h.engine();
    shot(&off, &c, "w9000");
    let t = fails(
        &off,
        &c,
        "mac_computer",
        json!({"action": "left_click", "coordinate": [450, 400]}),
        ErrorCode::NeedsTakeover,
    );
    assert!(!t.contains("Retry with take-over:"), "{t}");
    assert!(t.contains("off in Familiar for Mac's settings"), "{t}");
    let t = fails(
        &off,
        &c,
        "mac_computer",
        json!({"action": "left_click", "coordinate": [450, 400], "takeover": true}),
        ErrorCode::NeedsTakeover,
    );
    assert!(t.contains("needs the real mouse and keyboard"), "{t}");
    assert!(h.platform.global_posted().is_empty());
}

#[test]
fn a_platform_without_mouse_posting_needs_takeover_and_posts_nothing() {
    let h = pixels();
    h.platform.set_can_post_mouse(false);
    let e = h.engine();
    let c = ctx("s1");
    shot(&e, &c, "w9000");
    fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "coordinate": [450, 400]}),
        ErrorCode::NeedsTakeover,
    );
    assert!(h.platform.mouse_posted().is_empty());
}

#[test]
fn a_moved_window_is_still_hit_at_the_right_spot() {
    let h = pixels();
    canvas_reacts(&h);
    let e = h.engine();
    let c = ctx("s1");
    shot(&e, &c, "w9000");
    // The window moves by (+200, +100), its content with it: AX and the
    // window list agree.
    h.ax.with_tree(|t| {
        for (id, f) in [
            (9002, [300, 150, 900, 700]),
            (9003, [320, 160, 80, 24]),
            (9004, [410, 160, 80, 24]),
            (9005, [900, 160, 120, 20]),
            (9006, [300, 200, 900, 650]),
        ] {
            t.set(id, "AXFrame", json!(f));
        }
    });
    let mut cg = h.platform.windows();
    cg.iter_mut()
        .filter(|w| w.id == 9000)
        .for_each(|w| w.bounds = Rect::new(300.0, 150.0, 900.0, 700.0));
    h.platform.set_windows(cg);
    ok(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "coordinate": [450, 400]}),
    );
    let (_, evs) = last_post(&h);
    assert_eq!((evs[0].x, evs[0].y), (750.0, 550.0));
}

#[test]
fn a_resized_window_is_a_stale_frame() {
    let h = pixels();
    canvas_reacts(&h);
    let e = h.engine();
    let c = ctx("s1");
    shot(&e, &c, "w9000");
    h.ax.with_tree(|t| t.set(9002, "AXFrame", json!([100, 50, 1000, 700])));
    let mut cg = h.platform.windows();
    cg.iter_mut()
        .filter(|w| w.id == 9000)
        .for_each(|w| w.bounds = Rect::new(100.0, 50.0, 1000.0, 700.0));
    h.platform.set_windows(cg);
    let t = fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "coordinate": [450, 400]}),
        ErrorCode::StaleFrame,
    );
    assert!(t.contains("900x700 then, 1000x700 now"), "{t}");
    assert!(h.platform.mouse_posted().is_empty());
}

#[test]
fn coordinates_outside_the_frame_are_invalid() {
    let h = pixels();
    let e = h.engine();
    let c = ctx("s1");
    shot(&e, &c, "w9001");
    let t = fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "coordinate": [1900, 10]}),
        ErrorCode::InvalidArgs,
    );
    assert!(t.contains("not image pixels"), "{t}");
}

fn kinds(evs: &[MouseEvent]) -> Vec<(MouseKind, f64, f64, u32)> {
    evs.iter().map(|e| (e.kind, e.x, e.y, e.clicks)).collect()
}

#[test]
fn drag_scroll_hover_and_multi_clicks_post_their_sequences() {
    let h = pixels();
    canvas_reacts(&h);
    let e = h.engine();
    let c = ctx("s1");
    shot(&e, &c, "w9000");
    let run = |args: Value| {
        let r = call(&e, &c, "mac_computer", args);
        assert!(!r.output.is_error, "{}", r.output.text);
        last_post(&h).1
    };
    let drag = run(
        json!({"action": "left_click_drag", "start_coordinate": [100, 100], "coordinate": [300, 200]}),
    );
    assert_eq!(
        kinds(&drag),
        vec![
            (MouseKind::Down, 200.0, 150.0, 1),
            (MouseKind::Dragged, 300.0, 200.0, 0),
            (MouseKind::Dragged, 400.0, 250.0, 0),
            (MouseKind::Up, 400.0, 250.0, 1),
        ]
    );
    // The label counts again: reset it so every action changes it.
    let reset = |h: &H| {
        h.ax.with_tree(|t| t.set(9005, "AXValue", json!("Clicks: 0")))
    };
    reset(&h);
    let triple =
        run(json!({"action": "triple_click", "coordinate": [450, 400], "modifiers": "cmd"}));
    assert_eq!(
        kinds(&triple),
        vec![
            (MouseKind::Down, 550.0, 450.0, 1),
            (MouseKind::Up, 550.0, 450.0, 1),
            (MouseKind::Down, 550.0, 450.0, 2),
            (MouseKind::Up, 550.0, 450.0, 2),
            (MouseKind::Down, 550.0, 450.0, 3),
            (MouseKind::Up, 550.0, 450.0, 3),
        ]
    );
    assert!(triple.iter().all(|e| e.mods.cmd && e.window == Some(9000)));
    reset(&h);
    let right = run(json!({"action": "right_click", "coordinate": [450, 400]}));
    assert!(right.iter().all(|e| e.button == MouseButton::Right));
    // Hover changes nothing here and is still not an error.
    let hover = run(json!({"action": "hover", "coordinate": [450, 400]}));
    assert_eq!(kinds(&hover), vec![(MouseKind::Moved, 550.0, 450.0, 0)]);
    // Scroll: the pointer moves there, then one wheel event per notch.
    let ax = h.ax.clone();
    h.platform.on_mouse(move |_, evs| {
        if evs.iter().any(|e| e.kind == MouseKind::Scroll) {
            ax.with_tree(|t| t.set(9005, "AXValue", json!("Scrolled")));
        }
    });
    let scroll = run(
        json!({"action": "scroll", "coordinate": [450, 400], "scroll_direction": "down", "scroll_amount": 2}),
    );
    assert_eq!(scroll.len(), 3);
    assert_eq!(scroll[0].kind, MouseKind::Moved);
    assert!(
        scroll[1..]
            .iter()
            .all(|e| e.kind == MouseKind::Scroll && e.wheel == (-1, 0))
    );
    // Scroll needs a direction; a drag needs its start.
    fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "scroll", "coordinate": [450, 400]}),
        ErrorCode::InvalidArgs,
    );
    fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click_drag", "coordinate": [450, 400]}),
        ErrorCode::InvalidArgs,
    );
}

#[test]
fn without_a_screenshot_coordinates_are_window_points() {
    let h = pixels();
    canvas_reacts(&h);
    let e = h.engine();
    let c = ctx("s1");
    ok(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "window": "w9000", "coordinate": [450, 400]}),
    );
    let (_, evs) = last_post(&h);
    assert_eq!((evs[0].x, evs[0].y), (550.0, 450.0));
}

#[test]
fn type_key_and_wait_take_their_paths() {
    let h = pixels();
    let e = h.engine();
    let c = ctx("s1");
    let start = h.clock.elapsed();
    let t = ok(
        &e,
        &c,
        "mac_computer",
        json!({"action": "wait", "duration": 2.5}),
    );
    assert_eq!(t, "Waited 2.5 s.");
    assert_eq!(
        h.clock.elapsed() - start,
        std::time::Duration::from_millis(2500)
    );
    fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "wait"}),
        ErrorCode::InvalidArgs,
    );
    fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "type"}),
        ErrorCode::InvalidArgs,
    );
    // Key goes through mac_key: an unknown key name is its own error.
    let t = fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "key", "window": "w9000", "text": "cmd+nokey"}),
        ErrorCode::InvalidArgs,
    );
    assert!(t.contains("nokey"), "{t}");
}

#[test]
fn every_pointer_action_on_a_view_hosted_by_a_refused_process_is_refused() {
    let mut h = pixels();
    canvas_reacts(&h);
    h.add_plain_app(77, "com.1password.1password", "1Password", None);
    // The canvas is a view 1Password hosts inside Sketch Pad's window.
    h.ax.with_tree(|t| t.set_pid(9006, 77));
    let e = h.engine();
    let c = ctx("s1");
    shot(&e, &c, "w9000");
    for args in [
        json!({"action": "left_click", "coordinate": [450, 400]}),
        json!({"action": "double_click", "coordinate": [450, 400]}),
        json!({"action": "triple_click", "coordinate": [450, 400]}),
        json!({"action": "left_click", "coordinate": [450, 400], "modifiers": "cmd"}),
        json!({"action": "hover", "coordinate": [450, 400]}),
        json!({"action": "scroll", "coordinate": [450, 400], "scroll_direction": "down"}),
        json!({"action": "left_click_drag", "start_coordinate": [450, 400], "coordinate": [40, 20]}),
        json!({"action": "left_click_drag", "start_coordinate": [40, 20], "coordinate": [450, 400]}),
    ] {
        fails(&e, &c, "mac_computer", args, ErrorCode::RefusedApp);
    }
    assert!(h.platform.mouse_posted().is_empty());
    assert!(h.ax.performs().is_empty());
}

#[test]
fn a_refused_floating_panel_on_top_is_refused_not_clicked_through() {
    let mut h = pixels();
    canvas_reacts(&h);
    h.add_plain_app(
        77,
        "com.1password.1password",
        "1Password",
        Some(Rect::new(300.0, 300.0, 400.0, 300.0)),
    );
    // 1Password's window is a floating panel (level 3).
    let mut wins = h.platform.windows();
    for w in wins.iter_mut().filter(|w| w.pid == 77) {
        w.layer = 3;
    }
    h.platform.set_windows(wins);
    let e = h.engine();
    let c = ctx("s1");
    ok(
        &e,
        &c,
        "mac_computer",
        json!({"action": "screenshot", "display": "main"}),
    );
    fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "coordinate": [350, 350]}),
        ErrorCode::RefusedApp,
    );
    assert!(h.platform.mouse_posted().is_empty());
    // An allowed panel that accessibility does not list is a clear error,
    // never a click on the window beneath it.
    let _ = h;
    let mut h = pixels();
    canvas_reacts(&h);
    h.add_plain_app(
        78,
        "com.example.palette",
        "Palette",
        Some(Rect::new(300.0, 300.0, 400.0, 300.0)),
    );
    let mut wins = h.platform.windows();
    for w in wins.iter_mut().filter(|w| w.pid == 78) {
        w.layer = 3;
    }
    h.platform.set_windows(wins);
    let e = h.engine();
    ok(
        &e,
        &c,
        "mac_computer",
        json!({"action": "screenshot", "display": "main"}),
    );
    let t = fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "coordinate": [350, 350]}),
        ErrorCode::WindowNotFound,
    );
    assert!(t.contains("floating panel of Palette"), "{t}");
    assert!(h.platform.mouse_posted().is_empty());
}

#[test]
fn a_display_that_moved_since_the_screenshot_is_a_stale_frame() {
    let h = pixels();
    canvas_reacts(&h);
    let e = h.engine();
    let c = ctx("s1");
    ok(
        &e,
        &c,
        "mac_computer",
        json!({"action": "screenshot", "display": "main"}),
    );
    // A new resolution.
    h.platform.set_displays(vec![Display {
        id: 1,
        frame: Rect::new(0.0, 0.0, 1728.0, 1117.0),
        scale: 2.0,
        main: true,
    }]);
    let t = fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "coordinate": [550, 450]}),
        ErrorCode::StaleFrame,
    );
    assert!(
        t.contains("display:1 moved or changed size since s1"),
        "{t}"
    );
    // Unplugged.
    h.platform.set_displays(vec![]);
    let t = fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "coordinate": [550, 450]}),
        ErrorCode::StaleFrame,
    );
    assert!(t.contains("no longer connected"), "{t}");
    assert!(h.platform.mouse_posted().is_empty());
}

#[test]
fn a_click_with_modifiers_is_sent_as_mouse_events_not_a_press() {
    let h = pixels();
    canvas_reacts(&h);
    let e = h.engine();
    let c = ctx("s1");
    shot(&e, &c, "w9000");
    // On the Save button: cmd-click goes as events with cmd held.
    let t = ok(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "coordinate": [40, 20], "modifiers": "cmd"}),
    );
    assert!(t.starts_with("Clicked (40, 20) in s1"), "{t}");
    assert!(h.ax.performs().is_empty(), "{:?}", h.ax.performs());
    let (_, evs) = last_post(&h);
    assert!(evs.iter().all(|e| e.mods.cmd), "{evs:?}");
    // The same through a ref: events at its center, not mac_press.
    h.ax.with_tree(|t| t.set(9005, "AXValue", json!("Clicks: 0")));
    let tree = ok(&e, &c, "mac_read", json!({"window": "w9000"}));
    let m = ref_of(&tree, "button \"Clear\"");
    let t = ok(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "ref": m, "modifiers": "shift"}),
    );
    assert!(t.starts_with("Clicked button \"Clear\""), "{t}");
    assert!(h.ax.performs().is_empty(), "{:?}", h.ax.performs());
    let (_, evs) = last_post(&h);
    assert!(evs.iter().all(|e| e.mods.shift), "{evs:?}");
    assert_eq!((evs[0].x, evs[0].y), (250.0, 72.0));
}

#[test]
fn a_scroll_with_nothing_left_to_scroll_is_no_change_not_takeover() {
    let h = pixels();
    h.platform.on_mouse(|_, _| {});
    let e = h.engine();
    let c = ctx("s1");
    shot(&e, &c, "w9000");
    let r = call(
        &e,
        &c,
        "mac_computer",
        json!({"action": "scroll", "coordinate": [450, 400], "scroll_direction": "down"}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(t.contains("No change detected"), "{t}");
    assert!(t.contains("may already be at its end"), "{t}");
    let line = ok(&e, &c, "mac_context", json!({}));
    assert!(!line.contains("background=unreliable"), "{line}");
}

#[test]
fn a_double_click_that_only_selects_text_is_verified() {
    let h = pixels();
    h.ax.with_tree(|t| {
        t.set(9001, "AXFocusedUIElement", json!({"el": 9006}));
        t.set(9006, "AXSelectedTextRange", json!([4, 0]));
    });
    let ax = h.ax.clone();
    h.platform.on_mouse(move |_, evs| {
        if evs.iter().any(|e| e.kind == MouseKind::Up && e.clicks == 2) {
            ax.with_tree(|t| t.set(9006, "AXSelectedTextRange", json!([0, 5])));
        }
    });
    let e = h.engine();
    let c = ctx("s1");
    shot(&e, &c, "w9000");
    let t = ok(
        &e,
        &c,
        "mac_computer",
        json!({"action": "double_click", "coordinate": [450, 400]}),
    );
    assert!(t.contains("Verified: the text selection changed"), "{t}");
}
