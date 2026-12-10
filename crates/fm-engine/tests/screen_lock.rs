//! A locked screen (DESIGN 6.4, `screen_locked`): macOS then answers
//! AXWindows with the application element itself, so reads would loop to
//! the element cap and `mac_context` would list `(no window id)`. Detected
//! from the platform's session state before any read, and from that
//! self-nesting answer when the platform cannot tell.

mod common;

use common::*;
use fm_proto::errors::ErrorCode;
use serde_json::{Value, json};

const MESSAGE: &str = "Error [screen_locked]: the Mac's screen is locked; accessibility reads return nothing useful until it is unlocked.\nNext step: ask the user to unlock the Mac (or wait until they do), then call again; do not retry in a loop while it is locked.";

fn every_tool() -> Vec<(&'static str, Value)> {
    vec![
        ("mac_context", json!({})),
        ("mac_read", json!({"app": "TextEdit"})),
        ("mac_read", json!({})),
        ("mac_find", json!({"query": "save", "app": "TextEdit"})),
        ("mac_get_text", json!({"window": "w4821"})),
        ("mac_press", json!({"ref": "m1"})),
        ("mac_set_value", json!({"ref": "m1", "value": "x"})),
        ("mac_type", json!({"text": "x"})),
        ("mac_key", json!({"text": "cmd+s", "app": "TextEdit"})),
        (
            "mac_menu",
            json!({"app": "TextEdit", "path": "File > Save"}),
        ),
        ("mac_menu_list", json!({"app": "TextEdit"})),
        ("mac_window", json!({"window": "w4821", "action": "close"})),
        ("mac_wait_for", json!({"app": "TextEdit", "idle": true})),
        ("mac_open", json!({"app": "TextEdit"})),
        ("mac_quit", json!({"app": "TextEdit"})),
    ]
}

#[test]
fn every_tool_answers_screen_locked_without_reading() {
    let h = H::new(&["textedit", "finder"]);
    h.platform.set_screen_locked(Some(true));
    let e = h.engine();
    let c = ctx("s1");
    for (tool, args) in every_tool() {
        let r = call(&e, &c, tool, args);
        assert!(r.output.is_error, "{tool}: {}", r.output.text);
        assert_eq!(r.output.text, MESSAGE, "{tool}");
    }
    assert!(h.ax.calls().is_empty(), "{:?}", h.ax.calls());
    assert!(h.platform.terminated().is_empty() && h.platform.opened().is_empty());
}

/// What a probe saw on a locked Mac: the app lists itself as its window.
fn nests_itself(h: &H) {
    h.ax.with_tree(|t| {
        t.set(1, "AXWindows", json!([{"el": 1}]));
        t.set(1, "AXFocusedWindow", json!({"el": 1}));
    });
}

#[test]
fn an_app_that_lists_itself_as_its_window_means_the_screen_is_locked() {
    let h = H::new(&["textedit"]);
    // The platform cannot tell; the symptom alone decides.
    h.platform.set_screen_locked(None);
    nests_itself(&h);
    let e = h.engine();
    let c = ctx("s1");
    for (tool, args) in [
        ("mac_context", json!({})),
        ("mac_read", json!({"app": "TextEdit"})),
        ("mac_read", json!({})),
        ("mac_type", json!({"text": "x"})),
        ("mac_find", json!({"query": "save", "app": "TextEdit"})),
        ("mac_menu_list", json!({"app": "TextEdit"})),
    ] {
        let r = call(&e, &c, tool, args);
        assert_eq!(r.output.text, MESSAGE, "{tool}");
    }
    // Nothing was walked: never more than the window lists were read.
    assert!(h.ax.calls().iter().all(|c| c.el == 1), "{:?}", h.ax.calls());
}

#[test]
fn an_unlocked_screen_changes_nothing() {
    let h = H::new(&["textedit"]);
    h.platform.set_screen_locked(Some(false));
    let e = h.engine();
    let t = ok(&e, &ctx("s1"), "mac_context", json!({}));
    assert!(t.contains("w4821 \"Untitled 2\""), "{t}");
    fails(
        &e,
        &ctx("s1"),
        "mac_window",
        json!({"window": "w4821", "action": "close"}),
        ErrorCode::BlockedByDialog,
    );
}
