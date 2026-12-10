//! Element refs (DESIGN 7): stable numbers, fingerprints, the resolution
//! ladder, staleness, ambiguity, eviction and session scope.

mod common;

use common::*;
use fm_ax_api::Platform;
use fm_ax_api::snapshot::SnapNode;
use fm_engine::EngineConfig;
use fm_proto::errors::ErrorCode;
use serde_json::json;

fn numbers(text: &str) -> Vec<u64> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("[m") {
        rest = &rest[i + 2..];
        let end = rest.find(']').unwrap();
        if let Ok(n) = rest[..end].parse() {
            out.push(n);
        }
    }
    out
}

#[test]
fn the_same_element_keeps_its_ref_across_reads() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let b = ok(
        &e,
        &c,
        "mac_read",
        json!({"app": "TextEdit", "filter": "interactive"}),
    );
    assert_eq!(ref_of(&a, "button \"Save\""), ref_of(&b, "button \"Save\""));
    assert_eq!(ref_of(&a, "checkbox"), ref_of(&b, "checkbox"));
    // find hands out the same refs too.
    let f = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "save button", "app": "TextEdit"}),
    );
    assert_eq!(ref_of(&f, "button \"Save\""), ref_of(&a, "button \"Save\""));
}

#[test]
fn a_recreated_element_keeps_its_number_by_fingerprint() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    let new_id = h.ax.with_tree(|t| t.recreate(13).unwrap());
    assert_ne!(new_id, 13);
    let b = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    assert_eq!(ref_of(&b, "button \"Save\""), save);
    // And the ref acts on the new element without any note.
    let r = ok(&e, &c, "mac_press", json!({"ref": save}));
    assert!(!r.contains("found again"), "{r}");
    assert!(h.ax.performs().contains(&(new_id, "AXPress".to_string())));
}

#[test]
fn a_ref_is_found_again_by_the_ladder_after_the_window_changed() {
    let h = H::new(&["textedit", "fixture_form"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    let new_id = h.ax.with_tree(|t| t.recreate(13).unwrap());
    let r = ok(&e, &c, "mac_press", json!({"ref": save}));
    assert!(
        r.contains(&format!(
            "{save} was found again by its name and position after the window changed."
        )),
        "{r}"
    );
    assert!(h.ax.performs().contains(&(new_id, "AXPress".to_string())));

    // Step 2: a unique identifier, even when the element moved.
    let f = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let name = ref_of(&f, "text field \"Name:\"");
    h.ax.with_tree(|t| {
        let node = SnapNode::new(1999, "AXTextField")
            .attr("AXIdentifier", json!("nameField"))
            .attr("AXValue", json!(""))
            .attr("AXFrame", json!([190, 140, 300, 22]))
            .settable("AXValue");
        t.remove(1011);
        t.add_child(1002, node).unwrap();
    });
    let r = ok(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": name, "value": "Ann"}),
    );
    assert!(r.contains("found again by its identifier"), "{r}");
    assert!(r.contains("Verified"), "{r}");
}

#[test]
fn a_ref_goes_stale_after_its_window_closes() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    h.ax.with_tree(|t| t.remove(2));
    let t = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": save}),
        ErrorCode::StaleRef,
    );
    assert!(t.starts_with(&format!(
        "Error [stale_ref]: {save} no longer matches an element: its window closed."
    )));
    // The tombstone keeps saying why.
    let t = fails(
        &e,
        &c,
        "mac_read",
        json!({"ref_id": save}),
        ErrorCode::StaleRef,
    );
    assert!(t.contains("its window closed"), "{t}");
}

#[test]
fn an_element_gone_from_its_window_is_stale() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let bold = ref_of(&a, "button \"Bold\"");
    h.ax.with_tree(|t| t.remove(4));
    let t = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": bold}),
        ErrorCode::StaleRef,
    );
    assert!(
        t.contains("button \"Bold\" is no longer in window \"Untitled 2\""),
        "{t}"
    );
}

#[test]
fn an_ambiguous_match_returns_three_fresh_refs() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    h.ax.with_tree(|t| {
        t.remove(13);
        let mut g = SnapNode::new(700, "AXGroup").attr("AXFrame", json!([700, 300, 400, 100]));
        for k in 0..4u64 {
            g = g.child(
                SnapNode::new(701 + k, "AXButton")
                    .attr("AXTitle", json!("Save"))
                    .attr("AXFrame", json!([710 + 90 * k as i64, 310, 80, 24]))
                    .action("AXPress"),
            );
        }
        t.add_child(9, g).unwrap();
    });
    let t = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": save}),
        ErrorCode::AmbiguousRef,
    );
    let cands: Vec<&str> = t.lines().filter(|l| l.starts_with("[m")).collect();
    assert_eq!(cands.len(), 3, "{t}");
    for l in &cands {
        assert!(l.contains("button \"Save\" at ("), "{l}");
        assert!(!l.starts_with(&format!("[{save}]")), "{l}");
    }
    // Nothing was pressed: never act on a guess.
    assert!(h.ax.performs().is_empty());
    // The fresh refs work.
    let fresh = &cands[0][1..cands[0].find(']').unwrap()];
    ok(&e, &c, "mac_press", json!({"ref": fresh}));
}

#[test]
fn numbers_are_never_reused() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let max = numbers(&a).into_iter().max().unwrap();
    // The window closes and a new one with the same content opens.
    let snap = snapshot("textedit");
    let mut win = snap.root.children[0].clone();
    fn renumber(n: &mut SnapNode, add: u64) {
        n.id += add;
        for v in n.attrs.values_mut() {
            if let Some(id) = v.get("el").and_then(|x| x.as_u64()) {
                *v = json!({"el": id + add});
            }
        }
        for c in n.children.iter_mut() {
            renumber(c, add);
        }
    }
    renumber(&mut win, 10_000);
    h.ax.with_tree(|t| {
        t.remove(2);
        t.add_child(1, win).unwrap();
    });
    let b = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let nb = numbers(&b);
    assert!(!nb.is_empty());
    assert!(nb.iter().all(|n| *n > max), "{a}\n{b}");
}

#[test]
fn eviction_at_the_cap_drops_the_oldest_window_first() {
    let h = H::new(&["finder"]);
    let cfg = EngineConfig {
        ref_cap: 15,
        ..H::config()
    };
    let e = h.engine_with(cfg);
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"window": "w4001"}));
    let back = ref_of(&a, "button \"Back\"");
    let b = ok(&e, &c, "mac_read", json!({"window": "w4002"}));
    let installer = ref_of(&b, "Installer.dmg");
    let t = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": back}),
        ErrorCode::StaleRef,
    );
    assert!(
        t.contains("a session keeps at most 15 refs and the oldest windows go first"),
        "{t}"
    );
    // The newer window's refs are kept.
    ok(&e, &c, "mac_read", json!({"ref_id": installer}));
}

#[test]
fn another_sessions_ref_is_stale() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let a = ok(&e, &ctx("s1"), "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    let t = fails(
        &e,
        &ctx("s2"),
        "mac_press",
        json!({"ref": save}),
        ErrorCode::StaleRef,
    );
    assert!(t.contains("belongs to another agent session"), "{t}");
    assert!(h.ax.performs().is_empty());
    // A number never given out says so.
    let t = fails(
        &e,
        &ctx("s2"),
        "mac_press",
        json!({"ref": "m99999"}),
        ErrorCode::StaleRef,
    );
    assert!(t.contains("was never given out"), "{t}");
}

#[test]
fn a_reused_pid_with_another_start_time_is_stale() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    let mut app = h
        .platform
        .running_apps()
        .into_iter()
        .find(|a| a.pid == 812)
        .unwrap();
    app.start_time += 1;
    h.platform.add_app(app);
    let t = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": save}),
        ErrorCode::StaleRef,
    );
    assert!(t.contains("pid 812 now belongs to another process"), "{t}");
    assert!(h.ax.performs().is_empty());
}

#[test]
fn a_browser_ref_gets_browser_ref() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    for (tool, args) in [
        ("mac_press", json!({"ref": "ref_7"})),
        ("mac_read", json!({"ref_id": "ref_7"})),
        ("mac_get_text", json!({"ref": "ref_7"})),
        ("mac_set_value", json!({"ref": "ref_7", "value": "x"})),
        ("mac_wait_for", json!({"ref_gone": "ref_7"})),
        ("mac_read", json!({"window": "ref_7"})),
    ] {
        let t = fails(&e, &c, tool, args, ErrorCode::BrowserRef);
        assert!(t.contains("ref_7 is a browser ref"), "{t}");
    }
}

#[test]
fn refs_from_before_a_restart_are_stale_and_never_handed_out_again() {
    let dir = std::env::temp_dir().join(format!("fm-engine-refs-restart-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg = EngineConfig {
        ref_file: Some(dir.join("ref-counter")),
        ..H::config()
    };
    let h = H::new(&["textedit"]);
    // The first run: the agent keeps the Save button's ref.
    let first = h.engine_with(cfg.clone());
    let c = ctx("same-session");
    let a = ok(&first, &c, "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    let max = numbers(&a).into_iter().max().unwrap();
    drop(first);
    // The app restarts with the same session id and the agent reads again.
    let second = h.engine_with(cfg);
    let b = ok(&second, &c, "mac_read", json!({"app": "TextEdit"}));
    let nb = numbers(&b);
    assert!(!nb.is_empty());
    assert!(nb.iter().all(|n| *n > max), "{a}\n{b}");
    // The old number does not name whatever the new read returned.
    let t = fails(
        &second,
        &c,
        "mac_press",
        json!({"ref": save}),
        ErrorCode::StaleRef,
    );
    assert!(t.contains("from before Familiar for Mac restarted"), "{t}");
    assert!(h.ax.performs().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_cut_walk_never_finds_a_ref_again_by_name() {
    let h = H::new(&["textedit"]);
    // The walk stops after six elements: the window, two buttons, the
    // toolbar, Bold and Font. A second "Bold" past the cut could match too.
    let cfg = EngineConfig {
        max_raw: 6,
        ..H::config()
    };
    let e = h.engine_with(cfg);
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let bold = ref_of(&a, "button \"Bold\"");
    // The app rebuilds the button: same role and name, new handle.
    h.ax.with_tree(|t| t.recreate(4).unwrap());
    let t = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": bold}),
        ErrorCode::StaleRef,
    );
    assert!(t.contains("too large to read in full"), "{t}");
    assert!(h.ax.performs().is_empty());
}
