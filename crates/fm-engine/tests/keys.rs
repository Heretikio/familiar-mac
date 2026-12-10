//! Key events in the background (DESIGN 6.2, 8.1, 16 M2): `mac_key`,
//! `mac_type` with method keys and auto, and the key fallback of
//! `mac_set_value`. FakePlatform records every post; its `on_post` hook plays
//! the app reacting to the keys. Nothing posts a real event.

mod common;

use common::*;
use fm_ax_api::input::{KeyEvent, Modifiers};
use fm_proto::errors::ErrorCode;
use fm_proto::results::VerdictCode;
use serde_json::json;

const TEXTEDIT: i32 = 812;
const FIXTURE: i32 = 700;

fn cmd() -> Modifiers {
    Modifiers {
        cmd: true,
        ..Modifiers::default()
    }
}

fn key(code: u16, down: bool, mods: Modifiers) -> KeyEvent {
    KeyEvent::Key { code, down, mods }
}

/// TextEdit without its Save As sheet, and the fixture behind it.
fn textedit() -> H {
    let h = H::new(&["textedit", "fixture_form"]);
    h.ax.with_tree(|t| t.remove(9));
    h
}

/// Every text posted, joined.
fn typed(h: &H) -> String {
    h.platform
        .posted()
        .iter()
        .flat_map(|(_, ev)| ev.iter())
        .filter_map(|e| match e {
            KeyEvent::Text(s) => Some(s.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn cmd_s_goes_to_the_target_pid_only_and_is_verified_by_its_effect() {
    let h = textedit();
    let ax = h.ax.clone();
    h.platform.on_post(move |_, _| {
        ax.with_tree(|t| t.set(2, "AXTitle", json!("Letter.rtf")));
    });
    let e = h.engine();
    let c = ctx("s1");
    let r = call(
        &e,
        &c,
        "mac_key",
        json!({"text": "cmd+s", "app": "TextEdit"}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(t.starts_with("Pressed \"cmd+s\" in text area [m"), "{t}");
    assert!(
        t.contains("in TextEdit (w4821) by key events sent to TextEdit alone."),
        "{t}"
    );
    assert!(t.contains("Verified"), "{t}");
    assert_eq!(
        h.platform.posted(),
        vec![(
            TEXTEDIT,
            vec![key(0x01, true, cmd()), key(0x01, false, cmd())]
        )]
    );
    assert_eq!(r.audit.route.as_deref(), Some("key-events"));
    assert_eq!(r.audit.verdict, Some(VerdictCode::Verified));
    assert!(r.audit.text_target_checked);
    // The menu has the same shortcut: the result says so.
    assert!(
        t.contains(
            "This is the shortcut of mac_menu path \"File > Save…\"; mac_menu is more reliable."
        ),
        "{t}"
    );
    // Nothing was pressed in the menu: it was only read.
    assert!(h.ax.performs().is_empty());
}

#[test]
fn keys_that_change_nothing_visible_are_no_change_not_a_failure() {
    let h = textedit();
    h.platform.set_post_result(Ok(()));
    let e = h.engine();
    let c = ctx("s1");
    let r = call(
        &e,
        &c,
        "mac_key",
        json!({"text": "shift+cmd+s", "app": "TextEdit"}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(t.contains("No change detected within 1.5 s."), "{t}");
    assert!(
        t.contains("TextEdit may take keys only while it is frontmost"),
        "{t}"
    );
    assert!(t.contains("mac_menu path \"File > Duplicate\""), "{t}");
    assert_eq!(r.audit.verdict, Some(VerdictCode::NoChange));
    assert_eq!(h.platform.posted().len(), 1);
    // No menu item has this one: no hint.
    let t = ok(
        &e,
        &c,
        "mac_key",
        json!({"text": "Down Down Return", "app": "TextEdit"}),
    );
    assert!(!t.contains("mac_menu path"), "{t}");
    assert!(t.contains("No change detected"), "{t}");
    // One post per key that may move focus, the guards read before each.
    let posted = h.platform.posted();
    assert_eq!(posted.len(), 4);
    assert_eq!(posted[1..].iter().map(|(_, ev)| ev.len()).sum::<usize>(), 6);
}

#[test]
fn text_keys_a_text_field_ignores_need_takeover_without_a_retry_line() {
    let h = textedit();
    h.platform.set_post_result(Ok(()));
    let e = h.engine();
    let c = ctx("s1");
    let t = fails(
        &e,
        &c,
        "mac_key",
        json!({"text": "x", "app": "TextEdit"}),
        ErrorCode::NeedsTakeover,
    );
    assert!(!t.contains("Retry:"), "{t}");
    assert!(!t.contains("\"takeover\":true"), "{t}");
    assert!(t.contains("off in Familiar for Mac's settings"), "{t}");
    assert!(t.contains("no change was detected within 1.5 s"), "{t}");
    assert!(t.contains("the text did not change"), "{t}");
}

#[test]
fn a_caret_move_is_the_effect_of_arrow_keys() {
    let h = textedit();
    let ax = h.ax.clone();
    h.platform.on_post(move |_, _| {
        ax.with_tree(|t| t.set(7, "AXSelectedTextRange", json!([1, 0])));
    });
    let e = h.engine();
    let c = ctx("s1");
    let r = call(
        &e,
        &c,
        "mac_key",
        json!({"text": "Right", "app": "TextEdit"}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(t.contains("Verified: the text selection moved."), "{t}");
    assert_eq!(r.audit.verdict, Some(VerdictCode::Verified));
    // A selection grown with shift reads the same way.
    let ax = h.ax.clone();
    h.platform.on_post(move |_, _| {
        ax.with_tree(|t| t.set(7, "AXSelectedTextRange", json!([1, 4])));
    });
    let t = ok(
        &e,
        &c,
        "mac_key",
        json!({"text": "shift+opt+Right", "app": "TextEdit"}),
    );
    assert!(t.contains("Verified: the text selection moved."), "{t}");
}

#[test]
fn a_failed_post_needs_takeover() {
    let h = textedit();
    h.platform
        .set_post_result(Err("events are not allowed".into()));
    let e = h.engine();
    let c = ctx("s1");
    let r = call(
        &e,
        &c,
        "mac_key",
        json!({"text": "cmd+b", "app": "TextEdit"}),
    );
    let t = &r.output.text;
    assert!(t.starts_with("Error [needs_takeover]"), "{t}");
    assert!(
        t.contains("key events could not be sent to TextEdit: events are not allowed."),
        "{t}"
    );
    assert!(t.contains("mac_menu path \"Format > Font > Bold\""), "{t}");
    assert!(!t.contains("Retry:"), "{t}");
    assert_eq!(r.audit.route.as_deref(), Some("key-events"));
    // The default FakePlatform cannot post either.
    let h = textedit();
    let e = h.engine();
    fails(
        &e,
        &c,
        "mac_key",
        json!({"text": "Return", "app": "TextEdit"}),
        ErrorCode::NeedsTakeover,
    );
}

#[test]
fn failed_keys_mark_the_app_background_unreliable_for_that_session_only() {
    use fm_proto::handler::EngineApi;
    let h = textedit();
    h.platform
        .set_post_result(Err("events are not allowed".into()));
    let e = h.engine();
    let (c1, c2) = (ctx("s1"), ctx("s2"));
    let line = |c| {
        let t = ok(&e, c, "mac_context", json!({"app": "TextEdit"}));
        t.lines()
            .find(|l| l.contains("TextEdit") && l.contains("tree="))
            .unwrap_or_else(|| panic!("no TextEdit app line: {t}"))
            .to_string()
    };
    assert!(!line(&c1).contains("background=unreliable"));
    fails(
        &e,
        &c1,
        "mac_key",
        json!({"text": "cmd+b", "app": "TextEdit"}),
        ErrorCode::NeedsTakeover,
    );
    assert!(line(&c1).contains("background=unreliable"), "{}", line(&c1));
    assert!(!line(&c2).contains("background=unreliable"));
    // Ending the session forgets it.
    e.end_session(&c1.session);
    assert!(!line(&c1).contains("background=unreliable"));
}

#[test]
fn repeat_posts_that_many_times() {
    let h = textedit();
    let ax = h.ax.clone();
    let mut n = 0;
    h.platform.on_post(move |_, _| {
        n += 1;
        ax.with_tree(|t| t.set(2, "AXTitle", json!(format!("Page {n}"))));
    });
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(
        &e,
        &c,
        "mac_key",
        json!({"text": "PageDown", "app": "TextEdit", "repeat": 3}),
    );
    assert!(t.starts_with("Pressed \"PageDown\" 3 times in"), "{t}");
    let posted = h.platform.posted();
    assert_eq!(posted.len(), 3);
    assert!(posted.iter().all(|(pid, ev)| *pid == TEXTEDIT
        && *ev
            == vec![
                key(0x79, true, Modifiers::default()),
                key(0x79, false, Modifiers::default())
            ]));
    fails(
        &e,
        &c,
        "mac_key",
        json!({"text": "Down", "app": "TextEdit", "repeat": 0}),
        ErrorCode::InvalidArgs,
    );
    fails(
        &e,
        &c,
        "mac_key",
        json!({"text": "Down", "app": "TextEdit", "repeat": 101}),
        ErrorCode::InvalidArgs,
    );
    assert_eq!(h.platform.posted().len(), 3);
}

#[test]
fn unknown_keys_are_invalid_args_listing_the_names() {
    let h = textedit();
    let e = h.engine();
    let c = ctx("s1");
    let t = fails(
        &e,
        &c,
        "mac_key",
        json!({"text": "cmd+Sve", "app": "TextEdit"}),
        ErrorCode::InvalidArgs,
    );
    assert!(t.contains("unknown key \"Sve\" in \"cmd+Sve\"."), "{t}");
    assert!(t.contains("Keys: Return (Enter), Tab"), "{t}");
    assert!(t.contains("Modifiers: cmd (command)"), "{t}");
    assert!(h.platform.posted().is_empty());
}

#[test]
fn a_password_field_with_focus_is_refused_and_nothing_is_sent() {
    let h = H::new(&["fixture_form"]);
    h.platform.set_post_result(Ok(()));
    h.ax.with_tree(|t| t.set(1001, "AXFocusedUIElement", json!({"el": 1012})));
    let e = h.engine();
    let c = ctx("s1");
    let r = call(
        &e,
        &c,
        "mac_key",
        json!({"text": "Return", "app": "Familiar Fixture"}),
    );
    assert!(
        r.output.text.starts_with("Error [refused_field]"),
        "{}",
        r.output.text
    );
    assert!(r.audit.password_input);
    assert!(!r.audit.text_target_checked);
    assert!(h.platform.posted().is_empty());
    // The same through a ref, and through mac_type keys.
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let pw = ref_of(&a, "password field");
    let r = call(&e, &c, "mac_key", json!({"text": "a", "ref": pw}));
    assert!(r.output.text.starts_with("Error [refused_field]"));
    assert!(r.audit.password_input);
    let r = call(
        &e,
        &c,
        "mac_type",
        json!({"text": "hunter3", "ref": pw, "method": "keys"}),
    );
    assert!(r.output.text.starts_with("Error [refused_field]"));
    assert!(r.audit.password_input);
    assert_eq!(r.audit.route.as_deref(), Some("key-events"));
    assert!(h.platform.posted().is_empty());
    assert!(h.ax.sets().is_empty());
}

#[test]
fn a_ref_is_focused_before_the_keys() {
    let h = H::new(&["fixture_form"]);
    let ax = h.ax.clone();
    h.platform.on_post(move |_, _| {
        ax.with_tree(|t| {
            // The keys arrive at the search field, which has focus by now.
            assert_eq!(t.get(1013, "AXFocused"), Some(&json!(true)));
            t.set(1013, "AXValue", json!("found"));
        });
    });
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let search = ref_of(&a, "search field");
    let t = ok(&e, &c, "mac_key", json!({"text": "cmd+v", "ref": search}));
    assert!(
        t.starts_with(&format!(
            "Pressed \"cmd+v\" in search field \"Search\" [{search}] in Familiar Fixture"
        )),
        "{t}"
    );
    assert!(t.contains("Verified"), "{t}");
    assert!(h.ax.sets().contains(&(
        1013,
        "AXFocused".to_string(),
        fm_ax_api::AxValue::Bool(true)
    )));
    assert_eq!(h.platform.posted()[0].0, FIXTURE);
    // An element that cannot take focus gets no keys.
    let mirror = ref_of(&a, "text field \"Mirror\"");
    let t = fails(
        &e,
        &c,
        "mac_key",
        json!({"text": "Return", "ref": mirror}),
        ErrorCode::NeedsTakeover,
    );
    assert!(t.contains("cannot take keyboard focus"), "{t}");
    assert_eq!(h.platform.posted().len(), 1);
    // A ref and another app's name do not go together.
    fails(
        &e,
        &c,
        "mac_key",
        json!({"text": "Return", "ref": search, "app": "TextEdit"}),
        ErrorCode::AppNotFound,
    );
}

/// The field `id` takes posted keys the way a text view would: text
/// replaces the selection (the end when it has none), Cmd+A selects all,
/// Cmd+Down goes to the end and Return types a newline. With `cmd_keys`
/// false the app drops Cmd shortcuts, as some background apps do.
fn takes_keys_with(h: &H, id: u64, cmd_keys: bool) {
    let ax = h.ax.clone();
    h.platform.on_post(move |_, events| {
        ax.with_tree(|t| {
            let v = t
                .get(id, "AXValue")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let mut u: Vec<u16> = v.encode_utf16().collect();
            let (mut loc, mut len) = match t.get(id, "AXSelectedTextRange") {
                Some(r) => (
                    r[0].as_u64().unwrap() as usize,
                    r[1].as_u64().unwrap() as usize,
                ),
                None => (u.len(), 0),
            };
            let put = |u: &mut Vec<u16>, s: &str, loc: &mut usize, len: &mut usize| {
                let ins: Vec<u16> = s.encode_utf16().collect();
                u.splice(*loc..*loc + *len, ins.iter().copied());
                *loc += ins.len();
                *len = 0;
            };
            for e in events {
                match e {
                    KeyEvent::Text(s) => put(&mut u, s, &mut loc, &mut len),
                    KeyEvent::Key {
                        code: 0x00,
                        down: true,
                        mods,
                    } if mods.cmd && cmd_keys => (loc, len) = (0, u.len()),
                    KeyEvent::Key {
                        code: 0x7D,
                        down: true,
                        mods,
                    } if mods.cmd && cmd_keys => (loc, len) = (u.len(), 0),
                    KeyEvent::Key {
                        code: 0x24,
                        down: true,
                        ..
                    } => put(&mut u, "\n", &mut loc, &mut len),
                    _ => {}
                }
            }
            t.set(id, "AXValue", json!(String::from_utf16(&u).unwrap()));
            if t.get(id, "AXSelectedTextRange").is_some() {
                t.set(id, "AXSelectedTextRange", json!([loc, len]));
            }
        });
    });
}

fn takes_keys(h: &H, id: u64) {
    takes_keys_with(h, id, true);
}

#[test]
fn type_with_method_keys_posts_text_and_reads_it_back() {
    let h = textedit();
    takes_keys(&h, 7);
    h.ax.with_tree(|t| {
        t.set(7, "AXValue", json!("Dear Sam"));
        t.set(7, "AXSelectedTextRange", json!([8, 0]));
    });
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let area = ref_of(&a, "text area");
    let r = call(
        &e,
        &c,
        "mac_type",
        json!({"ref": area, "text": ",\nThanks", "method": "keys"}),
    );
    let t = &r.output.text;
    assert!(
        t.starts_with(&format!(
            "Typed \",\\nThanks\" into text area [{area}] in TextEdit (w4821) by key events."
        )),
        "{t}"
    );
    assert!(t.contains("Verified: the text is in the field."), "{t}");
    assert_eq!(r.audit.route.as_deref(), Some("key-events"));
    assert!(r.audit.text_target_checked);
    // Cut after Return, so the guards are read again before "Thanks".
    let posted = h.platform.posted();
    assert_eq!(posted.len(), 2);
    assert!(posted.iter().all(|(pid, _)| *pid == TEXTEDIT));
    assert_eq!(
        posted[0].1,
        vec![
            KeyEvent::Text(",".into()),
            key(0x24, true, Modifiers::default()),
            key(0x24, false, Modifiers::default()),
        ]
    );
    assert_eq!(posted[1].1, vec![KeyEvent::Text("Thanks".into())]);
    // No accessibility insert was tried.
    assert!(
        !h.ax.sets().iter().any(|(_, a, _)| a == "AXSelectedText"),
        "{:?}",
        h.ax.sets()
    );
    assert_eq!(
        h.ax.with_tree(|t| t.get(7, "AXValue").cloned()),
        Some(json!("Dear Sam,\nThanks"))
    );
}

#[test]
fn keys_the_field_ignores_need_takeover() {
    let h = textedit();
    h.platform.set_post_result(Ok(()));
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let area = ref_of(&a, "text area");
    let t = fails(
        &e,
        &c,
        "mac_type",
        json!({"ref": area, "text": "x", "method": "keys"}),
        ErrorCode::NeedsTakeover,
    );
    assert!(t.contains("ignored key events sent to TextEdit"), "{t}");
    assert!(!t.contains("Retry:"), "{t}");
}

#[test]
fn auto_falls_back_from_insert_to_keys_when_the_insert_does_not_land() {
    let h = textedit();
    h.ax.with_tree(|t| {
        t.set(7, "AXValue", json!("Hello"));
        t.set(7, "AXSelectedTextRange", json!([5, 0]));
    });
    // The app takes the insert and changes nothing (as some web fields do).
    h.ax.on_set(7, "AXSelectedText", |_, _| {});
    takes_keys(&h, 7);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let area = ref_of(&a, "text area");
    let r = call(&e, &c, "mac_type", json!({"ref": area, "text": " world"}));
    let t = &r.output.text;
    assert!(
        t.contains("by key events (the accessibility insert did not land)."),
        "{t}"
    );
    assert!(t.contains("Verified: the text is in the field."), "{t}");
    assert_eq!(typed(&h), " world");
    assert_eq!(r.audit.route.as_deref(), Some("key-events"));
    // An insert that lands sends no keys.
    let h = textedit();
    h.platform.set_post_result(Ok(()));
    h.ax.on_set(7, "AXSelectedText", |t, v| {
        let old = t
            .get(7, "AXValue")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        t.set(7, "AXValue", json!(format!("{old}{}", v.as_str().unwrap())));
    });
    let e = h.engine();
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let area = ref_of(&a, "text area");
    let r = call(&e, &c, "mac_type", json!({"ref": area, "text": "!"}));
    assert!(
        r.output.text.contains("by AX selected text."),
        "{}",
        r.output.text
    );
    assert!(h.platform.posted().is_empty());
    // A field with no insert at all goes straight to keys under auto, and
    // stays needs_takeover under insert.
    let h = H::new(&["fixture_form"]);
    takes_keys(&h, 1031);
    h.ax.with_tree(|t| t.focus(1031));
    let e = h.engine();
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let mirror = ref_of(&a, "text field \"Mirror\"");
    fails(
        &e,
        &c,
        "mac_type",
        json!({"ref": mirror, "text": "!", "method": "insert"}),
        ErrorCode::NeedsTakeover,
    );
    assert!(h.platform.posted().is_empty());
    let t = ok(&e, &c, "mac_type", json!({"ref": mirror, "text": "!"}));
    assert!(
        t.contains("by key events (it takes no inserted text)."),
        "{t}"
    );
    assert!(t.contains("Verified"), "{t}");
}

#[test]
fn set_value_on_a_field_that_ignores_ax_value_succeeds_through_keys() {
    let h = H::new(&["fixture_form"]);
    // The Name field takes focus but ignores AXValue writes.
    h.ax.on_set(1011, "AXValue", |_, _| {});
    takes_keys(&h, 1011);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let name = ref_of(&a, "text field");
    let r = call(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": name, "value": "Ann"}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(
        t.contains("to \"Ann\" by key events (the field ignored the accessibility write)."),
        "{t}"
    );
    assert!(t.contains("Verified: the field reads back \"Ann\"."), "{t}");
    assert_eq!(r.audit.route.as_deref(), Some("key-events"));
    // The field was empty: nothing to select first.
    assert_eq!(
        h.platform.posted(),
        vec![(FIXTURE, vec![KeyEvent::Text("Ann".into())])]
    );
}

#[test]
fn set_value_when_keys_fail_too_needs_takeover_or_is_unverifiable() {
    // Keys are posted and change nothing: needs_takeover.
    let h = H::new(&["fixture_form"]);
    h.ax.on_set(1011, "AXValue", |_, _| {});
    h.platform.set_post_result(Ok(()));
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let name = ref_of(&a, "text field");
    let t = fails(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": name, "value": "Ann"}),
        ErrorCode::NeedsTakeover,
    );
    assert!(
        t.contains("ignored both the accessibility write and key events sent to Familiar Fixture"),
        "{t}"
    );
    assert!(!t.contains("Retry:"), "{t}");
    // Keys cannot be posted: the write's own verdict stands, saying why.
    let h = H::new(&["fixture_form"]);
    h.ax.on_set(1011, "AXValue", |_, _| {});
    h.platform.set_post_result(Err("blocked".into()));
    let e = h.engine();
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let name = ref_of(&a, "text field");
    let r = call(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": name, "value": "Ann"}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(
        t.contains("Unverifiable: the field still reads \"\", so it may ignore accessibility writes, and key events could not be sent (blocked)."),
        "{t}"
    );
    assert_eq!(r.audit.verdict, Some(VerdictCode::Unverifiable));
    // The keys changed the field, but not to the text: Unverifiable.
    let h = H::new(&["fixture_form"]);
    h.ax.on_set(1011, "AXValue", |_, _| {});
    let ax = h.ax.clone();
    h.platform.on_post(move |_, _| {
        ax.with_tree(|t| t.set(1011, "AXValue", json!("A")));
    });
    let e = h.engine();
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let name = ref_of(&a, "text field");
    let t = ok(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": name, "value": "Ann"}),
    );
    assert!(
        t.contains("Unverifiable: after key events the field reads \"A\""),
        "{t}"
    );
}

/// The fixture with the Name field (1011) holding `value` and ignoring
/// AXValue writes.
fn name_field(value: &str) -> H {
    let h = H::new(&["fixture_form"]);
    h.ax.with_tree(|t| t.set(1011, "AXValue", json!(value)));
    h.ax.on_set(1011, "AXValue", |_, _| {});
    h
}

/// The Name field's ref, read in session s1.
fn name_ref<E: fm_proto::handler::EngineApi>(e: &E) -> String {
    let a = ok(
        e,
        &ctx("s1"),
        "mac_read",
        json!({"app": "Familiar Fixture"}),
    );
    ref_of(&a, "text field")
}

#[test]
fn implicit_fallbacks_never_send_a_newline_or_tab_as_keys() {
    // mac_set_value whose write was ignored: no keys, Unverifiable, why.
    let h = name_field("");
    takes_keys(&h, 1011);
    let e = h.engine();
    let refs = [name_ref(&e)];
    let c = ctx("s1");
    let r = call(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": refs[0], "value": "Hi\nthanks"}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(t.contains("by AX value."), "{t}");
    assert!(
        t.contains("key events were not tried because the text holds a newline or tab"),
        "{t}"
    );
    assert!(t.contains("use mac_type with method \"keys\""), "{t}");
    assert_eq!(r.audit.verdict, Some(VerdictCode::Unverifiable));
    assert!(h.platform.posted().is_empty());
    // A tab the same.
    ok(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": refs[0], "value": "a\tb"}),
    );
    assert!(h.platform.posted().is_empty());
    // mac_type auto whose insert did not land: no keys either.
    let h = textedit();
    h.ax.on_set(7, "AXSelectedText", |_, _| {});
    takes_keys(&h, 7);
    let e = h.engine();
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let area = ref_of(&a, "text area");
    let r = call(
        &e,
        &c,
        "mac_type",
        json!({"ref": area, "text": "Hi\nthanks"}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(t.contains("by AX selected text."), "{t}");
    assert!(t.contains("key events were not tried"), "{t}");
    assert!(h.platform.posted().is_empty());
    // A field with no insert at all under auto: needs_takeover saying why.
    let h = H::new(&["fixture_form"]);
    takes_keys(&h, 1031);
    h.ax.with_tree(|t| t.focus(1031));
    let e = h.engine();
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let mirror = ref_of(&a, "text field \"Mirror\"");
    let t = fails(
        &e,
        &c,
        "mac_type",
        json!({"ref": mirror, "text": "a\nb"}),
        ErrorCode::NeedsTakeover,
    );
    assert!(t.contains("holds a newline or tab"), "{t}");
    assert!(t.contains("method \"keys\""), "{t}");
    assert!(h.platform.posted().is_empty());
    // Asked for keys: Return is a real key, as the tool says.
    let t = ok(
        &e,
        &c,
        "mac_type",
        json!({"ref": mirror, "text": "a\nb", "method": "keys"}),
    );
    assert!(t.contains("Verified"), "{t}");
    // "a" and Return, then "b" after the guards are read again.
    assert_eq!(h.platform.posted().len(), 2);
}

#[test]
fn keys_go_only_to_the_apps_focused_element() {
    // The search field reads AXFocused true after the write, but the app's
    // focused element stays the Name field (its window is not key).
    let h = H::new(&["fixture_form"]);
    h.platform.set_post_result(Ok(()));
    h.ax.on_set(1013, "AXFocused", |t, _| {
        t.set(1013, "AXFocused", json!(true));
    });
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let search = ref_of(&a, "search field");
    let t = fails(
        &e,
        &c,
        "mac_key",
        json!({"text": "cmd+v", "ref": search}),
        ErrorCode::NeedsTakeover,
    );
    assert!(t.contains("cannot take keyboard focus"), "{t}");
    // Reading focused already is not enough either.
    h.ax.with_tree(|t| t.set(1013, "AXFocused", json!(true)));
    fails(
        &e,
        &c,
        "mac_key",
        json!({"text": "cmd+v", "ref": search}),
        ErrorCode::NeedsTakeover,
    );
    // Nor for the set_value key fallback.
    h.ax.on_set(1013, "AXValue", |_, _| {});
    h.ax.with_tree(|t| t.set(1013, "AXValue", json!("old")));
    let r = call(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": search, "value": "new"}),
    );
    assert!(
        r.output
            .text
            .contains("and it cannot take keyboard focus for key events"),
        "{}",
        r.output.text
    );
    assert!(h.platform.posted().is_empty());
}

#[test]
fn a_field_in_a_window_that_is_not_key_gets_its_window_raised_first() {
    // The search field's window is not the app's key window: AXFocused
    // alone does not give it the keys, but once the window is raised within
    // the app (AXRaise, the app not activated) the focus write does.
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let h = H::new(&["fixture_form"]);
    let raised = Arc::new(AtomicBool::new(false));
    let r2 = raised.clone();
    h.ax.on_perform(1002, "AXRaise", move |_| r2.store(true, Ordering::SeqCst));
    let r3 = raised.clone();
    h.ax.on_set(1013, "AXFocused", move |t, _| {
        if r3.load(Ordering::SeqCst) {
            t.focus(1013);
        } else {
            t.set(1013, "AXFocused", json!(true));
        }
    });
    let ax = h.ax.clone();
    h.platform.on_post(move |_, _| {
        ax.with_tree(|t| t.set(1013, "AXValue", json!("v")));
    });
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let search = ref_of(&a, "search field");
    let r = call(&e, &c, "mac_key", json!({"text": "v", "ref": search}));
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(raised.load(Ordering::SeqCst));
    assert!(
        t.contains("Note: window \"Form\" was raised within Familiar Fixture (the app was not activated) so it takes the keys."),
        "{t}"
    );
    assert_eq!(h.platform.posted().len(), 1);
}

#[test]
fn insert_by_keys_puts_the_caret_back_and_keeps_the_old_text() {
    let h = H::new(&["fixture_form"]);
    // The search field holds "hello" with the caret after "he"; it ignores
    // inserts through accessibility, and taking focus selects all its text,
    // as an AppKit text field does.
    h.ax.with_tree(|t| {
        t.set(1013, "AXValue", json!("hello"));
        t.set(1013, "AXSelectedTextRange", json!([2, 0]));
    });
    h.ax.on_set(1013, "AXSelectedText", |_, _| {});
    h.ax.on_set(1013, "AXFocused", |t, _| {
        t.focus(1013);
        t.set(1013, "AXSelectedTextRange", json!([0, 5]));
    });
    takes_keys(&h, 1013);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let search = ref_of(&a, "search field");
    let r = call(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": search, "value": "X", "mode": "insert"}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(
        t.contains("Verified: the field reads back \"heXllo\"."),
        "{t}"
    );
    assert!(
        h.ax.sets().contains(&(
            1013,
            "AXSelectedTextRange".to_string(),
            fm_ax_api::AxValue::Range(2, 0)
        )),
        "{:?}",
        h.ax.sets()
    );
    assert_eq!(
        h.platform.posted(),
        vec![(FIXTURE, vec![KeyEvent::Text("X".into())])]
    );
    // An insert that replaced everything is not taken for an insert.
    let h = H::new(&["fixture_form"]);
    h.ax.with_tree(|t| {
        t.set(1013, "AXValue", json!("hello"));
        t.set(1013, "AXSelectedTextRange", json!([2, 0]));
    });
    h.ax.on_set(1013, "AXSelectedText", |t, v| {
        t.set(1013, "AXValue", json!(v.as_str().unwrap()));
    });
    let e = h.engine();
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let search = ref_of(&a, "search field");
    let t = ok(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": search, "value": "hello", "mode": "insert"}),
    );
    assert!(!t.contains("Verified"), "{t}");
    assert!(t.contains("Unverifiable"), "{t}");
}

#[test]
fn insert_without_a_readable_caret_types_only_into_a_focused_field() {
    let h = H::new(&["fixture_form"]);
    h.ax.with_tree(|t| {
        t.set(1013, "AXValue", json!("hello"));
        t.set(1013, "AXSelectedTextRange", json!(null));
    });
    h.ax.on_set(1013, "AXSelectedText", |_, _| {});
    takes_keys(&h, 1013);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let search = ref_of(&a, "search field");
    let t = ok(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": search, "value": "X", "mode": "insert"}),
    );
    assert!(t.contains("its caret position cannot be read"), "{t}");
    assert!(h.platform.posted().is_empty());
}

#[test]
fn replace_by_keys_selects_through_accessibility_and_confirms_first() {
    // The Name field holds "old": the selection goes through
    // AXSelectedTextRange, so no Cmd+A is sent.
    let h = name_field("old");
    takes_keys(&h, 1011);
    let e = h.engine();
    let refs = [name_ref(&e)];
    let c = ctx("s1");
    let t = ok(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": refs[0], "value": "new"}),
    );
    assert!(t.contains("Verified: the field reads back \"new\"."), "{t}");
    assert_eq!(
        h.platform.posted(),
        vec![(FIXTURE, vec![KeyEvent::Text("new".into())])]
    );
    // A field whose range write does nothing: Cmd+A alone, then the text
    // once the whole text reads selected.
    let h = name_field("old");
    h.ax.on_set(1011, "AXSelectedTextRange", |_, _| {});
    takes_keys(&h, 1011);
    let e = h.engine();
    let refs = [name_ref(&e)];
    let t = ok(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": refs[0], "value": "new"}),
    );
    assert!(t.contains("Verified: the field reads back \"new\"."), "{t}");
    assert_eq!(
        h.platform.posted(),
        vec![
            (
                FIXTURE,
                vec![key(0x00, true, cmd()), key(0x00, false, cmd())]
            ),
            (FIXTURE, vec![KeyEvent::Text("new".into())])
        ]
    );
    // The app drops Cmd+A: no text is typed, so the field is not "oldnew".
    let h = name_field("old");
    h.ax.on_set(1011, "AXSelectedTextRange", |_, _| {});
    takes_keys_with(&h, 1011, false);
    let e = h.engine();
    let refs = [name_ref(&e)];
    let r = call(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": refs[0], "value": "new"}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(
        t.contains(
            "its text could not be selected to be replaced before key events, so no text was typed"
        ),
        "{t}"
    );
    assert_eq!(r.audit.verdict, Some(VerdictCode::Unverifiable));
    assert_eq!(h.platform.posted().len(), 1);
    assert_eq!(
        h.ax.with_tree(|t| t.get(1011, "AXValue").cloned()),
        Some(json!("old"))
    );
}

#[test]
fn a_value_the_app_reformatted_is_not_typed_over() {
    let h = H::new(&["fixture_form"]);
    h.ax.on_set(1011, "AXValue", |t, _| {
        t.set(1011, "AXValue", json!("1,000"));
    });
    takes_keys(&h, 1011);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let name = ref_of(&a, "text field");
    let r = call(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": name, "value": "1000"}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(t.contains("by AX value."), "{t}");
    assert!(!t.contains("ignored"), "{t}");
    assert!(
        t.contains("Unverifiable: the field reads \"1,000\" after the write, not the expected text; the app may have reformatted or changed it."),
        "{t}"
    );
    assert!(h.platform.posted().is_empty());
}

#[test]
fn set_value_on_a_field_that_refuses_ax_text_types_it_as_keys() {
    let h = H::new(&["fixture_form"]);
    // The Mirror field has focus, refuses every write and has a selection.
    h.ax.with_tree(|t| {
        t.focus(1031);
        t.set(1031, "AXSelectedTextRange", json!([0, 0]));
    });
    h.ax.fail(
        fm_ax_api::fake::FakeOp::Set,
        1031,
        fm_ax_api::AxErr::AttributeUnsupported,
    );
    takes_keys(&h, 1031);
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
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(
        t.contains("to \"new\" by key events (it refused the text through accessibility)."),
        "{t}"
    );
    assert!(t.contains("Verified: the field reads back \"new\"."), "{t}");
    assert_eq!(r.audit.route.as_deref(), Some("key-events"));
    // Keys that change nothing there: needs_takeover saying both.
    let h = H::new(&["fixture_form"]);
    h.ax.with_tree(|t| {
        t.focus(1031);
        t.set(1031, "AXValue", json!(""));
    });
    h.ax.fail(
        fm_ax_api::fake::FakeOp::Set,
        1031,
        fm_ax_api::AxErr::AttributeUnsupported,
    );
    h.platform.set_post_result(Ok(()));
    let e = h.engine();
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let mirror = ref_of(&a, "text field \"Mirror\"");
    let t = fails(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": mirror, "value": "new"}),
        ErrorCode::NeedsTakeover,
    );
    assert!(
        t.contains("it refused the text through accessibility, and it ignored key events"),
        "{t}"
    );
}

#[test]
fn the_menu_is_read_after_the_keys_within_a_time_budget() {
    let h = textedit();
    let ax = h.ax.clone();
    let mut first = true;
    h.platform.on_post(move |_, _| {
        // Nothing has read the menu bar yet.
        assert!(
            !std::mem::take(&mut first)
                || !ax
                    .calls()
                    .iter()
                    .any(|c| c.name.as_deref() == Some("AXMenuBar")),
            "the menu was read before the keys"
        );
        ax.with_tree(|t| t.set(2, "AXTitle", json!("Letter.rtf")));
    });
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(
        &e,
        &c,
        "mac_key",
        json!({"text": "cmd+s", "app": "TextEdit"}),
    );
    assert!(t.contains("mac_menu path \"File > Save…\""), "{t}");
    // A slow menu: the search gives up rather than hold the app's worker.
    h.ax.delay(
        fm_ax_api::fake::FakeOp::Attrs,
        21,
        std::time::Duration::from_millis(400),
    );
    let t = ok(
        &e,
        &c,
        "mac_key",
        json!({"text": "cmd+b", "app": "TextEdit"}),
    );
    assert!(!t.contains("mac_menu path"), "{t}");
}

#[test]
fn the_hint_skips_disabled_items_and_knows_shifted_characters() {
    let h = textedit();
    h.platform
        .set_post_result(Err("events are not allowed".into()));
    // Bold is disabled; Show Fonts is listed as Cmd+?.
    h.ax.with_tree(|t| {
        t.set(54, "AXEnabled", json!(false));
        t.set(55, "AXMenuItemCmdChar", json!("?"));
    });
    let e = h.engine();
    let c = ctx("s1");
    let t = fails(
        &e,
        &c,
        "mac_key",
        json!({"text": "cmd+b", "app": "TextEdit"}),
        ErrorCode::NeedsTakeover,
    );
    assert!(!t.contains("mac_menu path"), "{t}");
    let t = fails(
        &e,
        &c,
        "mac_key",
        json!({"text": "cmd+?", "app": "TextEdit"}),
        ErrorCode::NeedsTakeover,
    );
    assert!(
        t.contains("mac_menu path \"Format > Font > Show Fonts\""),
        "{t}"
    );
}

#[test]
fn type_with_a_ref_puts_the_caret_back_after_focusing() {
    let h = H::new(&["fixture_form"]);
    // Focusing the search field selects all its text; the insert lands at
    // the selection, so it must be the caret from before.
    h.ax.with_tree(|t| {
        t.set(1013, "AXValue", json!("hello"));
        t.set(1013, "AXSelectedTextRange", json!([5, 0]));
    });
    h.ax.on_set(1013, "AXFocused", |t, _| {
        t.focus(1013);
        t.set(1013, "AXSelectedTextRange", json!([0, 5]));
    });
    h.ax.on_set(1013, "AXSelectedText", |t, v| {
        let old = t
            .get(1013, "AXValue")
            .and_then(|x| x.as_str())
            .unwrap()
            .to_string();
        let r = t.get(1013, "AXSelectedTextRange").unwrap().clone();
        let (l, n) = (
            r[0].as_u64().unwrap() as usize,
            r[1].as_u64().unwrap() as usize,
        );
        let new = format!("{}{}{}", &old[..l], v.as_str().unwrap(), &old[l + n..]);
        t.set(1013, "AXValue", json!(new));
    });
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let search = ref_of(&a, "search field");
    let t = ok(&e, &c, "mac_type", json!({"ref": search, "text": "!"}));
    assert!(t.contains("by AX selected text."), "{t}");
    assert!(t.contains("Verified"), "{t}");
    assert_eq!(
        h.ax.with_tree(|t| t.get(1013, "AXValue").cloned()),
        Some(json!("hello!"))
    );
}

/// The fixture with focus on the password field (1012) and a name on its
/// group (1003), so the group gets a ref of its own.
fn password_in_a_group() -> H {
    let h = H::new(&["fixture_form"]);
    h.platform.set_post_result(Ok(()));
    h.ax.with_tree(|t| {
        t.set(1001, "AXFocusedUIElement", json!({"el": 1012}));
        t.set(1003, "AXDescription", json!("Login"));
    });
    h
}

#[test]
fn a_group_ref_around_a_focused_password_field_gets_no_keys() {
    let h = password_in_a_group();
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let group = ref_of(&a, "group \"Login\"");
    let r = call(&e, &c, "mac_key", json!({"text": "a", "ref": group}));
    let t = &r.output.text;
    assert!(t.starts_with("Error [refused_field]"), "{t}");
    assert!(t.contains("password field \"Password\""), "{t}");
    assert!(r.audit.password_input);
    for method in ["keys", "auto"] {
        let r = call(
            &e,
            &c,
            "mac_type",
            json!({"text": "hunter3", "ref": group, "method": method}),
        );
        let t = &r.output.text;
        assert!(t.starts_with("Error [refused_field]"), "{method}: {t}");
        assert!(r.audit.password_input, "{method}");
        assert!(!t.contains("hunter3"), "{t}");
    }
    assert!(h.platform.posted().is_empty(), "{:?}", h.platform.posted());
}

#[test]
fn focus_that_moves_onto_a_password_field_stops_the_keys() {
    // Focusing the group moves the app's focus onto the password field
    // inside it (a form that jumps to its first empty required field).
    let h = password_in_a_group();
    h.ax.with_tree(|t| {
        t.focus(1020);
        t.set_settable(1003, "AXFocused", true);
    });
    h.ax.on_set(1003, "AXFocused", |t, _| t.focus(1012));
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let group = ref_of(&a, "group \"Login\"");
    let r = call(&e, &c, "mac_key", json!({"text": "x", "ref": group}));
    assert!(
        r.output.text.starts_with("Error [refused_field]"),
        "{}",
        r.output.text
    );
    assert!(r.audit.password_input);
    assert!(
        h.ax.sets()
            .iter()
            .any(|(id, a, _)| *id == 1003 && a == "AXFocused")
    );
    assert!(h.platform.posted().is_empty());
}

#[test]
fn secure_input_held_by_the_app_refuses_keys_and_text() {
    use fm_ax_api::SecureInput;
    let h = H::new(&["fixture_form"]);
    takes_keys(&h, 1011);
    h.ax.on_set(1011, "AXValue", |_, _| {});
    h.platform.set_secure_input(SecureInput::On(Some(FIXTURE)));
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let name = ref_of(&a, "text field");
    for (tool, args) in [
        ("mac_key", json!({"text": "a", "app": "Familiar Fixture"})),
        ("mac_key", json!({"text": "a", "ref": name})),
        (
            "mac_type",
            json!({"text": "s3cret", "ref": name, "method": "keys"}),
        ),
        ("mac_type", json!({"text": "s3cret", "ref": name})),
        ("mac_set_value", json!({"ref": name, "value": "s3cret"})),
    ] {
        let r = call(&e, &c, tool, args.clone());
        let t = &r.output.text;
        assert!(t.starts_with("Error [secure_input_active]"), "{args}: {t}");
        assert!(t.contains("secure input is on"), "{t}");
        assert!(r.audit.password_input, "{args}");
    }
    assert!(h.platform.posted().is_empty());
    assert!(
        !h.ax
            .sets()
            .iter()
            .any(|(_, a, _)| a == "AXValue" || a == "AXSelectedText"),
        "{:?}",
        h.ax.sets()
    );
    // No holder known: refused the same way.
    h.platform.set_secure_input(SecureInput::On(None));
    fails(
        &e,
        &c,
        "mac_key",
        json!({"text": "a", "ref": name}),
        ErrorCode::SecureInputActive,
    );
    assert!(h.platform.posted().is_empty());
    // Held by another process (the lock screen's loginwindow): keys posted
    // to this one pid cannot reach that prompt, so they go.
    h.platform.set_secure_input(SecureInput::On(Some(426)));
    let r = call(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": name, "value": "Ann"}),
    );
    assert!(!r.output.is_error, "{}", r.output.text);
    assert_eq!(h.platform.posted().len(), 1);
}

#[test]
fn a_tab_onto_a_password_field_stops_the_keys_after_it() {
    // The Name field has focus; a Tab moves it onto the password field.
    let h = H::new(&["fixture_form"]);
    let ax = h.ax.clone();
    h.platform.on_post(move |_, ev| {
        if ev.iter().any(|e| {
            matches!(
                e,
                KeyEvent::Key {
                    code: 0x30,
                    down: false,
                    ..
                }
            )
        }) {
            ax.with_tree(|t| t.set(1001, "AXFocusedUIElement", json!({"el": 1012})));
        }
    });
    let e = h.engine();
    let c = ctx("s1");
    let r = call(
        &e,
        &c,
        "mac_key",
        json!({"text": "Tab h u n t e r", "app": "Familiar Fixture"}),
    );
    let t = &r.output.text;
    assert!(t.starts_with("Error [refused_field]"), "{t}");
    assert!(
        t.contains("focus moved to a password field")
            && t.contains("the keys after that point were not sent"),
        "{t}"
    );
    assert!(r.audit.password_input, "the audit keeps no typed text");
    // Only the Tab went out.
    let posted = h.platform.posted();
    assert_eq!(
        posted,
        vec![(
            FIXTURE,
            vec![
                key(0x30, true, Modifiers::default()),
                key(0x30, false, Modifiers::default())
            ]
        )]
    );
}

#[test]
fn keys_whose_focus_moved_keep_only_lengths_in_the_audit() {
    // A Tab onto the search field (not a password field): the keys go on,
    // but the audit no longer vouches for where the text landed.
    let h = H::new(&["fixture_form"]);
    let ax = h.ax.clone();
    h.platform.on_post(move |_, ev| {
        if ev.iter().any(|e| {
            matches!(
                e,
                KeyEvent::Key {
                    code: 0x30,
                    down: false,
                    ..
                }
            )
        }) {
            ax.with_tree(|t| t.set(1001, "AXFocusedUIElement", json!({"el": 1013})));
        }
    });
    let e = h.engine();
    let c = ctx("s1");
    let r = call(
        &e,
        &c,
        "mac_key",
        json!({"text": "Tab a b", "app": "Familiar Fixture"}),
    );
    assert!(!r.output.is_error, "{}", r.output.text);
    assert_eq!(h.platform.posted().len(), 2);
    assert!(!r.audit.text_target_checked);
    // Without a focus move the text is kept.
    let r = call(
        &e,
        &c,
        "mac_key",
        json!({"text": "Down End", "app": "Familiar Fixture"}),
    );
    assert!(!r.output.is_error, "{}", r.output.text);
    assert!(r.audit.text_target_checked);
}

#[test]
fn keys_are_not_sent_when_the_focused_element_cannot_be_read() {
    use fm_ax_api::AxErr;
    use fm_ax_api::fake::{FakeOp, FaultEffect};
    let h = H::new(&["fixture_form"]);
    h.platform.set_post_result(Ok(()));
    h.ax.with_tree(|t| t.set(1001, "AXFocusedUIElement", json!({"el": 1012})));
    let e = h.engine();
    let c = ctx("s1");
    // The app's focused element cannot be read: the check right before
    // the post fails closed instead of taking it for "nothing has focus".
    h.ax.inject(
        Some(FakeOp::Attr),
        Some(1001),
        Some("AXFocusedUIElement"),
        FaultEffect::Error(AxErr::CannotComplete),
        None,
    );
    let r = call(
        &e,
        &c,
        "mac_key",
        json!({"text": "a", "app": "Familiar Fixture"}),
    );
    assert!(r.output.is_error, "{}", r.output.text);
    assert!(h.platform.posted().is_empty(), "nothing is posted");
    assert!(!r.audit.text_target_checked);
}

#[test]
fn without_key_posting_return_and_tab_advice_names_what_works() {
    // A field with no insert under auto, on a system that cannot post keys
    // to an app (Linux): the advice must not send the agent to method keys.
    let h = H::new(&["fixture_form"]);
    takes_keys(&h, 1031);
    h.platform.set_can_post_keys(false);
    h.ax.with_tree(|t| t.focus(1031));
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let mirror = ref_of(&a, "text field \"Mirror\"");
    let t = fails(
        &e,
        &c,
        "mac_type",
        json!({"ref": mirror, "text": "a\nb"}),
        ErrorCode::NeedsTakeover,
    );
    assert!(!t.contains("method \"keys\""), "{t}");
    assert!(t.contains("Return and Tab cannot be sent as keys"), "{t}");
}
