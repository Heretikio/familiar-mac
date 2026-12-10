//! Golden renders of hand-made snapshots, each with a token budget
//! (DESIGN 6.3, 19.8). `UPDATE_GOLDEN=1 cargo test -p fm-engine --test golden`
//! rewrites them; review the diff before committing.

mod common;

use common::*;
use fm_ax_api::Rect;
use fm_proto::errors::ErrorCode;
use serde_json::json;

#[test]
fn textedit_document_with_a_save_sheet() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let t = ok(&e, &ctx("s1"), "mac_read", json!({"app": "TextEdit"}));
    golden("textedit", &t, 450);
    // The password-free sheet, the focused text area and the default button.
    assert!(t.contains("sheet \"Save As\""));
    assert!(t.contains(" default"));
    assert!(t.contains("text area"));
    assert!(t.contains("Sheet open: actions outside the sheet are blocked."));
}

#[test]
fn fixture_form() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_read",
        json!({"app": "Familiar Fixture"}),
    );
    golden("fixture_form", &t, 650);
    assert!(t.contains("password field \"Password\""));
    assert!(t.contains("value=(hidden)"));
    assert!(!t.contains("hunter2"));
}

#[test]
fn finder_window() {
    let h = H::new(&["finder"]);
    let e = h.engine();
    let t = ok(&e, &ctx("s1"), "mac_read", json!({"app": "Finder"}));
    golden("finder", &t, 650);
    // Rows below the window are not shown with visible_only (the default).
    assert!(!t.contains("Trip plan.pages"));
}

#[test]
fn system_settings_with_the_privacy_pane_selected() {
    let h = H::new(&["settings_privacy"]);
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_read",
        json!({"app": "System Settings"}),
        ErrorCode::RefusedApp,
    );
    golden("settings_privacy_refused", &t, 160);
    // The same window on a general pane is usable.
    h.ax.with_tree(|tr| {
        tr.set(3030, "AXSelected", json!(false));
        tr.set(3010, "AXSelected", json!(true));
        tr.set(3002, "AXTitle", json!("General"));
    });
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_read",
        json!({"app": "System Settings"}),
    );
    golden("settings_general", &t, 450);
}

#[test]
fn electron_like_thin_tree() {
    let h = H::new(&["electron_thin"]);
    let e = h.engine();
    let t = ok(&e, &ctx("s1"), "mac_read", json!({"app": "Chatter"}));
    golden("electron_thin", &t, 120);
}

#[test]
fn context_lists_apps_windows_and_refusals() {
    let mut h = H::new(&["textedit", "finder", "electron_thin"]);
    h.add_plain_app(
        900,
        "com.1password.1password",
        "1Password",
        Some(Rect::new(50.0, 50.0, 400.0, 300.0)),
    );
    let e = h.engine();
    let t = ok(&e, &ctx("s1"), "mac_context", json!({}));
    golden("context", &t, 450);
    assert!(t.contains("1Password (com.1password.1password) pid:900 refused"));
    // Its window by id only, from the window list, so it can be closed
    // (DECISIONS 28); no title, nothing read through accessibility.
    assert!(
        t.contains("\n  w9000 (refused, not read) Only mac_window close or mac_quit work on it.\n"),
        "{t}"
    );
    let app900 = fm_ax_api::AxBackend::app_element(h.ax.as_ref(), 900);
    assert!(
        h.ax.calls().iter().all(|c| c.el != app900.0),
        "{:?}",
        h.ax.calls()
    );
}

#[test]
fn context_lists_no_windows_of_a_fixed_entry() {
    let mut h = H::new(&["textedit"]);
    h.add_plain_app(
        950,
        "com.apple.SecurityAgent",
        "SecurityAgent",
        Some(Rect::new(50.0, 50.0, 400.0, 300.0)),
    );
    let e = h.engine();
    let t = ok(&e, &ctx("s1"), "mac_context", json!({}));
    assert!(t.contains("pid:950 refused"), "{t}");
    assert!(!t.contains("w9500"), "{t}");
}

#[test]
fn context_without_trust_names_the_missing_grant() {
    let h = H::new(&["textedit", "finder"]);
    h.ax.set_trusted(false);
    let e = h.engine();
    let t = ok(&e, &ctx("s1"), "mac_context", json!({}));
    golden("context_untrusted", &t, 200);
    assert!(t.contains("Accessibility: NOT granted"));
    assert!(t.contains("TextEdit (com.apple.TextEdit) pid:812"));
    assert!(!t.contains("w4821"));
}

#[test]
fn menu_list_with_shortcuts() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_menu_list",
        json!({"app": "TextEdit", "path": "File"}),
    );
    golden("menu_file", &t, 80);
}

/// The ref right after `prefix` on the line that holds it.
fn ref_after(text: &str, prefix: &str) -> String {
    let line = text
        .lines()
        .find(|l| l.contains(prefix))
        .unwrap_or_else(|| panic!("no {prefix:?} in {text}"));
    let rest = &line[line.find(prefix).unwrap() + prefix.len()..];
    rest[..rest.find(']').unwrap()].to_string()
}

#[test]
fn close_with_a_save_sheet_then_answering_it() {
    // Pinned word for word: an agent found this report clear ("sheet
    // opened", then "Verified: the window closed."; feedback item 10).
    let h = H::new(&["window_writer"]);
    h.ax.on_perform(90010, "AXPress", |t| {
        t.add_child(
            90002,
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
            .unwrap(),
        )
        .unwrap();
    });
    h.ax.on_perform(90051, "AXPress", |t| t.remove(90002));
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(
        &e,
        &c,
        "mac_window",
        json!({"window": "w9000", "action": "close"}),
    );
    golden("close_save_sheet", &t, 200);
    assert!(t.contains("] opened"), "{t}");
    assert!(t.contains("\nVerified: a sheet opened.\n"), "{t}");
    let dont = ref_after(&t, "\"Don't Save\" [");
    let t = ok(&e, &c, "mac_press", json!({"ref": dont}));
    golden("close_save_sheet_answered", &t, 120);
    assert!(t.contains("\nVerified: the window closed."), "{t}");
}
