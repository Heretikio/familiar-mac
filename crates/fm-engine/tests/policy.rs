//! Targets, refusals and errors (DESIGN 6.4, 7, 11.3): refused apps, the
//! System Settings pane rule, trust, app resolution, the default target,
//! `mac_open`, and that every error an M1 tool returns is a catalogue error
//! with its fixed next step and that no output passes the byte cap.

mod common;

use std::collections::BTreeSet;

use common::*;
use fm_ax_api::snapshot::{SnapNode, Snapshot, SnapshotApp};
use fm_ax_api::{Platform, Rect};
use fm_proto::errors::ErrorCode;
use fm_proto::results::RESULT_BYTE_CAP;
use fm_proto::tools::ToolCall;
use serde_json::json;

#[test]
fn a_refused_bundle_id_is_refused_everywhere() {
    let mut h = H::new(&["textedit"]);
    h.add_plain_app(
        901,
        "com.apple.keychainaccess",
        "Keychain Access",
        Some(Rect::new(10.0, 10.0, 500.0, 400.0)),
    );
    let e = h.engine();
    let c = ctx("s1");
    for (tool, args) in [
        ("mac_read", json!({"app": "Keychain Access"})),
        ("mac_read", json!({"app": "com.apple.keychainaccess"})),
        ("mac_read", json!({"window": "w9010"})),
        ("mac_find", json!({"query": "password", "app": "pid:901"})),
        ("mac_get_text", json!({"app": "keychain access.app"})),
        (
            "mac_wait_for",
            json!({"app": "Keychain Access", "idle": true}),
        ),
        (
            "mac_menu",
            json!({"app": "Keychain Access", "path": "File > New"}),
        ),
        ("mac_open", json!({"app": "com.apple.keychainaccess"})),
    ] {
        let r = call(&e, &c, tool, args);
        assert!(
            r.output
                .text
                .starts_with("Error [refused_app]: Keychain Access is on the always-refused list."),
            "{tool}: {}",
            r.output.text
        );
        assert!(r.audit.refused.is_some(), "{tool}");
    }
    assert!(h.platform.opened().is_empty());
    // Listed as refused, its windows by id only (for closing, DECISIONS
    // 28): no title, nothing read.
    let t = ok(&e, &c, "mac_context", json!({}));
    assert!(
        t.contains("Keychain Access (com.apple.keychainaccess) pid:901 refused"),
        "{t}"
    );
    assert!(
        t.contains("  w9010 (refused, not read) Only mac_window close or mac_quit work on it."),
        "{t}"
    );
}

#[test]
fn helpers_of_a_refused_app_are_refused_too() {
    let mut h = H::new(&["textedit"]);
    // Its own bundle id, under the refused app's.
    h.add_plain_app(
        910,
        "com.apple.Passwords.MenuBarExtra",
        "PasswordsMenuBarExtra",
        Some(Rect::new(10.0, 10.0, 300.0, 400.0)),
    );
    // A known helper with an unrelated id.
    h.add_plain_app(
        920,
        "me.proton.pass.catalyst",
        "Proton Pass for Safari",
        Some(Rect::new(10.0, 10.0, 300.0, 400.0)),
    );
    // Anything inside a refused app's bundle on disk.
    h.add_plain_app(
        930,
        "com.example.loginitem",
        "Vault Mini",
        Some(Rect::new(10.0, 10.0, 300.0, 400.0)),
    );
    let mut mini = h
        .platform
        .running_apps()
        .into_iter()
        .find(|a| a.pid == 930)
        .unwrap();
    mini.path = Some("/Applications/Bitwarden.app/Contents/Library/LoginItems/Mini.app".into());
    h.platform.add_app(mini);
    h.platform
        .add_bundle("/Applications/Bitwarden.app", "com.bitwarden.desktop");
    let e = h.engine();
    let c = ctx("s1");
    for (pid, label) in [(910, "Passwords"), (920, "Proton Pass"), (930, "Bitwarden")] {
        for (tool, args) in [
            ("mac_read", json!({"app": format!("pid:{pid}")})),
            ("mac_read", json!({"window": format!("w{}", pid * 10)})),
            (
                "mac_find",
                json!({"query": "copy", "app": format!("pid:{pid}")}),
            ),
        ] {
            let t = fails(&e, &c, tool, args, ErrorCode::RefusedApp);
            assert!(
                t.contains(&format!("{label} is on the always-refused list")),
                "{tool} {pid}: {t}"
            );
        }
    }
    // mac_open by the path of a helper inside a refused bundle.
    h.platform.add_bundle(
        "/Applications/Bitwarden.app/Contents/Library/LoginItems/Other.app",
        "com.example.other",
    );
    let t = fails(
        &e,
        &c,
        "mac_open",
        json!({"app": "/Applications/Bitwarden.app/Contents/Library/LoginItems/Other.app"}),
        ErrorCode::RefusedApp,
    );
    assert!(t.contains("Bitwarden"), "{t}");
    assert!(h.platform.opened().is_empty());
}

#[test]
fn system_settings_in_another_language_is_refused_as_a_whole() {
    let h = H::new(&["settings_privacy"]);
    let e = h.engine();
    let c = ctx("s1");
    // A German Privacy & Security pane: no English name to match.
    h.ax.with_tree(|t| {
        t.set(3002, "AXTitle", json!("Datenschutz & Sicherheit"));
    });
    h.platform.set_settings_language(Some("de-DE"));
    for (tool, args) in [
        ("mac_read", json!({"app": "System Settings"})),
        (
            "mac_find",
            json!({"query": "access", "app": "System Settings"}),
        ),
    ] {
        let t = fails(&e, &c, tool, args, ErrorCode::RefusedApp);
        assert!(t.contains("\"de-DE\""), "{tool}: {t}");
        assert!(t.contains("English names"), "{tool}: {t}");
    }
    // In English the per-pane rule applies as before.
    h.platform.set_settings_language(Some("en-GB"));
    h.ax.with_tree(|t| {
        t.set(3030, "AXSelected", json!(false));
        t.set(3010, "AXSelected", json!(true));
        t.set(3002, "AXTitle", json!("General"));
    });
    ok(&e, &c, "mac_read", json!({"app": "System Settings"}));
}

#[test]
fn familiar_itself_is_always_refused() {
    let mut h = H::new(&["textedit"]);
    h.add_plain_app(300, "io.heretik.familiar-mac", "Familiar for Mac", None);
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_read",
        json!({"app": "Familiar for Mac"}),
        ErrorCode::RefusedApp,
    );
    assert!(t.contains("always refused to agents"), "{t}");
}

#[test]
fn the_system_settings_privacy_pane_is_refused_and_rechecked_every_call() {
    let h = H::new(&["settings_privacy"]);
    let e = h.engine();
    let c = ctx("s1");
    // On a general pane the window is usable.
    h.ax.with_tree(|t| {
        t.set(3030, "AXSelected", json!(false));
        t.set(3010, "AXSelected", json!(true));
        t.set(3002, "AXTitle", json!("General"));
    });
    let a = ok(&e, &c, "mac_read", json!({"app": "System Settings"}));
    let btn = ref_of(&a, "button \"Accessibility\"");
    // The user (or an agent) navigates to Privacy & Security.
    h.ax.with_tree(|t| {
        t.set(3010, "AXSelected", json!(false));
        t.set(3030, "AXSelected", json!(true));
    });
    let t = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": btn}),
        ErrorCode::RefusedApp,
    );
    assert!(t.contains("\"Privacy & Security\""), "{t}");
    assert!(h.ax.performs().is_empty());
    // A sub-pane title alone is enough too.
    h.ax.with_tree(|t| {
        t.set(3030, "AXSelected", json!(false));
        t.set(3002, "AXTitle", json!("Full Disk Access"));
    });
    fails(
        &e,
        &c,
        "mac_find",
        json!({"query": "access", "app": "System Settings"}),
        ErrorCode::RefusedApp,
    );
    let t = ok(&e, &c, "mac_context", json!({}));
    assert!(
        t.contains("w5001 refused: the System Settings pane \"Full Disk Access\""),
        "{t}"
    );
}

/// System Settings on General, the target of a usable read.
fn settings_on_general() -> H {
    let h = H::new(&["settings_privacy"]);
    h.ax.with_tree(|t| {
        t.set(3030, "AXSelected", json!(false));
        t.set(3010, "AXSelected", json!(true));
        t.set(3002, "AXTitle", json!("General"));
    });
    h
}

fn switch_to_privacy(t: &mut fm_ax_api::fake::FakeTree) {
    t.set(3010, "AXSelected", json!(false));
    t.set(3030, "AXSelected", json!(true));
    t.set(3002, "AXTitle", json!("Privacy & Security"));
}

#[test]
fn a_wait_stops_when_its_window_turns_into_a_refused_pane() {
    let h = settings_on_general();
    let w = Wrap::new(&h);
    let e = h.engine_over(w.clone(), H::config());
    let c = ctx("s1");
    // A parallel press (or the user) switches the pane during the wait.
    w.at(std::time::Duration::from_millis(1000), switch_to_privacy);
    let r = call(
        &e,
        &c,
        "mac_wait_for",
        json!({
            "app": "System Settings",
            "text": "Privacy",
            "element": "Accessibility",
            "title_contains": "Privacy",
            "timeout_s": 5
        }),
    );
    let t = &r.output.text;
    assert!(t.starts_with("Error [refused_app]"), "{t}");
    assert!(t.contains("\"Privacy & Security\""), "{t}");
    // Nothing of the refused pane: no hit lines, no fresh refs.
    assert!(!t.contains("[m"), "{t}");
    assert!(!t.contains("Condition met"), "{t}");
    assert!(r.audit.refused.is_some());
}

#[test]
fn an_ambiguous_ref_in_a_refused_pane_lists_no_candidates() {
    let h = settings_on_general();
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "System Settings"}));
    let btn = ref_of(&a, "button \"Accessibility\"");
    // The pane switches and its content now holds two matches.
    h.ax.with_tree(|t| {
        switch_to_privacy(t);
        t.remove(3052);
        // Far from where it was, so no candidate is "near": ambiguous.
        let mut g = SnapNode::new(3060, "AXGroup");
        for k in 0..2u64 {
            g = g.child(
                SnapNode::new(3061 + k, "AXButton")
                    .attr("AXTitle", json!("Accessibility"))
                    .action("AXPress"),
            );
        }
        t.add_child(3003, g).unwrap();
    });
    let t = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": btn}),
        ErrorCode::RefusedApp,
    );
    assert!(!t.contains("Candidates"), "{t}");
    assert!(!t.contains("[m"), "{t}");
    assert!(h.ax.performs().is_empty());
}

#[test]
fn without_trust_tools_name_the_missing_grant() {
    let h = H::new(&["textedit"]);
    h.ax.set_trusted(false);
    let e = h.engine();
    let c = ctx("s1");
    for (tool, args) in [
        ("mac_read", json!({})),
        ("mac_find", json!({"query": "x"})),
        ("mac_press", json!({"ref": "m1"})),
        ("mac_menu_list", json!({"app": "TextEdit"})),
        (
            "mac_menu",
            json!({"app": "TextEdit", "path": "File > Save"}),
        ),
        ("mac_open", json!({"app": "TextEdit"})),
    ] {
        let t = fails(&e, &c, tool, args, ErrorCode::PermissionMissing);
        assert!(t.contains("Accessibility is not granted"), "{t}");
    }
}

#[test]
fn apps_by_name_bundle_id_and_pid() {
    let mut h = H::new(&["textedit", "finder"]);
    h.add_plain_app(1201, "com.apple.Preview", "Preview", None);
    h.add_plain_app(1202, "com.apple.Preview", "Preview", None);
    let e = h.engine();
    let c = ctx("s1");
    for spec in [
        "TextEdit",
        "textedit.app",
        "  TEXTEDIT ",
        "com.apple.TextEdit",
        "pid:812",
        "/Applications/TextEdit.app",
    ] {
        let t = ok(&e, &c, "mac_read", json!({"app": spec}));
        assert!(
            t.starts_with("window \"Untitled 2\" [w4821]"),
            "{spec}: {t}"
        );
    }
    // A unique part of a name works; an ambiguous one lists the matches.
    let t = ok(&e, &c, "mac_read", json!({"app": "Find"}));
    assert!(t.contains("app=Finder"), "{t}");
    let t = fails(
        &e,
        &c,
        "mac_read",
        json!({"app": "Preview"}),
        ErrorCode::AmbiguousApp,
    );
    assert!(
        t.contains("- Preview (com.apple.Preview) pid:1201") && t.contains("pid:1202"),
        "{t}"
    );
    let t = fails(
        &e,
        &c,
        "mac_read",
        json!({"app": "Pages"}),
        ErrorCode::AppNotFound,
    );
    assert!(t.contains("Running apps: Finder, Preview, TextEdit"), "{t}");
    fails(
        &e,
        &c,
        "mac_read",
        json!({"app": "pid:4242"}),
        ErrorCode::AppNotFound,
    );
}

#[test]
fn the_default_target_is_the_last_window_else_the_frontmost_non_refused() {
    let mut h = H::new(&["finder", "textedit"]);
    // 1Password's window is in front of everything.
    h.add_plain_app(
        900,
        "com.1password.1password",
        "1Password",
        Some(Rect::new(0.0, 0.0, 300.0, 300.0)),
    );
    h.platform.set_frontmost(Some(900));
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(&e, &c, "mac_read", json!({}));
    assert!(t.starts_with("window \"Documents\" [w4001]"), "{t}");
    // Once the session used TextEdit, that window is the default.
    ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let t = ok(&e, &c, "mac_read", json!({}));
    assert!(t.starts_with("window \"Untitled 2\" [w4821]"), "{t}");
    // Another session starts from the frontmost again.
    let t = ok(&e, &ctx("s2"), "mac_read", json!({}));
    assert!(t.starts_with("window \"Documents\""), "{t}");
    // The context says which window the session uses.
    let t = ok(&e, &c, "mac_context", json!({"app": "TextEdit"}));
    assert!(t.ends_with("This session last used window \"Untitled 2\" (w4821) in TextEdit; tools without window or app use it."), "{t}");
}

#[test]
fn mac_open_launches_in_the_background_and_waits_for_a_window() {
    let h = H::new(&["finder"]);
    let e = h.engine();
    let c = ctx("s1");
    // TextEdit starts only when opened: its window shows up after 0.5 s.
    let w = Wrap::new(&h);
    let e2 = h.engine_over(w.clone(), H::config());
    let snap = snapshot("textedit");
    h.ax.load(Snapshot {
        app: snap.app.clone(),
        root: SnapNode {
            children: vec![],
            ..snap.root.clone()
        },
    })
    .unwrap();
    h.platform.add_app(fm_ax_api::fake::FakePlatform::app_for(
        &snap.app,
        start_time(812),
    ));
    let win = snap.root.children[0].clone();
    w.at(std::time::Duration::from_millis(500), move |t| {
        t.add_child(1, win).unwrap();
    });
    let mut cg = h.platform.windows();
    cg.push(fm_ax_api::CgWindow {
        id: 4821,
        pid: 812,
        bounds: Rect::new(612.0, 140.0, 900.0, 700.0),
        layer: 0,
        on_screen: true,
        order: 5,
    });
    h.platform.set_windows(cg);
    h.platform.set_open_result(Ok(812));
    let t = ok(
        &e2,
        &c,
        "mac_open",
        json!({"app": "TextEdit", "file": "~/Documents/Letter.rtf"}),
    );
    assert_eq!(
        t,
        "Opened TextEdit (com.apple.TextEdit) pid:812 in the background.\nWindows:\n  w4821 \"Untitled 2\" 900x700 focused sheet=\"Save As\""
    );
    let opened = h.platform.opened();
    assert_eq!(opened.len(), 1);
    assert!(!opened[0].activate);
    assert_eq!(opened[0].file.as_deref(), Some("~/Documents/Letter.rtf"));
    // A launch failure.
    h.platform.set_open_result(Err("no app named Pages".into()));
    let t = fails(
        &e,
        &c,
        "mac_open",
        json!({"app": "Pages"}),
        ErrorCode::AppNotFound,
    );
    assert!(
        t.contains("could not open \"Pages\": no app named Pages."),
        "{t}"
    );
}

#[test]
fn mac_open_without_a_window_says_so() {
    let mut h = H::new(&["finder"]);
    h.ax.load(Snapshot {
        app: SnapshotApp {
            pid: 1300,
            bundle_id: Some("com.example.agent".into()),
            name: "Agent".into(),
        },
        root: SnapNode::new(13_000, "AXApplication"),
    })
    .unwrap();
    h.add_plain_app(1300, "com.example.agent", "Agent", None);
    h.platform.set_open_result(Ok(1300));
    let e = h.engine();
    let before = h.clock.elapsed();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_open",
        json!({"app": "com.example.agent"}),
    );
    assert!(t.ends_with("No window appeared within 15 s; call mac_context later, or mac_menu with \"File > New\"."), "{t}");
    assert!(h.clock.elapsed() - before >= std::time::Duration::from_secs(15));
}

#[test]
fn no_output_passes_the_byte_cap() {
    // A window with 55 groups of 50 long-named buttons (under the
    // 50-children cap per container and the 3,000-element walk cap).
    let mut win = SnapNode::new(2, "AXWindow")
        .attr("AXTitle", json!("Big"))
        .attr("AXFrame", json!([0, 0, 3000, 3000]));
    let mut list = SnapNode::new(3, "AXList")
        .attr("AXDescription", json!("Items"))
        .attr("AXFrame", json!([0, 0, 3000, 3000]));
    let mut id = 10u64;
    for g in 0..55u64 {
        let mut group = SnapNode::new(id, "AXGroup")
            .attr("AXDescription", json!(format!("Group {g}")))
            .attr("AXFrame", json!([0, g * 50, 3000, 50]));
        id += 1;
        for b in 0..50u64 {
            group = group.child(
                SnapNode::new(id, "AXButton")
                    .attr(
                        "AXTitle",
                        json!(format!("Button {g}.{b} {}", "\u{3042}".repeat(30))),
                    )
                    .attr("AXFrame", json!([0, g * 50 + b, 3000, 1]))
                    .action("AXPress"),
            );
            id += 1;
        }
        list = list.child(group);
    }
    win = win.child(list);
    let snap = Snapshot {
        app: SnapshotApp {
            pid: 1400,
            bundle_id: Some("com.example.big".into()),
            name: "Big".into(),
        },
        root: SnapNode::new(1, "AXApplication").child(win),
    };
    let h = H::new(&[]);
    h.ax.load(snap.clone()).unwrap();
    h.platform.add_app(fm_ax_api::fake::FakePlatform::app_for(
        &snap.app,
        start_time(1400),
    ));
    let e = h.engine();
    let c = ctx("s1");
    for (tool, args) in [
        (
            "mac_read",
            json!({"app": "Big", "max_chars": 60000, "filter": "all"}),
        ),
        (
            "mac_read",
            json!({"app": "Big", "max_chars": 60000, "depth": 100}),
        ),
        ("mac_get_text", json!({"app": "Big", "max_chars": 60000})),
        (
            "mac_find",
            json!({"query": "button", "app": "Big", "limit": 20}),
        ),
        ("mac_context", json!({"all": true})),
    ] {
        let r = call(&e, &c, tool, args);
        assert!(
            r.output.text.len() < RESULT_BYTE_CAP,
            "{tool}: {}",
            r.output.text.len()
        );
    }
    let t = ok(
        &e,
        &c,
        "mac_read",
        json!({"app": "Big", "max_chars": 60000, "filter": "all"}),
    );
    assert!(
        t.contains("[Cut at "),
        "{}",
        t.chars().rev().take(300).collect::<String>()
    );
}

#[test]
fn every_m1_error_comes_from_the_catalogue() {
    // `call` checks each error's code and fixed next step; this test makes
    // the engine produce each code it can return and collects them.
    let mut h = H::new(&["textedit", "fixture_form"]);
    h.add_plain_app(901, "com.apple.keychainaccess", "Keychain Access", None);
    h.add_plain_app(1201, "com.apple.Preview", "Preview", None);
    h.add_plain_app(1202, "com.apple.Preview", "Preview", None);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let f = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let bold = ref_of(&a, "button \"Bold\"");
    let pw = ref_of(&f, "password field");
    let status = ref_of(
        &ok(
            &e,
            &c,
            "mac_find",
            json!({"query": "status", "app": "Familiar Fixture"}),
        ),
        "Status",
    );
    let mut seen = BTreeSet::new();
    let mut want = |tool: &str, args: serde_json::Value, code: ErrorCode| {
        fails(&e, &c, tool, args, code);
        seen.insert(code.as_str());
    };
    want(
        "mac_read",
        json!({"app": "Keychain Access"}),
        ErrorCode::RefusedApp,
    );
    want("mac_read", json!({"app": "Nope"}), ErrorCode::AppNotFound);
    want(
        "mac_read",
        json!({"app": "Preview"}),
        ErrorCode::AmbiguousApp,
    );
    want(
        "mac_read",
        json!({"window": "w1"}),
        ErrorCode::WindowNotFound,
    );
    want("mac_press", json!({"ref": "m424242"}), ErrorCode::StaleRef);
    want("mac_press", json!({"ref": "ref_3"}), ErrorCode::BrowserRef);
    want(
        "mac_press",
        json!({"ref": bold}),
        ErrorCode::BlockedByDialog,
    );
    want(
        "mac_set_value",
        json!({"ref": pw, "value": "x"}),
        ErrorCode::RefusedField,
    );
    want(
        "mac_press",
        json!({"ref": status}),
        ErrorCode::NeedsTakeover,
    );
    want(
        "mac_press",
        json!({"ref": status, "takeover": true}),
        ErrorCode::NeedsTakeover,
    );
    want(
        "mac_menu",
        json!({"app": "TextEdit", "path": "File > Revert To"}),
        ErrorCode::MenuItemDisabled,
    );
    want("mac_wait_for", json!({}), ErrorCode::InvalidArgs);
    want(
        "mac_set_value",
        json!({"ref": ref_of(&f, "checkbox \"Subscribe\""), "value": "maybe"}),
        ErrorCode::InvalidArgs,
    );
    want(
        "mac_set_value",
        json!({"ref": ref_of(&f, "radio button \"Free\""), "value": false}),
        ErrorCode::NotSettable,
    );
    h.ax.fail(
        fm_ax_api::fake::FakeOp::Perform,
        1035,
        fm_ax_api::AxErr::CannotComplete,
    );
    want(
        "mac_press",
        json!({"ref": ref_of(&f, "button \"Help\"")}),
        ErrorCode::AxTimeout,
    );
    want(
        "mac_open",
        json!({"app": "TextEdit", "activate": true}),
        ErrorCode::TakeoverDisabled,
    );
    h.ax.set_trusted(false);
    want("mac_read", json!({}), ErrorCode::PermissionMissing);
    assert_eq!(seen.len(), 15, "{seen:?}");
}

#[test]
fn a_coordinate_is_two_numbers_or_never_reaches_the_engine() {
    // M3: mac_computer takes coordinates; anything but [x, y] is refused
    // by the schema before the engine sees the call.
    ToolCall::parse(
        "mac_computer",
        json!({"action": "left_click", "coordinate": [10, 10]}),
    )
    .unwrap();
    for bad in [json!([10]), json!([1, 2, 3]), json!("10,10")] {
        let e = ToolCall::parse(
            "mac_computer",
            json!({"action": "left_click", "coordinate": bad}),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgs);
    }
}

#[test]
fn a_session_ends() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    use fm_proto::handler::EngineApi;
    e.end_session(&c.session);
    let t = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": save}),
        ErrorCode::StaleRef,
    );
    assert!(t.contains("is not a ref of this session"), "{t}");
    assert!(e.ax_trusted());
}

#[test]
fn mac_open_by_path_checks_the_bundle_before_launching() {
    let h = H::new(&["finder"]);
    let e = h.engine();
    let c = ctx("s1");
    h.platform
        .add_bundle("/System/Applications/Passwords.app", "com.apple.Passwords");
    h.platform.add_bundle(
        "/Applications/Utilities/Keychain Access.app",
        "com.apple.keychainaccess",
    );
    for app in [
        "/System/Applications/Passwords.app",
        "/Applications/Utilities/Keychain Access.app/",
    ] {
        fails(
            &e,
            &c,
            "mac_open",
            json!({"app": app, "url": "x-example://y"}),
            ErrorCode::RefusedApp,
        );
    }
    // A path that is not a readable bundle is not opened either.
    let t = fails(
        &e,
        &c,
        "mac_open",
        json!({"app": "/tmp/not-an-app"}),
        ErrorCode::AppNotFound,
    );
    assert!(t.contains("is not an app bundle"), "{t}");
    assert!(h.platform.opened().is_empty(), "nothing was launched");
}

#[test]
fn a_focused_window_missing_from_axwindows_is_still_listed() {
    // Live, AppKit left a background app's just-keyed window out of
    // AXWindows while AXFocusedWindow named it (the fixture's form).
    let h = H::new(&["fixture_form"]);
    h.ax.with_tree(|t| {
        t.set(1001, "AXWindows", json!([]));
        t.set(1001, "AXFocusedWindow", json!({ "el": 1002 }));
    });
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_context",
        json!({"app": "Familiar Fixture"}),
    );
    assert!(t.contains("\"Form\""), "{t}");
    assert!(t.contains("focused"), "{t}");
}

/// Refusals whose settings ask every time.
struct AsksEveryTime(fm_proto::policy::RefusedRules);

impl fm_proto::handler::Refusals for AsksEveryTime {
    fn check(
        &self,
        t: &fm_proto::policy::TargetIdentity,
    ) -> Option<fm_proto::policy::RefusalReason> {
        self.0.check(t)
    }
    fn approval_words(&self) -> &'static str {
        "ask every time"
    }
}

#[test]
fn mac_context_names_the_approval_mode_in_force() {
    let h = H::new(&["textedit"]);
    let c = ctx("s1");
    let t = ok(&h.engine(), &c, "mac_context", json!({}));
    assert!(t.contains("approval automatic, not paused"), "{t}");
    let e = fm_engine::Engine::with_config(
        h.ax.clone(),
        h.platform.clone(),
        h.clock.clone(),
        std::sync::Arc::new(AsksEveryTime(fm_proto::policy::RefusedRules::defaults())),
        H::config(),
    );
    let t = ok(&e, &c, "mac_context", json!({}));
    assert!(t.contains("approval ask every time, not paused"), "{t}");
    assert!(!t.contains("approval automatic"), "{t}");
}
