//! Disabled menu items (DESIGN 6.2, 6.4): the error says what may disable
//! the item (the app in front or not, its focused window, an open sheet),
//! a sheet stops cooperative activation, and a close command the app
//! disables while its window still has a close button is done by that
//! button, saying so.

mod common;

use std::time::Duration;

use common::*;
use fm_ax_api::Platform;
use fm_ax_api::snapshot::SnapNode;
use fm_proto::errors::ErrorCode;
use fm_proto::results::VerdictCode;
use serde_json::json;

const FILE_MENU: u64 = 22;
const SAVE_SHEET: u64 = 9;
const WINDOW: u64 = 2;
const CLOSE_BUTTON: u64 = 30;

/// Adds a disabled item `title` (node `id`) to TextEdit's File menu.
fn disabled_item(h: &H, id: u64, title: &str) {
    h.ax.with_tree(|t| {
        t.add_child(
            FILE_MENU,
            SnapNode::new(id, "AXMenuItem")
                .attr("AXTitle", json!(title))
                .attr("AXEnabled", json!(false))
                .action("AXPress"),
        )
        .unwrap();
    });
}

/// The close button closes the window (node and CG window w4821).
fn close_button_closes(h: &H) {
    let p = h.platform.clone();
    h.ax.on_perform(CLOSE_BUTTON, "AXPress", move |t| {
        t.remove(WINDOW);
        let mut ws = p.windows();
        ws.retain(|w| w.id != 4821);
        p.set_windows(ws);
    });
}

/// Finder in front, TextEdit behind it with no sheet open; the user idle,
/// and activation would work if it were tried.
fn background_textedit() -> H {
    let h = H::new(&["finder", "textedit"]);
    h.ax.with_tree(|t| t.remove(SAVE_SHEET));
    h.platform
        .set_since_user_input(Some(Duration::from_secs(5)));
    h.platform.on_activate(|_| {});
    h
}

#[test]
fn a_disabled_close_presses_the_windows_close_button_and_says_so() {
    let h = background_textedit();
    disabled_item(&h, 28, "Close");
    close_button_closes(&h);
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "File > Close"}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    let l: Vec<&str> = t.lines().collect();
    // The close report of mac_window, word for word (feedback item 10).
    assert_eq!(
        l[0],
        "Pressed the close button of window \"Untitled 2\" (w4821) in TextEdit by AX press."
    );
    assert_eq!(l[1], "Changes: window \"Untitled 2\" closed.");
    assert_eq!(l[2], "Verified: the window closed.");
    assert_eq!(
        l[3],
        "Note: the menu item \"File > Close\" is disabled in TextEdit while it is in the background, so the window's own close button was pressed instead."
    );
    assert_eq!(h.ax.performs(), vec![(CLOSE_BUTTON, "AXPress".to_string())]);
    // In the background: nothing was brought forward.
    assert!(h.platform.activated().is_empty());
    assert_eq!(
        r.audit.route.as_deref(),
        Some("ax-press-close-button-for-menu-item")
    );
    assert_eq!(r.audit.verdict, Some(VerdictCode::Verified));
}

#[test]
fn a_disabled_close_that_opens_a_save_sheet_reports_it() {
    let h = background_textedit();
    disabled_item(&h, 28, "Close Window");
    h.ax.on_perform(CLOSE_BUTTON, "AXPress", |t| {
        t.add_child(
            WINDOW,
            SnapNode::new(90, "AXSheet")
                .attr("AXDescription", json!("Save changes?"))
                .attr("AXFrame", json!([200, 122, 500, 180]))
                .child(
                    SnapNode::new(91, "AXButton")
                        .attr("AXTitle", json!("Don't Save"))
                        .attr("AXFrame", json!([220, 260, 100, 24]))
                        .action("AXPress"),
                ),
        )
        .unwrap();
    });
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "File > Close Window"}),
    );
    let l: Vec<&str> = t.lines().collect();
    assert!(
        l[1].starts_with("Changes: sheet \"Save changes?\" [m"),
        "{t}"
    );
    assert!(l[1].contains("] opened"), "{t}");
    assert_eq!(l[2], "Verified: a sheet opened.");
    assert!(
        l[3].starts_with("Note: the menu item \"File > Close Window\" is disabled"),
        "{t}"
    );
    assert!(l[4].starts_with("Sheet \"Save changes?\" [m"), "{t}");
}

#[test]
fn close_tab_is_not_done_by_the_window_close_button() {
    let h = background_textedit();
    disabled_item(&h, 28, "Close Tab");
    h.platform.set_activate_result(Err("declined".into()));
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "File > Close Tab"}),
    );
    assert!(r.output.is_error, "{}", r.output.text);
    assert!(
        !h.ax
            .performs()
            .contains(&(CLOSE_BUTTON, "AXPress".to_string()))
    );
}

#[test]
fn an_open_sheet_is_named_as_the_reason_and_nothing_comes_forward() {
    let h = H::new(&["finder", "textedit"]);
    h.platform
        .set_since_user_input(Some(Duration::from_secs(5)));
    h.platform.on_activate(|_| {});
    disabled_item(&h, 28, "Close");
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "File > Close"}),
        ErrorCode::MenuItemDisabled,
    );
    assert!(
        t.starts_with(
            "Error [menu_item_disabled]: the menu item \"File > Close\" is disabled in TextEdit. TextEdit is in the background; its focused window is window \"Untitled 2\" (w4821), and sheet \"Save As\" is open on it, which disables the window's other commands: answer the sheet first (mac_read with window w4821 shows its buttons)."
        ),
        "{t}"
    );
    // The next step no longer points at pressing something.
    assert!(
        t.contains("Next step: act on the reason the message gives"),
        "{t}"
    );
    assert!(h.platform.activated().is_empty());
    assert!(h.ax.performs().is_empty());
}

#[test]
fn in_front_without_a_sheet_the_item_likely_needs_a_selection() {
    let h = H::new(&["textedit"]);
    h.ax.with_tree(|t| t.remove(SAVE_SHEET));
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "File > Revert To"}),
        ErrorCode::MenuItemDisabled,
    );
    assert!(
        t.starts_with(
            "Error [menu_item_disabled]: the menu item \"File > Revert To\" is disabled in TextEdit. TextEdit is the frontmost app; its focused window is window \"Untitled 2\" (w4821), with no sheet open, so the item likely needs a selection or input in that window first, or does not apply to it now."
        ),
        "{t}"
    );
}

#[test]
fn in_the_background_when_activation_cannot_be_judged_the_background_is_named() {
    // The platform cannot tell when the user last gave input, so nothing
    // is brought forward and the item stays disabled.
    let h = H::new(&["finder", "textedit"]);
    h.ax.with_tree(|t| t.remove(SAVE_SHEET));
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "File > Revert To"}),
        ErrorCode::MenuItemDisabled,
    );
    assert!(
        t.contains("TextEdit is in the background; its focused window is window \"Untitled 2\" (w4821), with no sheet open. Items that act on the front window can read disabled while the app is in the background."),
        "{t}"
    );
}

#[test]
fn an_app_with_no_window_says_so() {
    let h = H::new(&["textedit"]);
    h.ax.with_tree(|t| t.remove(WINDOW));
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "File > Revert To"}),
        ErrorCode::MenuItemDisabled,
    );
    assert!(
        t.contains("TextEdit is the frontmost app and has no open window"),
        "{t}"
    );
}
