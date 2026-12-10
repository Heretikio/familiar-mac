//! `mac_find` scoring and the relaxed pass; `mac_get_text` reading order
//! with password fields skipped; read options and walk limits.

mod common;

use common::*;
use fm_engine::EngineConfig;
use fm_proto::errors::ErrorCode;
use serde_json::json;

#[test]
fn find_scores_every_word_and_names_the_ancestor() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "save button", "app": "TextEdit"}),
    );
    let lines: Vec<&str> = t.lines().collect();
    // Cancel and the Where pop-up match too, by their role and the sheet's
    // name; the button named Save ranks first.
    assert_eq!(lines[0], "Found 3 elements matching \"save button\":");
    assert!(
        lines[1].ends_with("button \"Save\" in sheet \"Save As\" at (528, 292)"),
        "{t}"
    );
    assert!(
        lines[2..].iter().any(|l| l.contains("button \"Cancel\"")),
        "{t}"
    );
    // "save" alone: the exact name first, then the field named "Save As:".
    let t = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "save", "app": "TextEdit"}),
    );
    let lines: Vec<&str> = t.lines().collect();
    assert!(lines[1].contains("button \"Save\""), "{t}");
    assert!(lines[2].contains("text field \"Save As:\""), "{t}");
    // A role filter.
    let t = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "save", "role": "text field", "app": "TextEdit"}),
    );
    assert_eq!(t.lines().count(), 2, "{t}");
    // The forms models write for a role all work.
    for role in ["AXButton", "Button", "button"] {
        let t = ok(
            &e,
            &c,
            "mac_find",
            json!({"query": "save", "role": role, "app": "TextEdit"}),
        );
        assert!(t.contains("button \"Save\""), "{role}: {t}");
    }
    for role in ["popup", "AXPopUpButton", "pop up button", "pop_up_button"] {
        let t = ok(
            &e,
            &c,
            "mac_find",
            json!({"query": "helvetica", "role": role, "app": "TextEdit"}),
        );
        assert!(t.contains("pop up button \"Font\""), "{role}: {t}");
    }
    // When the role filter is what leaves nothing, the result says so.
    let t = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "save", "role": "slider", "app": "TextEdit"}),
    );
    assert!(
        t.starts_with("Found 0 elements matching \"save\" with role \"slider\""),
        "{t}"
    );
    assert!(t.contains("without the role filter"), "{t}");
    assert!(t.contains("button"), "{t}");
    // A value matches too.
    let t = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "helvetica", "app": "TextEdit"}),
    );
    assert!(t.contains("pop up button \"Font\""), "{t}");
    // limit.
    let t = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "button", "app": "TextEdit", "limit": 2}),
    );
    assert!(t.contains("\nShowing 2 of "), "{t}");
}

#[test]
fn find_labels_a_relaxed_pass() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "save buton", "app": "TextEdit"}),
    );
    assert!(
        t.starts_with("No element matches every word of \"save buton\"; closest matches (relaxed pass, not every word matched):"),
        "{t}"
    );
    assert!(t.lines().nth(1).unwrap().contains("button \"Save\""), "{t}");
    let t = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "xylophone", "app": "TextEdit"}),
    );
    assert!(
        t.starts_with("Found 0 elements matching \"xylophone\" in window \"Untitled 2\" (w4821)."),
        "{t}"
    );
}

#[test]
fn find_never_matches_a_password_value() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_find",
        json!({"query": "hunter2", "app": "Familiar Fixture"}),
    );
    assert!(t.starts_with("Found 0 elements"), "{t}");
}

#[test]
fn get_text_in_reading_order_without_password_fields() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(&e, &c, "mac_get_text", json!({"app": "Familiar Fixture"}));
    assert_eq!(
        t,
        "Text of window \"Form\" (w7001) in Familiar Fixture:\nName:\nLine one\nLine two\nBlue\nfixed\nStatus: ready"
    );
    assert!(!t.contains("hunter2"));
    // Reading order follows position, not the app's child order.
    h.ax.with_tree(|tr| {
        tr.set(1032, "AXFrame", json!([120, 105, 200, 20]));
    });
    let t = ok(&e, &c, "mac_get_text", json!({"app": "Familiar Fixture"}));
    assert!(t.lines().nth(1) == Some("Status: ready"), "{t}");
}

#[test]
fn get_text_of_one_element() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let area = ref_of(&a, "text area");
    let t = ok(
        &e,
        &c,
        "mac_get_text",
        json!({"ref": area, "max_chars": 200}),
    );
    assert!(
        t.starts_with(&format!(
            "Text of text area [{area}] in TextEdit (w4821):\nDear Sam,"
        )),
        "{t}"
    );
    assert!(
        t.ends_with("raise max_chars, read one part with ref, or use mac_find.]"),
        "{t}"
    );
}

#[test]
fn read_options() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let c = ctx("s1");
    // interactive drops plain text.
    let t = ok(
        &e,
        &c,
        "mac_read",
        json!({"app": "Familiar Fixture", "filter": "interactive"}),
    );
    assert!(!t.contains("text \"Status: ready\""), "{t}");
    // all keeps zero-size and off-window elements and groups.
    let t = ok(
        &e,
        &c,
        "mac_read",
        json!({"app": "Familiar Fixture", "filter": "all"}),
    );
    assert!(t.contains("button \"Way off\""), "{t}");
    assert!(t.contains("text \"Name:\""), "{t}");
    // visible_only false keeps the off-window button, marked.
    let t = ok(
        &e,
        &c,
        "mac_read",
        json!({"app": "Familiar Fixture", "visible_only": false}),
    );
    assert!(t.contains("button \"Way off\""), "{t}");
    assert!(t.contains("offscreen"), "{t}");
    // frames in window points.
    let t = ok(
        &e,
        &c,
        "mac_read",
        json!({"app": "Familiar Fixture", "frames": true}),
    );
    assert!(
        t.contains("button \"OK\" ") && t.contains("frame=(480, 480) 80x24"),
        "{t}"
    );
    // depth after shaping, with the note; the focused field stays listed.
    let t = ok(
        &e,
        &c,
        "mac_read",
        json!({"app": "Familiar Fixture", "depth": 1}),
    );
    assert!(!t.contains("radio button \"Free\""), "{t}");
    assert!(t.contains("Branches below depth 1 were cut"), "{t}");
    // full_values lifts the 80-character cut.
    let h2 = H::new(&["textedit"]);
    let e2 = h2.engine();
    let t = ok(
        &e2,
        &c,
        "mac_read",
        json!({"app": "TextEdit", "full_values": true}),
    );
    assert!(!t.contains("(1,204 chars)"), "{t}");
    // ref_id reads one part.
    let a = ok(&e2, &c, "mac_read", json!({"app": "TextEdit"}));
    let sheet = ref_of(&a, "sheet \"Save As\"");
    let t = ok(&e2, &c, "mac_read", json!({"ref_id": sheet}));
    assert!(
        t.starts_with(&format!("sheet \"Save As\" [{sheet}]")),
        "{t}"
    );
    assert!(!t.contains("Bold"), "{t}");
    // max_chars cuts at a line with a note.
    let t = ok(
        &e2,
        &c,
        "mac_read",
        json!({"app": "TextEdit", "max_chars": 150}),
    );
    assert!(t.contains("[Cut at max_chars 150"), "{t}");
}

#[test]
fn a_walk_stops_at_the_element_cap_with_a_note() {
    let h = H::new(&["finder"]);
    let e = h.engine_with(EngineConfig {
        max_raw: 10,
        ..H::config()
    });
    let t = ok(&e, &ctx("s1"), "mac_read", json!({"app": "Finder"}));
    assert!(
        t.ends_with(
            "Stopped reading after 10 elements; read one part with ref_id or use mac_find."
        ),
        "{t}"
    );
}

#[test]
fn a_walk_stops_at_the_time_budget_with_a_note() {
    use fm_ax_api::fake::{FakeOp, FaultEffect};
    let h = H::new(&["finder"]);
    let e = h.engine();
    // Each element takes 400 ms on the clock: the 3 s budget ends the walk.
    h.ax.inject(
        Some(FakeOp::ActionNames),
        None,
        None,
        FaultEffect::Delay(std::time::Duration::from_millis(400)),
        None,
    );
    let t = ok(&e, &ctx("s1"), "mac_read", json!({"window": "w4001"}));
    assert!(
        t.ends_with("Stopped reading after 3 s; read one part with ref_id or use mac_find."),
        "{t}"
    );
}

#[test]
fn reading_a_window_that_is_not_there() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_read",
        json!({"window": "w999"}),
        ErrorCode::WindowNotFound,
    );
    assert!(t.contains("w999 is not an open window."), "{t}");
    fails(
        &e,
        &ctx("s1"),
        "mac_read",
        json!({"window": "x9"}),
        ErrorCode::InvalidArgs,
    );
}
