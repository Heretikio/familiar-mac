//! The guards read before every part of a key post (DESIGN 11.3, 11.4):
//! keys that move focus (Tab, Return, arrows) inside one `mac_key` or
//! `mac_type` call cannot carry the keys after them onto a password field
//! or into a refused window, and keys without a ref never reach a focused
//! element that sits in a refused window. FakePlatform's `on_post` hook
//! plays the app moving focus; nothing posts a real event.

mod common;

use common::*;
use fm_ax_api::input::KeyEvent;
use fm_ax_api::snapshot::SnapNode;
use serde_json::json;

/// Every key code and text posted, in order.
fn posted_keys(h: &H) -> Vec<String> {
    h.platform
        .posted()
        .iter()
        .flat_map(|(_, ev)| ev.iter())
        .filter_map(|e| match e {
            KeyEvent::Key {
                code, down: true, ..
            } => Some(format!("{code:#x}")),
            KeyEvent::Text(s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

/// The fixture form with focus on its Name field (1011); a Tab moves focus
/// to the next field, the password field (1012).
fn form_tabbing_to_password() -> H {
    let h = H::new(&["fixture_form"]);
    h.platform.set_post_result(Ok(()));
    h.ax.with_tree(|t| t.focus(1011));
    let ax = h.ax.clone();
    h.platform.on_post(move |_, events| {
        if events.iter().any(|e| {
            matches!(
                e,
                KeyEvent::Key {
                    code: 0x30,
                    down: true,
                    ..
                }
            )
        }) {
            ax.with_tree(|t| t.focus(1012));
        }
    });
    h
}

#[test]
fn a_tab_inside_mac_key_cannot_carry_the_rest_into_a_password_field() {
    let h = form_tabbing_to_password();
    let e = h.engine();
    let c = ctx("s1");
    let r = call(
        &e,
        &c,
        "mac_key",
        json!({"text": "Tab h u n t e r 2 Return", "app": "Familiar Fixture"}),
    );
    let t = &r.output.text;
    assert!(t.starts_with("Error [refused_field]"), "{t}");
    assert!(t.contains("focus moved to a password field"), "{t}");
    assert!(t.contains("not sent"), "{t}");
    // Lengths only in the audit: the dispatcher keeps no typed text.
    assert!(r.audit.password_input);
    assert!(!r.audit.text_target_checked);
    // Only the Tab went; no letter reached the password field.
    assert_eq!(posted_keys(&h), vec!["0x30"]);
}

#[test]
fn a_tab_inside_typed_keys_cannot_carry_the_rest_into_a_password_field() {
    let h = form_tabbing_to_password();
    let e = h.engine();
    let c = ctx("s1");
    ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let r = call(
        &e,
        &c,
        "mac_type",
        json!({"text": "ann\thunter2", "method": "keys"}),
    );
    let t = &r.output.text;
    assert!(t.starts_with("Error [refused_field]"), "{t}");
    assert!(!t.contains("hunter2"), "{t}");
    assert!(r.audit.password_input);
    assert_eq!(posted_keys(&h), vec!["ann", "0x30"]);
    // A Tab at the very end sends nothing after it: allowed.
    h.ax.with_tree(|t| t.focus(1011));
    let before = h.platform.posted().len();
    let r = call(
        &e,
        &c,
        "mac_key",
        json!({"text": "a Tab", "app": "Familiar Fixture"}),
    );
    assert!(!r.output.is_error, "{}", r.output.text);
    assert_eq!(h.platform.posted().len(), before + 1);
}

#[test]
fn repeated_tabs_stop_once_focus_is_on_a_password_field() {
    let h = form_tabbing_to_password();
    let e = h.engine();
    let c = ctx("s1");
    let r = call(
        &e,
        &c,
        "mac_key",
        json!({"text": "Tab", "repeat": 3, "app": "Familiar Fixture"}),
    );
    assert!(
        r.output.text.starts_with("Error [refused_field]"),
        "{}",
        r.output.text
    );
    assert!(r.audit.password_input);
    assert_eq!(h.platform.posted().len(), 1);
}

/// System Settings on General; `Return` in it switches to Privacy &
/// Security (a search result opened by keys).
fn settings_switching_on_return() -> H {
    let h = H::new(&["settings_privacy"]);
    h.platform.set_post_result(Ok(()));
    h.ax.with_tree(|t| {
        t.set(3030, "AXSelected", json!(false));
        t.set(3010, "AXSelected", json!(true));
        t.set(3002, "AXTitle", json!("General"));
    });
    let ax = h.ax.clone();
    h.platform.on_post(move |_, events| {
        if events.iter().any(|e| {
            matches!(
                e,
                KeyEvent::Key {
                    code: 0x24,
                    down: true,
                    ..
                }
            )
        }) {
            ax.with_tree(|t| {
                t.set(3010, "AXSelected", json!(false));
                t.set(3030, "AXSelected", json!(true));
                t.set(3002, "AXTitle", json!("Privacy & Security"));
            });
        }
    });
    h
}

#[test]
fn keys_that_open_a_refused_pane_stop_there() {
    let h = settings_switching_on_return();
    let e = h.engine();
    let c = ctx("s1");
    let r = call(
        &e,
        &c,
        "mac_key",
        json!({"text": "cmd+f l o g i n Return Tab Tab space", "app": "System Settings"}),
    );
    let t = &r.output.text;
    assert!(t.starts_with("Error [refused_app]"), "{t}");
    assert!(t.contains("\"Privacy & Security\""), "{t}");
    assert!(t.contains("the rest were not"), "{t}");
    assert!(r.audit.refused.is_some());
    let keys = posted_keys(&h);
    // cmd+f, the letters and Return went; no Tab, no Space.
    assert_eq!(keys.last().map(String::as_str), Some("0x24"), "{keys:?}");
    assert!(!keys.iter().any(|k| k == "0x30" || k == "0x31"), "{keys:?}");
}

/// System Settings on General (w-target), plus a second window titled as a
/// refused pane that holds the app's focused element (a button).
fn settings_with_focus_in_a_refused_window() -> H {
    let h = H::new(&["settings_privacy"]);
    h.platform.set_post_result(Ok(()));
    h.ax.with_tree(|t| {
        t.set(3030, "AXSelected", json!(false));
        t.set(3010, "AXSelected", json!(true));
        t.set(3002, "AXTitle", json!("General"));
    });
    h
}

fn open_refused_window(h: &H) {
    h.ax.with_tree(|t| {
        t.add_child(
            3001,
            SnapNode::new(3900, "AXWindow")
                .attr("AXTitle", json!("Full Disk Access"))
                .attr("AXSubrole", json!("AXStandardWindow"))
                .child(
                    SnapNode::new(3901, "AXButton")
                        .attr("AXTitle", json!("Allow"))
                        .attr("AXEnabled", json!(true))
                        .action("AXPress"),
                ),
        )
        .unwrap();
        t.focus(3901);
    });
}

#[test]
fn keys_without_a_ref_never_reach_a_focused_element_in_a_refused_window() {
    let h = settings_with_focus_in_a_refused_window();
    let e = h.engine();
    let c = ctx("s1");
    // The agent's default target: the usable General window.
    ok(&e, &c, "mac_read", json!({"app": "System Settings"}));
    // The app then puts a refused window in front, focus in it.
    open_refused_window(&h);
    for args in [
        json!({"text": "space"}),
        json!({"text": "Tab Tab space"}),
        json!({"text": "Return", "app": "System Settings"}),
    ] {
        let r = call(&e, &c, "mac_key", args.clone());
        let t = &r.output.text;
        assert!(t.starts_with("Error [refused_app]"), "{args}: {t}");
        // The refused window and its element are never named.
        assert!(!t.contains("Allow"), "{t}");
    }
    for method in ["keys", "auto", "insert"] {
        let r = call(&e, &c, "mac_type", json!({"text": " ", "method": method}));
        let t = &r.output.text;
        assert!(t.starts_with("Error [refused_app]"), "{method}: {t}");
        assert!(!t.contains("Allow"), "{t}");
    }
    assert!(h.platform.posted().is_empty(), "{:?}", h.platform.posted());
    assert!(
        !h.ax.sets().iter().any(|(id, _, _)| *id == 3901),
        "{:?}",
        h.ax.sets()
    );
}
