//! The browser extension's methods (M5 contract): `familiar/browser/window`
//! matches a browser window by bounds, the shown tab's title and URL and
//! the group title, and lists only real dialogs over it;
//! `familiar/browser/input` maps viewport pixels through the web area's
//! origin and the zoom, acts through accessibility where it can, and
//! answers `needs_takeover` where only the real pointer would do. Also
//! `mac_read` with `scope: "page"`. All on FakeAx and FakePlatform.

mod common;

use common::*;
use fm_ax_api::snapshot::SnapNode;
use fm_proto::browser::{BrowserTarget, Dialog, InputArgs, parse_input, parse_target};
use fm_proto::errors::ErrorCode;
use fm_proto::handler::{EngineApi, EngineResult};
use serde_json::{Value, json};

const MAIL: &str = "https://mail.example/inbox";

fn facts(bounds: [f64; 4], title: &str, url: &str) -> Value {
    json!({
        "browser": {"name": "Chrome", "displayName": "Chrome", "deviceId": "d1", "extensionVersion": "1.0.0"},
        "window": {"windowId": 7, "bounds": {"left": bounds[0], "top": bounds[1], "width": bounds[2], "height": bounds[3]},
                   "focused": true, "state": "normal", "incognito": false, "title": title, "url": url,
                   "activeTab": null, "familiarTabs": []},
        "tab": {"tabId": 42, "title": title, "url": url, "active": true, "familiar": true,
                "group": "Familiar: pi", "session": "abc", "inSession": true, "zoom": 1.0}
    })
}

fn target(bounds: [f64; 4], title: &str, url: &str) -> BrowserTarget {
    parse_target(&facts(bounds, title, url)).unwrap()
}

const W1: [f64; 4] = [100.0, 60.0, 1100.0, 760.0];

fn input(action: &str, extra: Value) -> InputArgs {
    let mut v = facts(W1, "Inbox", MAIL);
    v["action"] = json!(action);
    if let Value::Object(m) = extra {
        for (k, x) in m {
            v[k] = x;
        }
    }
    parse_input(&v).unwrap()
}

fn run_input(h: &H, a: &InputArgs) -> EngineResult {
    let e = h.engine();
    let r = e.browser_input(&ctx("b1"), a);
    check_invariants(&r);
    r
}

#[test]
fn the_url_decides_between_two_windows_with_the_same_bounds_and_title() {
    let h = H::new(&["chrome_m5"]);
    let e = h.engine();
    let (a, audit) = e
        .browser_window(&ctx("b1"), &target(W1, "Inbox", MAIL))
        .unwrap();
    assert_eq!(a.window.as_deref(), Some("w6400"));
    assert_eq!(a.pid, Some(640));
    assert_eq!(audit.route.as_deref(), Some("browser-window"));
    assert_eq!(audit.target.unwrap().window.as_deref(), Some("w6400"));
    let (a, _) = e
        .browser_window(&ctx("b1"), &target(W1, "Inbox", "https://other.example/"))
        .unwrap();
    assert_eq!(a.window.as_deref(), Some("w6401"));
}

#[test]
fn a_tie_that_nothing_decides_is_not_guessed() {
    let h = H::new(&["chrome_m5"]);
    let (a, _) = h
        .engine()
        .browser_window(
            &ctx("b1"),
            &target(W1, "Inbox", "https://elsewhere.example/"),
        )
        .unwrap();
    assert_eq!(a.window, None);
    assert!(a.dialogs.is_empty());
}

#[test]
fn bounds_alone_find_a_window_whose_title_changed() {
    let h = H::new(&["chrome_m5"]);
    let (a, _) = h
        .engine()
        .browser_window(
            &ctx("b1"),
            &target(
                [1300.0, 100.0, 800.0, 600.0],
                "Renamed by the page",
                "https://news.example/",
            ),
        )
        .unwrap();
    assert_eq!(a.window.as_deref(), Some("w6402"));
    // Far from every window and an unknown title: no window.
    let (a, _) = h
        .engine()
        .browser_window(
            &ctx("b1"),
            &target([0.0, 0.0, 300.0, 300.0], "Nothing", "https://x.example/"),
        )
        .unwrap();
    assert_eq!(a.window, None);
}

#[test]
fn dialogs_are_only_real_dialogs_over_the_window() {
    let h = H::new(&["chrome_m5"]);
    let (a, _) = h
        .engine()
        .browser_window(&ctx("b1"), &target(W1, "Inbox", MAIL))
        .unwrap();
    // The sign-in dialog; not Familiar's own prompt, not the extension
    // popup, not the dialog on another part of the screen.
    assert_eq!(
        a.dialogs,
        vec![Dialog {
            window: "w6403".into(),
            role: "AXDialog".into(),
            title: "Sign in".into(),
        }]
    );
    // A sheet on the window comes first, under the window's own id.
    h.ax.with_tree(|t| {
        t.add_child(
            64100,
            SnapNode::new(64190, "AXSheet")
                .attr("AXTitle", json!("Print"))
                .attr("AXFrame", json!([300, 100, 500, 400])),
        )
        .unwrap();
    });
    let (a, _) = h
        .engine()
        .browser_window(&ctx("b1"), &target(W1, "Inbox", MAIL))
        .unwrap();
    assert_eq!(a.dialogs[0].window, "w6400");
    assert_eq!(a.dialogs[0].role, "AXSheet");
    assert_eq!(a.dialogs[0].title, "Print");
}

#[test]
fn a_refused_or_missing_browser_matches_nothing() {
    let mut h = H::new(&[]);
    h.add_plain_app(
        900,
        "com.apple.keychainaccess",
        "Keychain Access",
        Some(fm_ax_api::Rect::new(100.0, 60.0, 1100.0, 760.0)),
    );
    let (a, _) = h
        .engine()
        .browser_window(&ctx("b1"), &target(W1, "Inbox", MAIL))
        .unwrap();
    assert_eq!(a.window, None);
}

#[test]
fn left_click_presses_the_link_under_the_point() {
    let h = H::new(&["chrome_m5"]);
    // The web area starts at (100, 140); the link's text is at (152, 182).
    let r = run_input(&h, &input("left_click", json!({"coordinate": [60, 50]})));
    assert!(!r.output.is_error, "{}", r.output.text);
    let t = &r.output.text;
    assert!(t.starts_with("Pressed link"), "{t}");
    assert!(
        t.contains("through accessibility (screen point 160, 190), not with the real pointer"),
        "{t}"
    );
    assert!(
        h.ax.performs().contains(&(64120, "AXPress".to_string())),
        "{:?}",
        h.ax.performs()
    );
    assert!(
        r.audit
            .route
            .as_deref()
            .unwrap()
            .starts_with("browser-input-"),
        "{:?}",
        r.audit.route
    );
}

#[test]
fn coordinates_are_scaled_by_the_page_zoom() {
    let h = H::new(&["chrome_m5"]);
    let mut a = input("left_click", json!({"coordinate": [30, 25]}));
    a.target.tab.zoom = Some(2.0);
    let r = run_input(&h, &a);
    assert!(!r.output.is_error, "{}", r.output.text);
    assert!(h.ax.performs().contains(&(64120, "AXPress".to_string())));
    // Outside the page at that zoom.
    let mut a = input("left_click", json!({"coordinate": [600, 10]}));
    a.target.tab.zoom = Some(2.0);
    let r = run_input(&h, &a);
    assert!(
        r.output.text.starts_with("Error [invalid_args]"),
        "{}",
        r.output.text
    );
    assert!(
        r.output
            .text
            .contains("550 x 340 viewport pixels at zoom 2"),
        "{}",
        r.output.text
    );
}

#[test]
fn right_click_opens_the_context_menu_through_accessibility() {
    let h = H::new(&["chrome_m5"]);
    let r = run_input(&h, &input("right_click", json!({"coordinate": [610, 50]})));
    assert!(!r.output.is_error, "{}", r.output.text);
    assert!(
        r.output
            .text
            .starts_with("Opened the context menu of button \"More\""),
        "{}",
        r.output.text
    );
    assert!(h.ax.performs().contains(&(64124, "AXShowMenu".to_string())));
}

#[test]
fn what_needs_the_real_pointer_answers_needs_takeover() {
    let h = H::new(&["chrome_m5"]);
    for action in ["double_click", "triple_click", "hover", "scroll"] {
        let r = run_input(&h, &input(action, json!({"coordinate": [60, 50]})));
        assert!(
            r.output.text.starts_with("Error [needs_takeover]"),
            "{action}: {}",
            r.output.text
        );
        assert!(r.output.text.contains("take-over"), "{}", r.output.text);
    }
    // Plain text takes no press: a real click would be needed.
    let r = run_input(&h, &input("left_click", json!({"coordinate": [60, 305]})));
    assert!(
        r.output.text.starts_with("Error [needs_takeover]"),
        "{}",
        r.output.text
    );
    assert!(
        r.output.text.contains("text \"Plain words\"") || r.output.text.contains("Plain words"),
        "{}",
        r.output.text
    );
    // A click with a modifier held.
    let r = run_input(
        &h,
        &input(
            "left_click",
            json!({"coordinate": [60, 50], "modifiers": "cmd"}),
        ),
    );
    assert!(
        r.output.text.starts_with("Error [needs_takeover]"),
        "{}",
        r.output.text
    );
    assert!(h.ax.performs().is_empty(), "{:?}", h.ax.performs());
}

#[test]
fn bad_input_is_refused_before_anything_happens() {
    let h = H::new(&["chrome_m5"]);
    let r = run_input(&h, &input("left_click", json!({})));
    assert!(
        r.output.text.starts_with("Error [invalid_args]"),
        "{}",
        r.output.text
    );
    let r = run_input(&h, &input("type", json!({})));
    assert!(
        r.output.text.starts_with("Error [invalid_args]"),
        "{}",
        r.output.text
    );
    let mut a = input("left_click", json!({"coordinate": [60, 50]}));
    a.target.window.bounds.left = Some(5000.0);
    a.target.tab.title = "Unknown".into();
    a.target.window.title = "Unknown".into();
    let r = run_input(&h, &a);
    assert!(
        r.output.text.starts_with("Error [window_not_found]"),
        "{}",
        r.output.text
    );
    assert!(r.output.text.contains("tab 42"), "{}", r.output.text);
}

#[test]
fn typing_goes_to_the_focused_field_of_the_page() {
    let h = H::new(&["chrome_m5"]);
    let r = run_input(&h, &input("type", json!({"text": "invoices"})));
    assert!(!r.output.is_error, "{}", r.output.text);
    assert!(
        r.output.text.starts_with("Into text field \"Search mail\""),
        "{}",
        r.output.text
    );
    assert!(
        h.ax.sets().iter().any(|(el, _, _)| *el == 64122),
        "{:?}",
        h.ax.sets()
    );
    // Focus in the browser's own address bar is not the page.
    h.ax.with_tree(|t| t.focus(64106));
    let r = run_input(&h, &input("type", json!({"text": "x"})));
    assert!(
        r.output.text.starts_with("Error [not_settable]"),
        "{}",
        r.output.text
    );
    assert!(
        r.output.text.contains("click the field first"),
        "{}",
        r.output.text
    );
}

#[test]
fn a_password_field_gets_no_text() {
    let h = H::new(&["chrome_m5"]);
    h.ax.with_tree(|t| t.focus(64125));
    let r = run_input(&h, &input("type", json!({"text": "hunter2"})));
    assert!(
        r.output.text.starts_with("Error [refused_field]"),
        "{}",
        r.output.text
    );
    assert!(!r.output.text.contains("hunter2"));
}

#[test]
fn keys_go_to_the_focused_field_with_browser_key_names() {
    let h = H::new(&["chrome_m5"]);
    h.platform.set_can_post_keys(true);
    h.platform.set_post_result(Ok(()));
    let r = run_input(&h, &input("key", json!({"text": "ctrl+a BackSpace"})));
    assert!(!r.output.is_error, "{}", r.output.text);
    assert!(!h.platform.posted().is_empty());
}

#[test]
fn mac_read_scope_page_reads_only_the_web_page() {
    let h = H::new(&["chrome_m5"]);
    let e = h.engine();
    let c = ctx("b1");
    let t = ok(
        &e,
        &c,
        "mac_read",
        json!({"window": "w6400", "scope": "page"}),
    );
    assert!(
        t.starts_with(&format!("Page \"Inbox\" url={MAIL} in w6400")),
        "{t}"
    );
    assert!(t.contains("Next"), "{t}");
    assert!(!t.contains("Address and search bar"), "{t}");
    // The whole window is still the default, and scope window says so.
    let w = ok(
        &e,
        &c,
        "mac_read",
        json!({"window": "w6400", "scope": "window"}),
    );
    assert!(w.contains("Address and search bar"), "{w}");
    let d = ok(&e, &c, "mac_read", json!({"window": "w6400"}));
    assert!(d.contains("Address and search bar"), "{d}");
    // A window without a page says so.
    let f = fails(
        &e,
        &c,
        "mac_read",
        json!({"window": "w6403", "scope": "page"}),
        ErrorCode::TreeUnavailable,
    );
    assert!(f.contains("scope \"window\""), "{f}");
}

#[test]
fn familiars_own_prompt_window_is_refused_but_not_the_browser() {
    let h = H::new(&["chrome_m5"]);
    let e = h.engine();
    let c = ctx("b1");
    let t = fails(
        &e,
        &c,
        "mac_read",
        json!({"window": "w6404"}),
        ErrorCode::RefusedApp,
    );
    assert!(t.contains("Familiar's own prompt in Google Chrome"), "{t}");
    assert!(t.contains("Only this window is refused"), "{t}");
    // The browser's other windows stay usable.
    ok(&e, &c, "mac_read", json!({"window": "w6400"}));
}

fn switched(h: &H) -> bool {
    h.ax.sets()
        .iter()
        .any(|(_, a, _)| a == "AXManualAccessibility")
}

#[test]
fn a_lookup_switches_no_tree_on_and_input_does() {
    let h = H::new(&["chrome_m5"]);
    let e = h.engine();
    e.browser_window(&ctx("b1"), &target(W1, "Inbox", MAIL))
        .unwrap();
    assert!(!switched(&h), "the window lookup switched Chrome's tree on");
    let r = e.browser_input(
        &ctx("b1"),
        &input("left_click", json!({"coordinate": [60, 50]})),
    );
    assert!(!r.output.is_error, "{}", r.output.text);
    assert!(
        switched(&h),
        "input works on the page's tree, which needs the switch"
    );
}
