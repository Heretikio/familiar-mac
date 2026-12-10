//! Key name parsing and chord events (DESIGN 15.1 "key name parsing"), and
//! FakePlatform's key recorder.

use std::sync::{Arc, Mutex};

use fm_ax_api::Platform;
use fm_ax_api::fake::FakePlatform;
use fm_ax_api::input::{Chord, KeyEvent, Modifiers, chord_events, parse_keys, virtual_key};

fn one(s: &str) -> Chord {
    let v = parse_keys(s).unwrap_or_else(|e| panic!("{s}: {e}"));
    assert_eq!(v.len(), 1, "{s}");
    v.into_iter().next().unwrap()
}

fn mods(cmd: bool, ctrl: bool, opt: bool, shift: bool, fn_key: bool) -> Modifiers {
    Modifiers {
        cmd,
        ctrl,
        opt,
        shift,
        fn_key,
    }
}

#[test]
fn every_named_key_and_its_aliases() {
    let cases: &[(&str, u16, &str)] = &[
        ("Return", 0x24, "Return"),
        ("enter", 0x24, "Return"),
        ("Tab", 0x30, "Tab"),
        ("Space", 0x31, "Space"),
        ("Escape", 0x35, "Escape"),
        ("esc", 0x35, "Escape"),
        ("Delete", 0x33, "Delete"),
        ("Backspace", 0x33, "Delete"),
        ("ForwardDelete", 0x75, "ForwardDelete"),
        ("Up", 0x7E, "Up"),
        ("down", 0x7D, "Down"),
        ("Left", 0x7B, "Left"),
        ("RIGHT", 0x7C, "Right"),
        ("Home", 0x73, "Home"),
        ("End", 0x77, "End"),
        ("PageUp", 0x74, "PageUp"),
        ("pagedown", 0x79, "PageDown"),
    ];
    for (name, code, canon) in cases {
        let c = one(name);
        assert_eq!(c.code, *code, "{name}");
        assert_eq!(c.name, *canon, "{name}");
        assert!(c.mods.is_empty(), "{name}");
        assert_eq!(virtual_key(name), Some(*code), "{name}");
    }
}

#[test]
fn function_keys_f1_to_f20() {
    let want = [
        0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F, 0x69, 0x6B, 0x71,
        0x6A, 0x40, 0x4F, 0x50, 0x5A,
    ];
    for (i, code) in want.iter().enumerate() {
        let n = format!("F{}", i + 1);
        assert_eq!(virtual_key(&n), Some(*code), "{n}");
        assert_eq!(one(&n.to_lowercase()).name, n);
    }
    assert_eq!(virtual_key("F0"), None);
    assert_eq!(virtual_key("F21"), None);
}

#[test]
fn letters_digits_and_punctuation() {
    assert_eq!(virtual_key("a"), Some(0x00));
    assert_eq!(virtual_key("S"), Some(0x01));
    assert_eq!(virtual_key("z"), Some(0x06));
    assert_eq!(virtual_key("m"), Some(0x2E));
    assert_eq!(virtual_key("0"), Some(0x1D));
    assert_eq!(virtual_key("5"), Some(0x17));
    assert_eq!(virtual_key("9"), Some(0x19));
    for (ch, code) in [
        ("`", 0x32),
        ("-", 0x1B),
        ("=", 0x18),
        ("[", 0x21),
        ("]", 0x1E),
        ("\\", 0x2A),
        (";", 0x29),
        ("'", 0x27),
        (",", 0x2B),
        (".", 0x2F),
        ("/", 0x2C),
    ] {
        assert_eq!(virtual_key(ch), Some(code), "{ch}");
    }
    // Upper case letters are the same key, without shift.
    let c = one("cmd+S");
    assert_eq!((c.code, c.name.as_str()), (0x01, "s"));
    assert_eq!(c.mods, mods(true, false, false, false, false));
    // Shifted punctuation is its key plus shift.
    let q = one("cmd+?");
    assert_eq!((q.code, q.name.as_str()), (0x2C, "/"));
    assert_eq!(q.mods, mods(true, false, false, true, false));
    // Punctuation by name.
    assert_eq!(one("cmd+Comma").name, ",");
    assert_eq!(one("cmd+minus").code, 0x1B);
    // The plus key, alone or after modifiers.
    let p = one("cmd++");
    assert_eq!((p.code, p.mods.shift, p.mods.cmd), (0x18, true, true));
    assert_eq!(one("+").code, 0x18);
}

#[test]
fn modifier_aliases() {
    for (s, m) in [
        ("cmd+s", mods(true, false, false, false, false)),
        ("command+s", mods(true, false, false, false, false)),
        ("ctrl+s", mods(false, true, false, false, false)),
        ("control+s", mods(false, true, false, false, false)),
        ("opt+s", mods(false, false, true, false, false)),
        ("option+s", mods(false, false, true, false, false)),
        ("alt+s", mods(false, false, true, false, false)),
        ("shift+s", mods(false, false, false, true, false)),
        ("fn+s", mods(false, false, false, false, true)),
        ("Cmd+Shift+s", mods(true, false, false, true, false)),
    ] {
        assert_eq!(one(s).mods, m, "{s}");
    }
    let c = one("shift+cmd+z");
    assert_eq!(c.code, 0x06);
    assert_eq!(c.label(), "shift+cmd+z");
    let c = one("ctrl+opt+F5");
    assert_eq!(c.code, 0x60);
    assert_eq!(c.mods, mods(false, true, true, false, false));
    assert_eq!(c.label(), "ctrl+opt+F5");
    assert_eq!(c.character(), None);
    assert_eq!(one("cmd+s").character(), Some('s'));
}

#[test]
fn several_chords_separated_by_spaces() {
    let v = parse_keys("Down Down Return").unwrap();
    let codes: Vec<u16> = v.iter().map(|c| c.code).collect();
    assert_eq!(codes, vec![0x7D, 0x7D, 0x24]);
    let v = parse_keys("  cmd+a\tDelete  ").unwrap();
    assert_eq!(v.len(), 2);
    assert!(v[0].mods.cmd);
    assert!(!v[1].mods.cmd);
}

#[test]
fn errors_name_the_problem_and_list_the_accepted_names() {
    for (s, want) in [
        ("cmd+Foo", "unknown key \"Foo\""),
        ("hyper+s", "\"hyper\" in \"hyper+s\" is not a modifier"),
        ("cmd+", "no key after its modifiers"),
        ("cmd", "no key after its modifiers"),
        ("cmd++s", "empty part"),
        ("", "no keys given"),
        ("F21", "unknown key \"F21\""),
    ] {
        let e = parse_keys(s).unwrap_err();
        assert!(e.contains(want), "{s}: {e}");
        assert!(e.contains("Keys: Return (Enter), Tab"), "{s}: {e}");
        assert!(e.contains("F1 to F20"), "{s}: {e}");
        assert!(
            e.contains("Modifiers: cmd (command), ctrl (control), opt (option, alt), shift, fn"),
            "{s}: {e}"
        );
        assert!(!e.contains('\u{2014}'));
    }
    // One bad chord fails the whole text.
    assert!(parse_keys("Down Nope Return").is_err());
}

#[test]
fn chord_events_are_a_down_up_pair_with_flags() {
    let c = one("shift+cmd+z");
    let m = mods(true, false, false, true, false);
    assert_eq!(
        chord_events(&c),
        vec![
            KeyEvent::Key {
                code: 0x06,
                down: true,
                mods: m
            },
            KeyEvent::Key {
                code: 0x06,
                down: false,
                mods: m
            },
        ]
    );
    let r = chord_events(&one("Return"));
    assert_eq!(r.len(), 2);
    assert!(matches!(r[0], KeyEvent::Key { down: true, mods, .. } if mods.is_empty()));
    assert!(matches!(r[1], KeyEvent::Key { down: false, .. }));
}

#[test]
fn fake_platform_records_posts_and_runs_the_hook() {
    let p = FakePlatform::new();
    let ev = chord_events(&one("cmd+s"));
    // No result set: posting fails, like the trait's default, and is recorded.
    assert!(p.post_keys(42, &ev).is_err());
    assert_eq!(p.posted(), vec![(42, ev.clone())]);
    let seen: Arc<Mutex<Vec<i32>>> = Arc::default();
    let s2 = seen.clone();
    p.on_post(move |pid, events| {
        assert!(!events.is_empty());
        s2.lock().unwrap().push(pid);
    });
    p.post_keys(42, &ev).unwrap();
    p.post_keys(43, &[KeyEvent::Text("hi".into())]).unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![42, 43]);
    p.set_post_result(Err("denied".into()));
    assert_eq!(p.post_keys(42, &ev), Err("denied".to_string()));
    // A failed post delivers nothing, so the hook does not run.
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(p.posted().len(), 4);
}

#[test]
fn the_trait_default_refuses_to_post() {
    struct Bare;
    impl Platform for Bare {
        fn running_apps(&self) -> Vec<fm_ax_api::RunningApp> {
            Vec::new()
        }
        fn frontmost_pid(&self) -> Option<fm_ax_api::Pid> {
            None
        }
        fn process_start(&self, _: fm_ax_api::Pid) -> Option<u64> {
            None
        }
        fn windows(&self) -> Vec<fm_ax_api::CgWindow> {
            Vec::new()
        }
        fn open_app(
            &self,
            _: &fm_ax_api::OpenSpec,
            _: std::time::Duration,
        ) -> Result<fm_ax_api::Pid, String> {
            Err("no".into())
        }
        fn bundle_id_at(&self, _: &str) -> Option<String> {
            None
        }
    }
    let e = Bare.post_keys(1, &[]).unwrap_err();
    assert_eq!(e, "pid-targeted key events are not available");
}
