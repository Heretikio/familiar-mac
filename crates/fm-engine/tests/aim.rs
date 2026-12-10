//! `EngineApi::approval_target` (M4): the app an ask mode names in its
//! prompt, worked out before the call runs, from refs, window ids, the
//! `app` argument and the default target, without reading the app.

mod common;

use common::*;
use fm_ax_api::{Platform, Rect};
use fm_proto::approval::AimArgs;
use fm_proto::handler::EngineApi;
use serde_json::json;

fn aim(e: &impl EngineApi, c: &fm_proto::handler::CallContext, a: AimArgs) -> Option<String> {
    e.approval_target(c, &a).and_then(|t| t.bundle_id)
}

#[test]
fn refs_windows_and_app_names_lead_to_their_app() {
    let mut h = H::new(&["textedit", "finder"]);
    h.add_plain_app(
        901,
        "com.apple.keychainaccess",
        "Keychain Access",
        Some(Rect::new(10.0, 10.0, 500.0, 400.0)),
    );
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    let reads_before = h.ax.calls().len();
    assert_eq!(
        aim(
            &e,
            &c,
            AimArgs {
                element: Some(save.clone()),
                ..AimArgs::default()
            }
        )
        .as_deref(),
        Some("com.apple.TextEdit")
    );
    // A ref of another session means nothing here.
    assert_eq!(
        aim(
            &e,
            &ctx("s2"),
            AimArgs {
                element: Some(save),
                ..AimArgs::default()
            }
        ),
        None
    );
    assert_eq!(
        aim(
            &e,
            &c,
            AimArgs {
                window: Some("w9010".into()),
                ..AimArgs::default()
            }
        )
        .as_deref(),
        Some("com.apple.keychainaccess"),
        "a refused app is still named: the refusal check comes first anyway"
    );
    assert_eq!(
        aim(
            &e,
            &c,
            AimArgs {
                app: Some("Finder".into()),
                ..AimArgs::default()
            }
        )
        .as_deref(),
        Some("com.apple.finder")
    );
    assert_eq!(
        aim(
            &e,
            &c,
            AimArgs {
                display: Some("main".into()),
                ..AimArgs::default()
            }
        ),
        None
    );
    assert_eq!(
        h.ax.calls().len(),
        reads_before,
        "no accessibility call to name the target"
    );
}

#[test]
fn with_nothing_named_it_is_the_session_window_else_the_first_unrefused_app() {
    let mut h = H::new(&["finder", "textedit"]);
    h.add_plain_app(
        901,
        "com.apple.keychainaccess",
        "Keychain Access",
        Some(Rect::new(10.0, 10.0, 500.0, 400.0)),
    );
    let e = h.engine();
    // A new session: the first on-screen window whose app is not refused.
    let first = aim(&e, &ctx("s1"), AimArgs::default());
    assert_eq!(first.as_deref(), Some("com.apple.finder"));
    // After the session read TextEdit, its window is the default.
    let c = ctx("s2");
    ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    assert_eq!(
        aim(&e, &c, AimArgs::default()).as_deref(),
        Some("com.apple.TextEdit")
    );
}

/// TextEdit's window closes while TextEdit keeps running, with Finder in
/// front: the CG window goes and so does the AX window.
fn close_textedit_window(h: &H) {
    const TEXTEDIT: i32 = 812;
    let wins: Vec<_> = h
        .platform
        .windows()
        .into_iter()
        .filter(|w| w.pid != TEXTEDIT)
        .collect();
    h.platform.set_windows(wins);
    h.ax.with_tree(|t| {
        let root = t.root(TEXTEDIT).unwrap();
        for w in t.children(root) {
            if t.role(w) == Some("AXWindow") {
                t.remove(w);
            }
        }
    });
}

#[test]
fn a_closed_last_window_no_longer_names_its_app() {
    let h = H::new(&["finder", "textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    assert_eq!(
        aim(&e, &c, AimArgs::default()).as_deref(),
        Some("com.apple.TextEdit")
    );
    close_textedit_window(&h);
    assert_eq!(
        aim(&e, &c, AimArgs::default()).as_deref(),
        Some("com.apple.finder"),
        "the default target falls to the front app, so the prompt must name it"
    );
}

#[test]
fn an_approved_call_never_lands_in_another_app() {
    let h = H::new(&["finder", "textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let textedit = e.approval_target(&c, &AimArgs::default()).unwrap();
    assert_eq!(textedit.bundle_id.as_deref(), Some("com.apple.TextEdit"));
    close_textedit_window(&h);
    let key = fm_proto::tools::ToolCall::parse("mac_key", json!({"text": "cmd+a"})).unwrap();
    let r = e.run_approved(&c, &key, Some(&textedit));
    let t = &r.output.text;
    assert!(t.starts_with("Error [window_not_found]"), "{t}");
    assert!(
        t.contains("TextEdit, the app this call was allowed for"),
        "{t}"
    );
    assert!(h.platform.posted().is_empty(), "no key reached Finder");
}

#[test]
fn an_approved_call_still_uses_its_app_window() {
    let h = H::new(&["finder", "textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let textedit = e.approval_target(&c, &AimArgs::default()).unwrap();
    let read = fm_proto::tools::ToolCall::parse("mac_read", json!({})).unwrap();
    let r = e.run_approved(&c, &read, Some(&textedit));
    assert!(!r.output.is_error, "{}", r.output.text);
    assert_eq!(
        r.audit.target.and_then(|t| t.bundle_id).as_deref(),
        Some("com.apple.TextEdit")
    );
    // A new session approved for TextEdit skips Finder in front.
    let c2 = ctx("s2");
    let r = e.run_approved(&c2, &read, Some(&textedit));
    assert!(!r.output.is_error, "{}", r.output.text);
    assert_eq!(
        r.audit.target.and_then(|t| t.bundle_id).as_deref(),
        Some("com.apple.TextEdit")
    );
}

#[test]
fn a_ref_names_its_element_for_the_prompt() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let save = ref_of(&a, "button \"Save\"");
    let reads_before = h.ax.calls().len();
    let el = e
        .aim_element(
            &c,
            &AimArgs {
                element: Some(save),
                ..AimArgs::default()
            },
        )
        .unwrap();
    assert_eq!(el.ax_role, "AXButton");
    assert_eq!(el.label, "button \"Save\"");
    assert_eq!(el.always_ask(), None);
    assert_eq!(h.ax.calls().len(), reads_before, "no accessibility call");
    assert_eq!(e.aim_element(&c, &AimArgs::default()), None);
}
