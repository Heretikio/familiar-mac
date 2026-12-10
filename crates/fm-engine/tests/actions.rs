//! Actions and verdicts (DESIGN 6.1, 6.2, 8.1, 16 M1): press, click, set
//! value, type; Changes lines; Verified, No change and Unverifiable; the
//! frontmost and other-session notes; the M1 take-over rule; ax_timeout.

mod common;

use std::time::{Duration, Instant};

use common::*;
use fm_ax_api::AxErr;
use fm_ax_api::AxValue;
use fm_ax_api::fake::{FakeOp, FaultEffect};
use fm_ax_api::snapshot::SnapNode;
use fm_proto::errors::ErrorCode;
use fm_proto::results::VerdictCode;
use serde_json::json;

fn close_sheet_on_save(h: &H) {
    h.ax.on_perform(13, "AXPress", |t| {
        t.remove(9);
        t.set(2, "AXTitle", json!("Letter.rtf"));
    });
}

#[test]
fn press_on_save_is_verified_when_the_sheet_closes() {
    let h = H::new(&["textedit"]);
    close_sheet_on_save(&h);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    let r = call(
        &e,
        &c,
        "mac_press",
        json!({"ref": save, "action_summary": "Saves the letter"}),
    );
    let t = &r.output.text;
    let lines: Vec<&str> = t.lines().collect();
    assert_eq!(
        lines[0],
        format!("Pressed button \"Save\" [{save}] in TextEdit (w4821) by AX press.")
    );
    assert!(
        lines[1].starts_with("Changes: sheet \"Save As\" closed; window title now \"Letter.rtf\""),
        "{t}"
    );
    assert_eq!(lines[2], "Verified: the sheet is gone.");
    // The audit facts.
    assert_eq!(r.audit.route.as_deref(), Some("ax-press"));
    assert_eq!(r.audit.verdict, Some(VerdictCode::Verified));
    let target = r.audit.target.as_ref().unwrap();
    assert_eq!(target.window.as_deref(), Some("w4821"));
    assert_eq!(target.bundle_id.as_deref(), Some("com.apple.TextEdit"));
    let el = target.element.as_ref().unwrap();
    assert_eq!((el.role.as_str(), el.name.as_str()), ("button", "Save"));
    assert_eq!(el.element_ref, save);
    assert!(r.audit.changes.iter().any(|c| c.contains("closed")));
}

#[test]
fn no_change_is_reported_after_polling_on_the_clock() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let help = ref_of(&a, "button \"Help\"");
    let real = Instant::now();
    let before = h.clock.elapsed();
    let r = call(&e, &c, "mac_press", json!({"ref": help}));
    let t = &r.output.text;
    assert!(t.contains("\nChanges: none detected.\n"), "{t}");
    assert!(
        t.contains("No change detected within 1.5 s. Call mac_read to check the window"),
        "{t}"
    );
    assert_eq!(r.audit.verdict, Some(VerdictCode::NoChange));
    // 1.5 s passed on the FakeClock, not in real time.
    assert!(h.clock.elapsed() - before >= Duration::from_millis(1500));
    assert!(real.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_label_that_changes_after_a_press_is_reported() {
    // A static text's text is its name, not a shown value: the diff once
    // compared values only, so the fixture's "Change Label" press came back
    // as "No change detected" although the label read "Changed 1".
    let h = H::new(&["fixture_form"]);
    h.ax.on_perform(1035, "AXPress", |t| {
        t.set(1032, "AXValue", json!("Status: saved"));
    });
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let help = ref_of(&a, "button \"Help\"");
    let r = call(&e, &c, "mac_press", json!({"ref": help}));
    let t = &r.output.text;
    assert!(
        t.contains("\nChanges: text \"Status: ready\" now \"Status: saved\".\n"),
        "{t}"
    );
    assert!(t.contains("\nVerified: the text changed."), "{t}");
    assert_eq!(r.audit.verdict, Some(VerdictCode::Verified));
}

#[test]
fn a_press_outside_an_open_sheet_is_blocked() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let bold = ref_of(&a, "button \"Bold\"");
    let t = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": bold}),
        ErrorCode::BlockedByDialog,
    );
    let save = ref_of(&a, "button \"Save\"");
    let cancel = ref_of(&a, "button \"Cancel\"");
    assert!(
        t.contains(&format!("default button \"Save\" [{save}]")),
        "{t}"
    );
    assert!(
        t.contains(&format!("cancel button \"Cancel\" [{cancel}]")),
        "{t}"
    );
    assert!(h.ax.performs().is_empty());
}

#[test]
fn set_value_text_reads_back_verified() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let field = ref_of(&a, "text field \"Save As:\"");
    let r = call(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": field, "value": "Letter"}),
    );
    let t = &r.output.text;
    assert!(
        t.starts_with(&format!(
            "Set text field \"Save As:\" [{field}] in TextEdit (w4821) to \"Letter\" by AX value."
        )),
        "{t}"
    );
    assert!(t.contains("Changes: value now \"Letter\"."), "{t}");
    assert!(
        t.contains("Verified: the field reads back \"Letter\"."),
        "{t}"
    );
    assert_eq!(r.audit.route.as_deref(), Some("ax-set-value"));
    assert_eq!(
        h.ax.sets(),
        vec![(10, "AXValue".to_string(), AxValue::Str("Letter".into()))]
    );
}

#[test]
fn set_value_insert_and_append_use_selected_text() {
    let h = H::new(&["textedit"]);
    // AXSelectedText inserts at the caret: the hook plays the text system.
    h.ax.on_set(10, "AXSelectedText", |t, v| {
        let old = t
            .get(10, "AXValue")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let r = t
            .get(10, "AXSelectedTextRange")
            .cloned()
            .unwrap_or(json!([0, 0]));
        let at = r[0].as_u64().unwrap_or(0) as usize;
        let len = r[1].as_u64().unwrap_or(0) as usize;
        let s = v.as_str().unwrap_or("");
        let mut chars: Vec<char> = old.chars().collect();
        chars.splice(at..(at + len).min(chars.len()), s.chars());
        t.set(10, "AXValue", json!(chars.into_iter().collect::<String>()));
    });
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let field = ref_of(&a, "text field \"Save As:\"");
    let t = ok(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": field, "value": " v2", "mode": "append"}),
    );
    assert!(
        t.starts_with(&format!(
            "Appended \" v2\" to text field \"Save As:\" [{field}]"
        )),
        "{t}"
    );
    assert!(t.contains("Verified"), "{t}");
    let v = h.ax.with_tree(|tr| tr.get(10, "AXValue").cloned());
    assert_eq!(v, Some(json!("Untitled 2 v2")));
    let sets: Vec<String> = h.ax.sets().into_iter().map(|(_, a, _)| a).collect();
    assert_eq!(sets, vec!["AXSelectedTextRange", "AXSelectedText"]);
}

#[test]
fn a_field_that_ignores_writes_is_unverifiable() {
    let h = H::new(&["fixture_form"]);
    h.ax.on_set(1031, "AXValue", |_, _| {});
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let mirror = ref_of(&a, "text field \"Mirror\"");
    let r = call(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": mirror, "value": "new"}),
    );
    assert!(!r.output.is_error);
    assert!(
        r.output
            .text
            .contains("Unverifiable: the field still reads \"fixed\""),
        "{}",
        r.output.text
    );
    assert_eq!(r.audit.verdict, Some(VerdictCode::Unverifiable));
}

#[test]
fn a_field_that_reports_no_value_is_unverifiable() {
    let h = H::new(&["electron_thin"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Chatter"}));
    let msg = ref_of(&a, "text area \"Message\"");
    h.ax.on_set(4006, "AXValue", |_, _| {});
    let t = ok(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": msg, "value": "hello"}),
    );
    assert!(
        t.contains("Unverifiable: the field reports no value"),
        "{t}"
    );
}

#[test]
fn a_checkbox_already_in_the_asked_state_is_not_pressed() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let sub = ref_of(&a, "checkbox \"Subscribe\"");
    let r = call(&e, &c, "mac_set_value", json!({"ref": sub, "value": true}));
    assert!(
        r.output
            .text
            .contains("was already checked=true; nothing was pressed"),
        "{}",
        r.output.text
    );
    assert!(r.output.text.contains("Verified: it reads checked=true."));
    assert!(h.ax.performs().is_empty());
    // A switch in the other state is pressed once and read back.
    h.ax.on_perform(1021, "AXPress", |t| t.set(1021, "AXValue", json!(1)));
    let sw = ref_of(&a, "switch \"Notifications\"");
    let t = ok(&e, &c, "mac_set_value", json!({"ref": sw, "value": "on"}));
    assert!(t.contains("Verified: it reads checked=true."), "{t}");
    assert!(t.contains("checked now true"), "{t}");
    assert_eq!(h.ax.performs(), vec![(1021, "AXPress".to_string())]);
}

#[test]
fn a_pop_up_item_is_picked_and_read_back() {
    let h = H::new(&["textedit"]);
    h.ax.on_perform(16, "AXPress", |t| {
        let mut m = SnapNode::new(600, "AXMenu");
        for (k, name) in ["Documents", "Desktop", "Downloads"].iter().enumerate() {
            m = m.child(
                SnapNode::new(601 + k as u64, "AXMenuItem")
                    .attr("AXTitle", json!(name))
                    .attr("AXEnabled", json!(true))
                    .action("AXPress"),
            );
        }
        t.add_child(16, m).unwrap();
    });
    h.ax.on_perform(602, "AXPress", |t| {
        t.set(16, "AXValue", json!("Desktop"));
        t.remove(600);
    });
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let r#where = ref_of(&a, "pop up button \"Where\"");
    let r = call(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": r#where, "value": "desktop"}),
    );
    let t = &r.output.text;
    assert!(
        t.starts_with(&format!(
            "Picked \"Desktop\" in pop up button \"Where\" [{where}]"
        )),
        "{t}"
    );
    assert!(t.contains("Verified: it reads \"Desktop\"."), "{t}");
    assert_eq!(r.audit.route.as_deref(), Some("ax-pick"));
    assert_eq!(
        h.ax.performs(),
        vec![(16, "AXPress".to_string()), (602, "AXPress".to_string())]
    );
    // An item that is not there: the menu is closed again and the items listed.
    let t = fails(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": r#where, "value": "Nowhere"}),
        ErrorCode::InvalidArgs,
    );
    assert!(
        t.contains("items: \"Documents\", \"Desktop\", \"Downloads\""),
        "{t}"
    );
}

#[test]
fn a_password_field_is_refused() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let pw = ref_of(&a, "password field");
    let r = call(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": pw, "value": "secret"}),
    );
    assert!(
        r.output.text.starts_with("Error [refused_field]"),
        "{}",
        r.output.text
    );
    assert!(r.audit.password_input);
    assert!(h.ax.sets().is_empty());
    let r = call(&e, &c, "mac_type", json!({"ref": pw, "text": "secret"}));
    assert!(r.output.text.starts_with("Error [refused_field]"));
    assert!(r.audit.password_input);
    fails(
        &e,
        &c,
        "mac_get_text",
        json!({"ref": pw}),
        ErrorCode::RefusedField,
    );
    assert!(h.ax.sets().is_empty());
}

#[test]
fn type_inserts_through_selected_text() {
    let h = H::new(&["textedit"]);
    h.ax.on_set(7, "AXSelectedText", |t, v| {
        let old = t
            .get(7, "AXValue")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        t.set(
            7,
            "AXValue",
            json!(format!("{}{}", v.as_str().unwrap(), old)),
        );
    });
    // The sheet is gone, so the document is usable.
    h.ax.with_tree(|t| t.remove(9));
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let area = ref_of(&a, "text area");
    let r = call(&e, &c, "mac_type", json!({"ref": area, "text": "Hello. "}));
    let t = &r.output.text;
    assert!(
        t.starts_with(&format!(
            "Typed \"Hello. \" into text area [{area}] in TextEdit (w4821) by AX selected text."
        )),
        "{t}"
    );
    assert!(t.contains("Verified: the text is in the field."), "{t}");
    assert!(h.ax.sets().contains(&(
        7,
        "AXSelectedText".to_string(),
        AxValue::Str("Hello. ".into())
    )));
    assert!(
        h.ax.sets()
            .contains(&(7, "AXFocused".to_string(), AxValue::Bool(true)))
    );
    // Without a ref, the focused element of the session's window.
    let t = ok(&e, &c, "mac_type", json!({"text": "Hi "}));
    assert!(t.contains(&format!("into text area [{area}]")), "{t}");
}

#[test]
fn left_click_takes_the_press_path_and_right_click_shows_the_menu() {
    let h = H::new(&["textedit"]);
    close_sheet_on_save(&h);
    h.ax.on_perform(7, "AXShowMenu", |t| {
        let m = SnapNode::new(800, "AXMenu")
            .child(
                SnapNode::new(801, "AXMenuItem")
                    .attr("AXTitle", json!("Cut"))
                    .action("AXPress"),
            )
            .child(
                SnapNode::new(802, "AXMenuItem")
                    .attr("AXTitle", json!("Copy"))
                    .action("AXPress"),
            );
        t.add_child(7, m).unwrap();
    });
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    let r = call(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "ref": save}),
    );
    assert!(r.output.text.contains("by AX press."));
    assert!(r.output.text.contains("Verified: the sheet is gone."));
    assert_eq!(r.audit.route.as_deref(), Some("ax-press"));
    let area = ref_of(&a, "text area");
    let r = call(
        &e,
        &c,
        "mac_computer",
        json!({"action": "right_click", "ref": area}),
    );
    let t = &r.output.text;
    assert!(
        t.starts_with(&format!("Opened the context menu of text area [{area}]")),
        "{t}"
    );
    assert!(t.contains("Verified: a context menu opened."), "{t}");
    assert!(t.contains("Context menu items: \"Cut\", \"Copy\""), "{t}");
    assert_eq!(r.audit.route.as_deref(), Some("ax-show-menu"));
}

#[test]
fn take_over_off_in_settings_gives_no_retry_line() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let c = ctx("s1");
    let f = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "status", "app": "Familiar Fixture"}),
    );
    let status = ref_of(&f, "text \"Status: ready\"");
    // A plain text has no press action: a real click would be needed. The
    // default settings store here has take-over Never, so there is no retry
    // line to send the agent round, and the message says why.
    let t = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": status}),
        ErrorCode::NeedsTakeover,
    );
    assert!(!t.contains("Retry with take-over:"), "{t}");
    assert!(!t.contains("\"takeover\":true"), "{t}");
    assert!(t.contains("off in Familiar for Mac's settings"), "{t}");
    // takeover: true is refused by the gate, with nothing posted.
    let t2 = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": status, "takeover": true}),
        ErrorCode::NeedsTakeover,
    );
    assert!(
        t2.contains("take-over is off in Familiar for Mac's settings"),
        "{t2}"
    );
    assert!(h.platform.global_posted().is_empty());
    // Text into something that is not a text field: no value, no take-over.
    let t = fails(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": status, "value": "x"}),
        ErrorCode::NotSettable,
    );
    assert!(t.contains("use mac_press on it"), "{t}");
    let t = fails(
        &e,
        &c,
        "mac_type",
        json!({"ref": status, "text": "x"}),
        ErrorCode::NeedsTakeover,
    );
    assert!(!t.contains("Retry:"), "{t}");
    // mac_open with activate is a take-over.
    fails(
        &e,
        &c,
        "mac_open",
        json!({"app": "TextEdit", "activate": true}),
        ErrorCode::TakeoverDisabled,
    );
    assert!(h.platform.opened().is_empty());
}

#[test]
fn an_injected_cannot_complete_gives_ax_timeout() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    h.ax.fail(FakeOp::Perform, 13, AxErr::CannotComplete);
    let t = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": save}),
        ErrorCode::AxTimeout,
    );
    assert!(t.contains("Next step: the app did not answer in 2 s and the action may still happen; call mac_wait_for or read again before repeating."), "{t}");
    // A delay past the 2 s messaging timeout behaves the same, on the clock.
    h.ax.clear_faults();
    h.ax.inject(
        Some(FakeOp::Perform),
        Some(13),
        None,
        FaultEffect::Delay(Duration::from_secs(5)),
        None,
    );
    let before = h.clock.elapsed();
    fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": save}),
        ErrorCode::AxTimeout,
    );
    assert!(h.clock.elapsed() - before >= Duration::from_secs(2));
    // A read that times out on the window itself.
    h.ax.clear_faults();
    h.ax.fail(FakeOp::Attrs, 2, AxErr::CannotComplete);
    fails(
        &e,
        &c,
        "mac_read",
        json!({"window": "w4821"}),
        ErrorCode::AxTimeout,
    );
}

#[test]
fn a_target_that_activates_itself_gets_focus_given_back() {
    let h = H::new(&["finder", "textedit"]);
    h.platform.on_activate(|_| {});
    let p = h.platform.clone();
    h.ax.on_perform(13, "AXPress", move |t| {
        t.remove(9);
        p.set_frontmost(Some(812));
    });
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    let r = call(&e, &c, "mac_press", json!({"ref": save}));
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(
        t.contains("Note: TextEdit came to the front by itself during the action, so focus was given back to Finder."),
        "{t}"
    );
    assert!(!t.contains("frontmost app changed"), "{t}");
    assert_eq!(h.platform.activated(), vec![400]);
    assert_eq!(fm_ax_api::Platform::frontmost_pid(&*h.platform), Some(400));
    let a = r.audit.activation.expect("audited");
    assert_eq!(a.outcome, fm_proto::audit::ActivationOutcome::SelfActivated);
    assert!(a.returned);
    assert_eq!(a.previous.as_deref(), Some("Finder"));
}

#[test]
fn a_target_that_activates_itself_keeps_focus_while_the_user_types() {
    let h = H::new(&["finder", "textedit"]);
    h.platform.on_activate(|_| {});
    h.platform
        .set_since_user_input(Some(std::time::Duration::from_millis(200)));
    let p = h.platform.clone();
    h.ax.on_perform(13, "AXPress", move |t| {
        t.remove(9);
        p.set_frontmost(Some(812));
    });
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    let t = ok(&e, &c, "mac_press", json!({"ref": save}));
    assert!(
        t.contains("TextEdit came to the front by itself during the action; the user gave input 0.2 s ago, so focus was left on TextEdit"),
        "{t}"
    );
    assert!(h.platform.activated().is_empty());
}

#[test]
fn an_app_that_activates_itself_on_open_gets_focus_given_back() {
    let h = H::new(&["finder", "textedit"]);
    h.platform.on_activate(|_| {});
    h.platform.set_open_result(Ok(812));
    h.platform.set_open_activates(true);
    let e = h.engine();
    let r = call(&e, &ctx("s1"), "mac_open", json!({"app": "TextEdit"}));
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(
        t.starts_with("Opened TextEdit (com.apple.TextEdit) pid:812.\n"),
        "{t}"
    );
    assert!(!t.contains("in the background"), "{t}");
    assert!(
        t.contains("Note: TextEdit came to the front by itself during the action, so focus was given back to Finder."),
        "{t}"
    );
    assert_eq!(fm_ax_api::Platform::frontmost_pid(&*h.platform), Some(400));
    assert_eq!(
        r.audit.activation.map(|a| a.outcome),
        Some(fm_proto::audit::ActivationOutcome::SelfActivated)
    );
}

#[test]
fn another_app_coming_forward_is_only_noted() {
    let mut h = H::new(&["finder", "textedit"]);
    h.load("fixture_form", false);
    h.platform.on_activate(|_| {});
    let p = h.platform.clone();
    h.ax.on_perform(13, "AXPress", move |t| {
        t.remove(9);
        p.set_frontmost(Some(700));
    });
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    let t = ok(&e, &c, "mac_press", json!({"ref": save}));
    assert!(
        t.contains(
            "Note: the frontmost app changed from Finder to Familiar Fixture during the action."
        ),
        "{t}"
    );
    assert!(h.platform.activated().is_empty());
}

#[test]
fn another_sessions_action_on_the_same_app_is_noted() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let (c1, c2) = (ctx("s1"), ctx("s2"));
    let a1 = ok(&e, &c1, "mac_read", json!({"app": "Familiar Fixture"}));
    let a2 = ok(&e, &c2, "mac_read", json!({"app": "Familiar Fixture"}));
    ok(
        &e,
        &c1,
        "mac_press",
        json!({"ref": ref_of(&a1, "button \"Help\"")}),
    );
    let t = ok(
        &e,
        &c2,
        "mac_press",
        json!({"ref": ref_of(&a2, "button \"OK\"")}),
    );
    assert!(
        t.contains("Note: another agent session (s1) acted on Familiar Fixture"),
        "{t}"
    );
    // Not after 30 s.
    h.clock.advance(Duration::from_secs(31));
    let t = ok(
        &e,
        &c1,
        "mac_press",
        json!({"ref": ref_of(&a1, "button \"Help\"")}),
    );
    assert!(!t.contains("another agent session"), "{t}");
}

#[test]
fn return_modes_and_submit() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let field = ref_of(&a, "text field \"Save As:\"");
    let t = ok(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": field, "value": "A", "return": "none"}),
    );
    assert_eq!(t.lines().count(), 2, "{t}");
    assert!(!t.contains("Changes:"));
    let t = ok(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": field, "value": "B", "return": "tree", "submit": true}),
    );
    assert!(t.contains("Submitted with AX confirm."), "{t}");
    assert!(t.contains("window \"Untitled 2\" [w4821]"), "{t}");
    assert!(h.ax.performs().contains(&(10, "AXConfirm".to_string())));
}

#[test]
fn a_hosted_view_of_a_refused_app_is_refused() {
    let mut h = H::new(&["textedit"]);
    h.add_plain_app(900, "com.1password.1password", "1Password", None);
    let w = Wrap::new(&h);
    // The Save As field is really a 1Password autofill view.
    w.host(10, 900);
    let e = h.engine_over(w.clone(), H::config());
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let field = ref_of(&a, "text field \"Save As:\"");
    let r = call(&e, &c, "mac_set_value", json!({"ref": field, "value": "x"}));
    assert!(
        r.output
            .text
            .starts_with("Error [refused_app]: 1Password is on the always-refused list."),
        "{}",
        r.output.text
    );
    assert!(r.audit.refused.is_some());
    assert!(h.ax.sets().is_empty());
}

/// Plays the text system for AXSelectedText on `id`: replaces the selected
/// range, counted in UTF-16 units as NSString does.
fn text_system(h: &H, id: u64) {
    h.ax.on_set(id, "AXSelectedText", move |t, v| {
        let old = t
            .get(id, "AXValue")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let r = t
            .get(id, "AXSelectedTextRange")
            .cloned()
            .unwrap_or(json!([0, 0]));
        let mut units: Vec<u16> = old.encode_utf16().collect();
        let at = (r[0].as_u64().unwrap_or(0) as usize).min(units.len());
        let to = (at + r[1].as_u64().unwrap_or(0) as usize).min(units.len());
        units.splice(at..to, v.as_str().unwrap_or("").encode_utf16());
        t.set(id, "AXValue", json!(String::from_utf16(&units).unwrap()));
    });
}

#[test]
fn append_after_an_emoji_lands_at_the_true_end() {
    let h = H::new(&["textedit"]);
    h.ax.with_tree(|t| t.set(10, "AXValue", json!("a😀")));
    text_system(&h, 10);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let field = ref_of(&a, "text field \"Save As:\"");
    let t = ok(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": field, "value": "b", "mode": "append"}),
    );
    assert!(t.contains("Verified"), "{t}");
    let v = h.ax.with_tree(|tr| tr.get(10, "AXValue").cloned());
    assert_eq!(v, Some(json!("a😀b")));
    assert!(
        h.ax.sets()
            .contains(&(10, "AXSelectedTextRange".to_string(), AxValue::Range(3, 0)))
    );
}

#[test]
fn append_that_the_field_ignores_is_not_verified_by_old_text() {
    let h = H::new(&["textedit"]);
    h.ax.with_tree(|t| t.set(10, "AXValue", json!("100")));
    // The app takes the write and changes nothing.
    h.ax.on_set(10, "AXSelectedText", |_, _| {});
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let field = ref_of(&a, "text field \"Save As:\"");
    let t = ok(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": field, "value": "0", "mode": "append"}),
    );
    assert!(!t.contains("Verified"), "{t}");
    assert!(t.contains("Unverifiable"), "{t}");
    let t = ok(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": field, "value": "10", "mode": "insert"}),
    );
    assert!(!t.contains("Verified"), "{t}");
}

#[test]
fn typing_text_the_document_already_holds_is_not_verified_when_ignored() {
    let h = H::new(&["textedit"]);
    h.ax.with_tree(|t| {
        t.remove(9);
        t.set(7, "AXValue", json!("Hello world"));
    });
    // The app ignores the insert.
    h.ax.on_set(7, "AXSelectedText", |_, _| {});
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let area = ref_of(&a, "text area");
    let t = ok(&e, &c, "mac_type", json!({"ref": area, "text": "Hello"}));
    assert!(!t.contains("Verified"), "{t}");
    assert!(t.contains("reads the same as before"), "{t}");
    // When the insert does land, a second copy is the evidence.
    text_system(&h, 7);
    let t = ok(&e, &c, "mac_type", json!({"ref": area, "text": "Hello"}));
    assert!(t.contains("Verified: the text is in the field."), "{t}");
}

#[test]
fn a_subtree_missing_from_one_read_is_not_evidence_of_a_change() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    // The toolbar fails once, during the walk before the press, so its
    // buttons seem to appear afterwards. The press itself does nothing.
    h.ax.inject(
        Some(FakeOp::ActionNames),
        Some(3),
        None,
        FaultEffect::Error(AxErr::InvalidElement),
        Some(1),
    );
    let t = ok(&e, &c, "mac_press", json!({"ref": save}));
    assert!(!t.contains("Verified"), "{t}");
    assert!(
        t.contains("Unverifiable: the window is too large or slow"),
        "{t}"
    );
}

#[test]
fn an_ax_error_while_picking_in_a_pop_up_closes_its_menu() {
    let h = H::new(&["textedit"]);
    h.ax.on_perform(16, "AXPress", |t| {
        let m = SnapNode::new(600, "AXMenu").action("AXCancel").child(
            SnapNode::new(601, "AXMenuItem")
                .attr("AXTitle", json!("Desktop"))
                .action("AXPress"),
        );
        t.add_child(16, m).unwrap();
    });
    h.ax.on_perform(600, "AXCancel", |t| t.remove(600));
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let r#where = ref_of(&a, "pop up button \"Where\"");
    h.ax.fail(FakeOp::Perform, 601, AxErr::CannotComplete);
    fails(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": r#where, "value": "Desktop"}),
        ErrorCode::AxTimeout,
    );
    assert_eq!(
        h.ax.performs(),
        vec![
            (16, "AXPress".to_string()),
            (601, "AXPress".to_string()),
            (600, "AXCancel".to_string())
        ]
    );
}

#[test]
fn a_write_to_a_checked_field_says_so_for_the_audit() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let field = ref_of(&a, "text field \"Save As:\"");
    let r = call(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": field, "value": "Letter"}),
    );
    assert!(r.audit.text_target_checked);
    // A stale ref never reached the field.
    let r = call(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": "m99999", "value": "x"}),
    );
    assert!(!r.audit.text_target_checked);
}

#[test]
fn a_press_on_a_row_or_its_text_selects_the_row_in_the_background() {
    let h = H::new(&["finder"]);
    // As in Finder: selecting a file enables File > Rename.
    h.ax.on_set(2100, "AXSelected", |t, _| {
        t.set(2100, "AXSelected", json!(true));
        t.set(2294, "AXEnabled", json!(true));
    });
    let e = h.engine();
    let c = ctx("s1");
    fails(
        &e,
        &c,
        "mac_menu",
        json!({"app": "Finder", "path": "File > Rename"}),
        ErrorCode::MenuItemDisabled,
    );
    let f = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "letter", "app": "Finder"}),
    );
    let hit = ref_of(&f, "Letter.rtf");
    h.ax.clear_calls();
    let r = call(&e, &c, "mac_press", json!({"ref": hit}));
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(t.starts_with("Selected "), "{t}");
    assert!(t.contains("by AX selected"), "{t}");
    assert!(t.contains("Verified: the row reads selected."), "{t}");
    assert_eq!(r.audit.route.as_deref(), Some("ax-select"));
    // Nothing was pressed, confirmed or opened.
    assert!(h.ax.performs().is_empty(), "{:?}", h.ax.performs());
    // mac_set_value with true selects the same way.
    let t = ok(&e, &c, "mac_set_value", json!({"ref": hit, "value": true}));
    assert!(t.starts_with("Selected the row of"), "{t}");
    ok(
        &e,
        &c,
        "mac_menu",
        json!({"app": "Finder", "path": "File > Rename"}),
    );

    // A sidebar row is selected through its outline's AXSelectedRows.
    let a = ok(&e, &c, "mac_read", json!({"app": "Finder"}));
    let downloads = ref_of(&a, "\"Downloads\"");
    let t = ok(&e, &c, "mac_press", json!({"ref": downloads}));
    assert!(t.starts_with("Selected "), "{t}");
    assert!(
        h.ax.sets()
            .iter()
            .any(|(id, name, _)| *id == 2012 && name == "AXSelectedRows"),
        "{:?}",
        h.ax.sets()
    );
}

#[test]
fn a_press_on_a_text_field_focuses_it_and_never_confirms() {
    let h = H::new(&["finder"]);
    let e = h.engine();
    let c = ctx("s1");
    let f = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "search", "app": "Finder"}),
    );
    let field = ref_of(&f, "search field");
    let r = call(&e, &c, "mac_press", json!({"ref": field}));
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(t.starts_with("Focused "), "{t}");
    assert_eq!(r.audit.route.as_deref(), Some("ax-focus"));
    assert!(
        !h.ax.performs().iter().any(|(_, a)| a == "AXConfirm"),
        "{:?}",
        h.ax.performs()
    );
    assert!(
        h.ax.sets()
            .iter()
            .any(|(id, name, v)| *id == 2006 && name == "AXFocused" && *v == AxValue::Bool(true))
    );
    // Asked for by name, confirm still runs.
    let t = ok(
        &e,
        &c,
        "mac_press",
        json!({"ref": field, "action": "confirm"}),
    );
    assert!(t.starts_with("Confirmed "), "{t}");
}
