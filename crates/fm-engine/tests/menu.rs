//! `mac_menu` and `mac_menu_list` (DESIGN 6.2): path variants, the item
//! pressed (levels opened only when their menu is not in the tree), disabled
//! and missing items, listing with shortcuts, the deprecated `list: true`
//! alias on `mac_menu`, and context menus of a ref.

mod common;

use common::*;
use fm_ax_api::AxErr;
use fm_ax_api::fake::FakeOp;
use fm_ax_api::snapshot::SnapNode;
use fm_proto::errors::ErrorCode;
use fm_proto::results::VerdictCode;
use serde_json::json;

fn presses(h: &H) -> Vec<(u64, String)> {
    h.ax.performs()
}

#[test]
fn path_variants_press_only_the_item_when_its_menus_are_in_the_tree() {
    for path in [
        json!("Format > Font > Bold"),
        json!("format/font/bold"),
        json!(["FORMAT", " Font ", "Bold"]),
    ] {
        let h = H::new(&["textedit"]);
        let e = h.engine();
        let r = call(
            &e,
            &ctx("s1"),
            "mac_menu",
            json!({"app": "textedit.app", "path": path}),
        );
        assert!(!r.output.is_error, "{}", r.output.text);
        assert!(
            r.output
                .text
                .starts_with("Picked menu item \"Format > Font > Bold\" in TextEdit by AX press."),
            "{}",
            r.output.text
        );
        // Closed Cocoa menus are in the tree: no menu bar item is pressed
        // open (which can show the menu and hold the reply in a background
        // app), only the item itself.
        assert_eq!(presses(&h), vec![(54, "AXPress".to_string())]);
        assert_eq!(r.audit.route.as_deref(), Some("ax-menu"));
    }
}

#[test]
fn ellipsis_and_three_dots_are_the_same() {
    let h = H::new(&["textedit"]);
    // Saving opens a sheet (here: a new one replacing the old).
    h.ax.on_perform(23, "AXPress", |t| t.set(2, "AXTitle", json!("Letter.rtf")));
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "File > Save..."}),
    );
    let t = &r.output.text;
    assert!(
        t.starts_with("Picked menu item \"File > Save\u{2026}\" in TextEdit by AX press."),
        "{t}"
    );
    assert!(t.contains("window title now \"Letter.rtf\""), "{t}");
    assert_eq!(r.audit.verdict, Some(VerdictCode::Verified));
}

#[test]
fn a_disabled_item_fails_without_opening_anything() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "File > Revert To"}),
        ErrorCode::MenuItemDisabled,
    );
    assert!(t.starts_with("Error [menu_item_disabled]: the menu item \"File > Revert To\" is disabled in TextEdit."), "{t}");
    assert!(presses(&h).is_empty(), "{:?}", presses(&h));
}

/// The Font submenu of TextEdit is built only when Font is pressed open.
fn lazy_font_menu(h: &H) {
    h.ax.with_tree(|t| t.remove(53));
    h.ax.on_perform(52, "AXPress", |t| {
        if t.children(52).is_empty() {
            let m = SnapNode::new(53, "AXMenu").child(
                SnapNode::new(54, "AXMenuItem")
                    .attr("AXTitle", json!("Bold"))
                    .action("AXPress")
                    .action("AXCancel"),
            );
            t.add_child(52, m).unwrap();
        }
    });
}

#[test]
fn a_level_whose_menu_is_not_in_the_tree_is_pressed_open() {
    let h = H::new(&["textedit"]);
    lazy_font_menu(&h);
    let e = h.engine();
    ok(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "Format > Font > Bold"}),
    );
    assert_eq!(
        presses(&h),
        vec![(52, "AXPress".to_string()), (54, "AXPress".to_string())]
    );
}

#[test]
fn a_missing_item_lists_what_is_there() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "File > Print"}),
        ErrorCode::MenuItemNotFound,
    );
    assert!(
        t.starts_with("Error [menu_item_not_found]: TextEdit has no item \"Print\" in menu \"File\".\nNext step: use the exact titles of one of the items listed below, or call mac_menu_list"),
        "{t}"
    );
    assert!(t.contains("Items in menu \"File\": \"Save\u{2026}\", \"Duplicate\", \"Revert To\", \"Export as PDF\u{2026}\""), "{t}");
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "Window"}),
        ErrorCode::MenuItemNotFound,
    );
    assert!(t.contains("in the menu bar"), "{t}");
    // Past an item that has no submenu (listed, so nothing is pressed).
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_menu_list",
        json!({"app": "TextEdit", "path": "File > Duplicate > Again"}),
        ErrorCode::MenuItemNotFound,
    );
    assert!(
        t.contains("the menu item \"File > Duplicate\" in TextEdit has no submenu, so it holds no item \"Again\"."),
        "{t}"
    );
    // mac_menu_list answers a missing submenu the same way.
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_menu_list",
        json!({"app": "TextEdit", "path": "Edit"}),
        ErrorCode::MenuItemNotFound,
    );
    assert!(
        t.contains("TextEdit has no item \"Edit\" in the menu bar."),
        "{t}"
    );
    assert!(
        t.contains("Items in the menu bar: \"TextEdit\", \"File\", \"Format\""),
        "{t}"
    );
    // No path: mac_menu acts only, and says where listing went.
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit"}),
        ErrorCode::InvalidArgs,
    );
    assert!(t.contains("mac_menu needs path"), "{t}");
    assert!(t.contains("call mac_menu_list"), "{t}");
    assert!(presses(&h).is_empty(), "{:?}", presses(&h));
}

#[test]
fn mac_menu_list_shows_the_bar_and_submenus_without_pressing() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let r = call(&e, &ctx("s1"), "mac_menu_list", json!({"app": "TextEdit"}));
    assert!(!r.output.is_error, "{}", r.output.text);
    assert_eq!(
        r.output.text,
        "Menu bar of TextEdit:\n  TextEdit >\n  File >\n  Format >"
    );
    assert_eq!(r.audit.route.as_deref(), Some("ax-menu-list"));
    assert_eq!(r.audit.verdict, None);
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_menu_list",
        json!({"app": "TextEdit", "path": ["Format", "Font"]}),
    );
    assert_eq!(
        t,
        "Menu \"Format > Font\" in TextEdit:\n  Bold (Cmd+B)\n  Show Fonts (Cmd+T)"
    );
    // Neither app nor ref.
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_menu_list",
        json!({"path": "File"}),
        ErrorCode::InvalidArgs,
    );
    assert!(t.contains("mac_menu_list needs app"), "{t}");
    assert!(presses(&h).is_empty());
    assert!(h.ax.sets().is_empty());
}

#[test]
fn mac_menu_list_on_a_plain_item_shows_that_item_not_an_empty_menu() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_menu_list",
        json!({"app": "TextEdit", "path": "File > Save…"}),
    );
    assert_eq!(
        t,
        "\"File > Save…\" in TextEdit is a menu item, not a submenu:\n  Save… (Cmd+S)\nPick it with mac_menu {\"app\":\"TextEdit\",\"path\":\"File > Save…\"}."
    );
    assert!(!t.contains("no items"), "{t}");
    assert!(presses(&h).is_empty());
}

#[test]
fn mac_menu_list_says_a_submenu_that_reads_empty_may_be_built_on_open() {
    let h = H::new(&["textedit"]);
    h.ax.with_tree(|t| {
        t.add_child(
            22,
            SnapNode::new(2900, "AXMenuItem")
                .attr("AXTitle", json!("Open Recent"))
                .attr("AXEnabled", json!(true))
                .action("AXPress")
                .child(SnapNode::new(2901, "AXMenu")),
        )
        .unwrap();
    });
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_menu_list",
        json!({"app": "TextEdit", "path": "File > Open Recent"}),
    );
    assert!(
        t.starts_with("Menu \"File > Open Recent\" in TextEdit:\n"),
        "{t}"
    );
    assert!(
        t.contains("reads empty while closed: some apps build a submenu only when it opens; mac_menu with the full path to an item opens it on the way"),
        "{t}"
    );
    assert!(presses(&h).is_empty());
}

#[test]
fn mac_menu_list_in_the_background_notes_disabled_items_and_reads_through_a_disabled_level() {
    // Finder in front, TextEdit behind it: Format > Font and Bold read
    // disabled, as AppKit leaves them in an app without a key window.
    let h = H::new(&["finder", "textedit"]);
    h.ax.with_tree(|t| {
        t.set(52, "AXEnabled", json!(false));
        t.set(54, "AXEnabled", json!(false));
    });
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_menu_list",
        json!({"app": "TextEdit", "path": "Format > Font"}),
    );
    assert!(
        t.starts_with(
            "Menu \"Format > Font\" in TextEdit:\n  Bold (Cmd+B) (disabled)\n  Show Fonts (Cmd+T)\n"
        ),
        "{t}"
    );
    assert!(
        t.ends_with("Note: TextEdit is in the background; items marked disabled may be enabled with it in front, and mac_menu brings it forward for one step when allowed."),
        "{t}"
    );
    // A disabled plain item at the end of the path gets the note too.
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_menu_list",
        json!({"app": "TextEdit", "path": "File > Revert To"}),
    );
    assert!(t.contains("  Revert To (disabled)\n"), "{t}");
    assert!(t.contains("Note: TextEdit is in the background"), "{t}");
    // In front, no note.
    let h = H::new(&["textedit"]);
    h.ax.with_tree(|t| t.set(54, "AXEnabled", json!(false)));
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_menu_list",
        json!({"app": "TextEdit", "path": "Format > Font"}),
    );
    assert!(!t.contains("in the background"), "{t}");
    assert!(presses(&h).is_empty());
}

#[test]
fn list_true_on_mac_menu_still_lists_with_a_note_naming_mac_menu_list() {
    // DECISIONS 19: the alias is kept until M3; it lists exactly as
    // mac_menu_list does, presses nothing, and says where listing went.
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let new = ok(
        &e,
        &c,
        "mac_menu_list",
        json!({"app": "TextEdit", "path": "Format > Font"}),
    );
    let r = call(
        &e,
        &c,
        "mac_menu",
        json!({"app": "TextEdit", "list": true, "path": "Format > Font"}),
    );
    assert!(!r.output.is_error, "{}", r.output.text);
    assert_eq!(
        r.output.text,
        format!(
            "{new}\nNote: listing through mac_menu is deprecated and stops in M3; call mac_menu_list to see menus (it only reads)."
        )
    );
    assert_eq!(r.audit.route.as_deref(), Some("ax-menu-list"));
    assert!(presses(&h).is_empty());
}

#[test]
fn a_context_menu_of_a_ref() {
    let h = H::new(&["textedit"]);
    h.ax.with_tree(|t| t.remove(9));
    h.ax.on_perform(7, "AXShowMenu", |t| {
        if t.children(7).is_empty() {
            let m = SnapNode::new(800, "AXMenu")
                .child(
                    SnapNode::new(801, "AXMenuItem")
                        .attr("AXTitle", json!("Cut"))
                        .action("AXPress"),
                )
                .child(
                    SnapNode::new(802, "AXMenuItem")
                        .attr("AXTitle", json!("Copy"))
                        .attr("AXMenuItemCmdChar", json!("C"))
                        .action("AXPress"),
                );
            t.add_child(7, m).unwrap();
        }
    });
    h.ax.on_perform(800, "AXCancel", |t| t.remove(800));
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let area = ref_of(&a, "text area");
    let t = ok(&e, &c, "mac_menu_list", json!({"ref": area}));
    assert!(t.contains("  Cut\n  Copy (Cmd+C)"), "{t}");
    assert!(!t.contains("Note: listing through mac_menu"), "{t}");
    let t = ok(
        &e,
        &c,
        "mac_menu",
        json!({"app": "TextEdit", "ref": area, "path": "copy"}),
    );
    assert!(
        t.starts_with(&format!(
            "Picked \"Copy\" from the context menu of text area [{area}]"
        )),
        "{t}"
    );
    assert_eq!(
        presses(&h),
        vec![
            (7, "AXShowMenu".to_string()),
            (800, "AXCancel".to_string()),
            (7, "AXShowMenu".to_string()),
            (802, "AXPress".to_string())
        ]
    );

    // The old way to list a context menu (mac_menu with a ref and no path)
    // still lists it, closes it, and names mac_menu_list.
    h.ax.clear_calls();
    let t = ok(&e, &c, "mac_menu", json!({"ref": area}));
    assert!(t.contains("  Cut\n  Copy (Cmd+C)"), "{t}");
    assert!(
        t.ends_with("call mac_menu_list to see menus (it only reads)."),
        "{t}"
    );
    assert_eq!(
        presses(&h),
        vec![(7, "AXShowMenu".to_string()), (800, "AXCancel".to_string())]
    );

    // The hint after show_menu is a call that works as written: the ref
    // names its app, so app is not needed.
    let t = ok(
        &e,
        &c,
        "mac_press",
        json!({"ref": area, "action": "show_menu"}),
    );
    let hint = format!("Pick one with mac_menu {{\"ref\":\"{area}\",\"path\":\"<item>\"}}.");
    assert!(t.contains(&hint), "{t}");
    let t = ok(&e, &c, "mac_menu", json!({"ref": area, "path": "Cut"}));
    assert!(t.starts_with("Picked \"Cut\""), "{t}");

    // An app that is not the ref's own is refused, not ignored.
    h.ax.clear_calls();
    let t = fails(
        &e,
        &c,
        "mac_menu",
        json!({"app": "Finder", "ref": area, "path": "Copy"}),
        ErrorCode::InvalidArgs,
    );
    assert!(t.contains("leave app out when you pass ref"), "{t}");
    assert!(presses(&h).is_empty());

    // Neither app nor ref.
    let t = fails(
        &e,
        &c,
        "mac_menu",
        json!({"path": "File > Save"}),
        ErrorCode::InvalidArgs,
    );
    assert!(t.contains("needs app"), "{t}");
}

#[test]
fn menus_of_a_refused_app_are_refused() {
    let mut h = H::new(&["textedit"]);
    h.add_plain_app(901, "com.apple.keychainaccess", "Keychain Access", None);
    let e = h.engine();
    for (tool, args) in [
        ("mac_menu_list", json!({"app": "Keychain Access"})),
        ("mac_menu", json!({"app": "Keychain Access", "list": true})),
        (
            "mac_menu",
            json!({"app": "Keychain Access", "path": "File > New"}),
        ),
    ] {
        fails(&e, &ctx("s1"), tool, args, ErrorCode::RefusedApp);
    }
    assert!(presses(&h).is_empty());
}

#[test]
fn an_ax_error_partway_down_a_path_closes_the_menu() {
    let h = H::new(&["textedit"]);
    lazy_font_menu(&h);
    // The final press times out: the Font menu opened on the way is closed.
    h.ax.fail(FakeOp::Perform, 54, AxErr::CannotComplete);
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "Format > Font > Bold"}),
    );
    assert!(r.output.is_error, "{}", r.output.text);
    assert_eq!(
        presses(&h),
        vec![
            (52, "AXPress".to_string()),
            (54, "AXPress".to_string()),
            (52, "AXCancel".to_string())
        ]
    );
    // An error while reading the opened submenu's items closes it too.
    h.ax.clear_faults();
    h.ax.clear_calls();
    h.ax.with_tree(|t| t.remove(53));
    h.ax.fail(FakeOp::Attrs, 54, AxErr::CannotComplete);
    let r = call(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "Format > Font > Bold"}),
    );
    assert!(r.output.is_error, "{}", r.output.text);
    assert_eq!(presses(&h).last(), Some(&(52, "AXCancel".to_string())));
}
