//! Given only `app`, `mac_find` and `mac_read` look at one window. When it
//! has nothing for the call, the result names the app's other windows that
//! do, with the exact next call, and never returns their contents or refs.
//! Also: a refusal says whether it is app-wide or one System Settings pane.

mod common;

use common::*;
use fm_ax_api::snapshot::{SnapNode, Snapshot, SnapshotApp};
use fm_ax_api::{CgWindow, Platform, Rect};
use fm_proto::errors::ErrorCode;
use serde_json::json;

/// Loads a hand-made app whose windows each get a CG window `pid*10 + k`.
fn load(h: &H, app: SnapshotApp, windows: Vec<SnapNode>) {
    let pid = app.pid;
    let mut root = SnapNode::new(pid as u64 * 1_000, "AXApplication");
    let mut cgs = h.platform.windows();
    for (k, w) in windows.into_iter().enumerate() {
        let f: Rect = serde_json::from_value(w.attrs["AXFrame"].clone()).unwrap();
        cgs.push(CgWindow {
            id: pid as u32 * 10 + k as u32,
            pid,
            bounds: f,
            layer: 0,
            on_screen: true,
            order: 100 + k as u32,
        });
        root = root.child(w);
    }
    let mut ra = fm_ax_api::fake::FakePlatform::app_for(&app, start_time(pid));
    ra.frontmost = false;
    h.ax.load(Snapshot { app, root }).unwrap();
    h.platform.add_app(ra);
    h.platform.set_windows(cgs);
}

/// A window with one button per name, offset so no two windows share bounds.
fn window(id: u64, title: &str, k: u64, buttons: &[&str]) -> SnapNode {
    let mut w = SnapNode::new(id, "AXWindow")
        .attr("AXTitle", json!(title))
        .attr("AXFrame", json!([10 * k, 10 * k, 600, 400]));
    for (i, b) in buttons.iter().enumerate() {
        w = w.child(
            SnapNode::new(id + 1 + i as u64, "AXButton")
                .attr("AXTitle", json!(b))
                .attr(
                    "AXFrame",
                    json!([10 * k + 20, 10 * k + 40 + 30 * i as u64, 80, 24]),
                )
                .action("AXPress"),
        );
    }
    w
}

#[test]
fn find_given_only_app_names_the_other_window_that_matches() {
    let h = H::new(&["finder"]);
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "Installer", "app": "Finder"}),
    );
    assert!(
        t.starts_with("Found 0 elements matching \"Installer\" in window \"Documents\" (w4001).\n"),
        "{t}"
    );
    assert!(
        t.contains(
            "Other windows of Finder have matches (given only app, mac_find searches one window):"
        ),
        "{t}"
    );
    assert!(
        t.contains("- window \"Downloads\" (w4002): 1 match, first "),
        "{t}"
    );
    assert!(t.contains("Installer.dmg"), "{t}");
    assert!(
        t.ends_with("Next call: mac_find {\"query\":\"Installer\",\"window\":\"w4002\"}"),
        "{t}"
    );
    // Nothing from the other window is handed out: no refs, no search
    // everywhere by default.
    assert!(!t.contains("[m"), "{t}");
    assert!(!t.contains("Call mac_read"), "{t}");
    // The next call, as given, finds it with a ref.
    let t = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "Installer", "window": "w4002"}),
    );
    assert!(
        t.starts_with("Found 1 element matching \"Installer\":"),
        "{t}"
    );
    assert!(t.contains("[m"), "{t}");
}

#[test]
fn find_with_a_window_or_a_hit_does_not_look_elsewhere() {
    let h = H::new(&["finder"]);
    let e = h.engine();
    let c = ctx("s1");
    // A window named: only that window, as before.
    let t = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "Installer", "window": "w4001"}),
    );
    assert_eq!(
        t,
        "Found 0 elements matching \"Installer\" in window \"Documents\" (w4001). Call mac_read to see what is there."
    );
    // No target at all (the session's window): as before.
    let t = ok(&e, &c, "mac_find", json!({"query": "Installer"}));
    assert!(!t.contains("Other windows"), "{t}");
    assert!(!t.contains("Next call"), "{t}");
    // A match in the window searched: nothing about the others.
    let t = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "Letter", "app": "Finder"}),
    );
    assert!(t.starts_with("Found 1 element matching \"Letter\":"), "{t}");
    assert!(!t.contains("Other windows"), "{t}");
}

#[test]
fn find_says_when_no_other_window_matches_either() {
    let h = H::new(&["finder"]);
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_find",
        json!({"query": "Nonexistent thing", "app": "Finder"}),
    );
    assert!(t.contains("Call mac_read to see what is there."), "{t}");
    assert!(
        t.contains("No other window of Finder matches every word either (1 window looked at)."),
        "{t}"
    );
    assert!(!t.contains("Next call"), "{t}");
}

#[test]
fn an_app_with_one_window_gets_the_old_answer() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_find",
        json!({"query": "Nonexistent", "app": "TextEdit"}),
    );
    assert!(t.ends_with("Call mac_read to see what is there."), "{t}");
}

#[test]
fn the_role_filter_carries_into_the_next_call_and_the_search() {
    let h = H::new(&["textedit"]);
    load(
        &h,
        SnapshotApp {
            pid: 1500,
            bundle_id: Some("com.example.mail".into()),
            name: "Mailer".into(),
        },
        vec![
            window(150_100, "Inbox", 1, &["Reply"]).attr("AXMain", json!(true)),
            window(150_200, "Draft", 2, &["Send"]),
            window(150_300, "Outbox", 3, &[]),
        ],
    );
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "Send", "app": "Mailer", "role": "button"}),
    );
    assert!(
        t.contains("- window \"Draft\" (w15001): 1 match, first button \"Send\""),
        "{t}"
    );
    assert!(!t.contains("Outbox"), "{t}");
    assert!(
        t.ends_with(
            "Next call: mac_find {\"query\":\"Send\",\"role\":\"button\",\"window\":\"w15001\"}"
        ),
        "{t}"
    );
    // A role that matches nothing anywhere: no window is named.
    let t = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "Send", "app": "Mailer", "role": "checkbox"}),
    );
    assert!(!t.contains("Next call"), "{t}");
    assert!(
        t.contains("No other window of Mailer matches every word either"),
        "{t}"
    );
}

#[test]
fn the_look_at_other_windows_is_bounded() {
    let h = H::new(&["textedit"]);
    let mut wins = vec![window(160_000, "Main", 0, &["Home"]).attr("AXMain", json!(true))];
    for k in 1..=8u64 {
        // Only the last window has the match: it is past the limit.
        let b: &[&str] = if k == 8 { &["Target"] } else { &["Other"] };
        wins.push(window(160_000 + k * 100, &format!("W{k}"), k, b));
    }
    load(
        &h,
        SnapshotApp {
            pid: 1600,
            bundle_id: Some("com.example.many".into()),
            name: "Many".into(),
        },
        wins,
    );
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_find",
        json!({"query": "Target", "app": "Many"}),
    );
    assert!(
        t.contains(
            "No other window of Many matches every word either (5 windows looked at, 3 not)."
        ),
        "{t}"
    );
    assert!(!t.contains("W8"), "{t}");
}

#[test]
fn a_refused_pane_window_is_never_named() {
    let h = H::new(&["textedit"]);
    load(
        &h,
        SnapshotApp {
            pid: 1700,
            bundle_id: Some("com.apple.systempreferences".into()),
            name: "System Settings".into(),
        },
        vec![
            window(170_100, "General", 1, &["About"]).attr("AXMain", json!(true)),
            window(170_200, "Privacy & Security", 2, &["FileVault"]),
        ],
    );
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_find",
        json!({"query": "FileVault", "app": "System Settings"}),
    );
    assert!(!t.contains("Privacy"), "{t}");
    assert!(!t.contains("w17001"), "{t}");
    assert!(!t.contains("Next call"), "{t}");
    // With the pane rule cleared, the same window is named: the refusal
    // is what kept it out.
    let open = fm_engine::Engine::with_config(
        h.ax.clone(),
        h.platform.clone(),
        h.clock.clone(),
        std::sync::Arc::new(fm_proto::policy::RefusedRules::cleared()),
        H::config(),
    );
    let t = ok(
        &open,
        &ctx("s2"),
        "mac_find",
        json!({"query": "FileVault", "app": "System Settings"}),
    );
    assert!(t.contains("\"Privacy & Security\" (w17001)"), "{t}");
}

#[test]
fn read_of_a_thin_window_names_the_fuller_one() {
    let h = H::new(&["finder"]);
    // The window mac_read picks shows almost nothing.
    h.ax.with_tree(|t| {
        for k in t.children(2002) {
            t.remove(k);
        }
    });
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(&e, &c, "mac_read", json!({"app": "Finder"}));
    assert!(t.contains("tree=thin"), "{t}");
    assert!(
        t.contains("Other windows of Finder show more (given only app, mac_read reads one window):\n- window \"Downloads\" (w4002): "),
        "{t}"
    );
    assert!(
        t.ends_with("Next call: mac_read {\"window\":\"w4002\"}"),
        "{t}"
    );
    // Nothing from the other window is shown.
    assert!(!t.contains("Installer.dmg"), "{t}");
    // Naming the window: no hint.
    let t = ok(&e, &c, "mac_read", json!({"window": "w4001"}));
    assert!(!t.contains("Other windows"), "{t}");
    // A full window: no hint.
    let t = ok(&e, &c, "mac_read", json!({"window": "w4002"}));
    assert!(!t.contains("Other windows"), "{t}");
}

#[test]
fn read_of_a_full_window_looks_nowhere_else() {
    let h = H::new(&["finder"]);
    let e = h.engine();
    let t = ok(&e, &ctx("s1"), "mac_read", json!({"app": "Finder"}));
    assert!(!t.contains("Other windows"), "{t}");
    assert!(!t.contains("Downloads\" (w4002)"), "{t}");
}

#[test]
fn a_refusal_says_app_wide_or_pane() {
    let mut h = H::new(&["settings_privacy"]);
    h.add_plain_app(
        901,
        "com.apple.keychainaccess",
        "Keychain Access",
        Some(Rect::new(10.0, 10.0, 500.0, 400.0)),
    );
    let e = h.engine();
    let c = ctx("s1");
    let t = fails(
        &e,
        &c,
        "mac_find",
        json!({"query": "x", "app": "Keychain Access"}),
        ErrorCode::RefusedApp,
    );
    assert!(t.contains("The whole app is refused, every window."), "{t}");
    assert!(!t.contains("pane"), "{t}");
    for (tool, args) in [
        ("mac_read", json!({"app": "System Settings"})),
        ("mac_find", json!({"query": "x", "app": "System Settings"})),
    ] {
        let t = fails(&e, &c, tool, args, ErrorCode::RefusedApp);
        assert!(
            t.contains("Only that pane is refused, not System Settings as a whole"),
            "{tool}: {t}"
        );
        assert!(
            t.contains("ask the user to switch it to another pane (for example General)"),
            "{tool}: {t}"
        );
        assert!(!t.contains("whole app is refused"), "{tool}: {t}");
    }
    assert!(h.ax.performs().is_empty());
}
