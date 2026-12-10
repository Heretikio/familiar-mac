//! Cooperative activation (DECISIONS 25, DESIGN 8.1): a menu item an app in
//! the background disables (TextEdit validates Format > Font > Bold against
//! its key window) is pressed by bringing the app forward for that step
//! alone, then giving focus back; never while the user is active, never with
//! `activation: never`, and never on a platform that cannot tell.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use fm_ax_api::Platform;
use fm_ax_api::fake::{FakeAx, FakePlatform};
use fm_ax_api::snapshot::SnapNode;
use fm_engine::{Engine, EngineConfig};
use fm_proto::audit::ActivationOutcome;
use fm_proto::errors::ErrorCode;
use fm_proto::handler::Refusals;
use fm_proto::policy::{Activation, ActivationRules, RefusalReason, RefusedRules, TargetIdentity};
use fm_proto::results::VerdictCode;
use serde_json::json;

const TEXTEDIT: i32 = 812;
const FINDER: i32 = 400;
const BOLD: u64 = 54;
const TEXT_AREA: u64 = 7;

/// The "Save As" sheet of the TextEdit snapshot.
const SAVE_SHEET: u64 = 9;

/// Finder in front, TextEdit behind it with Format > Font > Bold disabled
/// while it is in the background, as AppKit does. Bold makes the text bold
/// (the text area's value changes). The snapshot's save sheet is closed: a
/// sheet disables the window's commands whatever app is in front, so with
/// one open nothing is brought forward (see the sheet test below).
fn background_textedit() -> H {
    let h = H::new(&["finder", "textedit"]);
    assert_eq!(h.platform.frontmost_pid(), Some(FINDER));
    h.ax.with_tree(|t| {
        t.remove(SAVE_SHEET);
        t.set(BOLD, "AXEnabled", json!(false));
    });
    h.ax.on_perform(BOLD, "AXPress", |t| {
        t.set(TEXT_AREA, "AXValue", json!("**Dear Sam**"))
    });
    h.platform
        .set_since_user_input(Some(Duration::from_secs(5)));
    h
}

/// The app validates its menus when it comes to the front: Bold is enabled
/// exactly while TextEdit is frontmost.
fn validates_in_front(h: &H) {
    let ax = h.ax.clone();
    h.platform
        .on_activate(move |pid| ax.with_tree(|t| t.set(BOLD, "AXEnabled", json!(pid == TEXTEDIT))));
}

fn bold(e: &impl fm_proto::handler::EngineApi) -> fm_proto::handler::EngineResult {
    call(
        e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "Format > Font > Bold"}),
    )
}

fn pressed_bold(h: &H) -> bool {
    h.ax.performs().contains(&(BOLD, "AXPress".to_string()))
}

#[test]
fn a_disabled_item_in_the_background_is_pressed_in_front_then_focus_goes_back() {
    let h = background_textedit();
    validates_in_front(&h);
    let e = h.engine();
    let r = bold(&e);
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(
        t.starts_with("Picked menu item \"Format > Font > Bold\" in TextEdit by AX press."),
        "{t}"
    );
    assert!(
        t.contains("Note: brought TextEdit forward for this step, then returned to Finder."),
        "{t}"
    );
    // The change is the press's, not the activation's.
    assert!(t.contains("Verified"), "{t}");
    assert!(!t.contains("frontmost app changed"), "{t}");
    assert_eq!(h.platform.activated(), vec![TEXTEDIT, FINDER]);
    assert_eq!(h.platform.frontmost_pid(), Some(FINDER));
    assert!(pressed_bold(&h));
    assert_eq!(r.audit.verdict, Some(VerdictCode::Verified));
    assert_eq!(r.audit.route.as_deref(), Some("ax-menu"));
    let a = r
        .audit
        .activation
        .expect("the audit records the activation");
    assert_eq!(a.outcome, ActivationOutcome::BroughtForward);
    assert_eq!(a.app, "TextEdit");
    assert_eq!(a.previous.as_deref(), Some("Finder"));
    assert!(a.returned);
    assert_eq!(a.idle_ms, Some(5000));
}

#[test]
fn while_the_user_is_active_nothing_is_brought_forward() {
    let h = background_textedit();
    validates_in_front(&h);
    h.platform
        .set_since_user_input(Some(Duration::from_millis(340)));
    let e = h.engine();
    let r = bold(&e);
    let t = &r.output.text;
    assert!(t.starts_with("Error [needs_foreground]: the menu item \"Format > Font > Bold\" is disabled in TextEdit, and TextEdit is in the background"), "{t}");
    assert!(
        t.contains("The user is using the mouse or keyboard (last input 0.3 s ago), so Familiar for Mac did not bring TextEdit forward; it does that only after 2 s without input."),
        "{t}"
    );
    assert!(t.contains("retry in a few seconds"), "{t}");
    assert!(h.platform.activated().is_empty());
    assert_eq!(h.platform.frontmost_pid(), Some(FINDER));
    assert!(!pressed_bold(&h));
    let a = r.audit.activation.expect("audited");
    assert_eq!(a.outcome, ActivationOutcome::UserActive);
    assert_eq!(a.idle_ms, Some(340));
    assert!(!a.returned);
    assert_eq!(r.audit.target.map(|t| t.pid), Some(TEXTEDIT));
}

/// Settings for the engine: the default refused list plus activation rules.
struct Rules(ActivationRules);

impl Refusals for Rules {
    fn check(&self, t: &TargetIdentity) -> Option<RefusalReason> {
        RefusedRules::defaults().check(t)
    }
    fn activation(&self) -> ActivationRules {
        self.0
    }
}

fn engine_with_rules(
    h: &H,
    rules: ActivationRules,
) -> Engine<FakeAx, FakePlatform, fm_ax_api::fake::FakeClock> {
    Engine::with_config(
        h.ax.clone(),
        h.platform.clone(),
        h.clock.clone(),
        Arc::new(Rules(rules)),
        H::config(),
    )
}

#[test]
fn the_setting_never_turns_it_off() {
    let h = background_textedit();
    validates_in_front(&h);
    let e = engine_with_rules(
        &h,
        ActivationRules {
            activation: Activation::Never,
            ..ActivationRules::default()
        },
    );
    let r = bold(&e);
    let t = &r.output.text;
    assert!(t.starts_with("Error [needs_foreground]: "), "{t}");
    assert!(
        t.contains("turned off in Familiar for Mac's settings (activation: never)"),
        "{t}"
    );
    assert!(h.platform.activated().is_empty());
    assert!(!pressed_bold(&h));
    assert_eq!(
        r.audit.activation.map(|a| a.outcome),
        Some(ActivationOutcome::Off)
    );
}

#[test]
fn the_idle_threshold_comes_from_the_settings() {
    let h = background_textedit();
    validates_in_front(&h);
    h.platform
        .set_since_user_input(Some(Duration::from_secs(5)));
    let e = engine_with_rules(
        &h,
        ActivationRules {
            activation: Activation::Allow,
            user_idle_ms: 10_000,
        },
    );
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "Format > Font > Bold"}),
        ErrorCode::NeedsForeground,
    );
    assert!(t.contains("only after 10 s without input"), "{t}");
    assert!(h.platform.activated().is_empty());
}

#[test]
fn a_platform_that_cannot_tell_keeps_the_disabled_error() {
    let h = background_textedit();
    validates_in_front(&h);
    h.platform.set_since_user_input(None);
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "Format > Font > Bold"}),
        ErrorCode::MenuItemDisabled,
    );
    assert!(
        t.starts_with("Error [menu_item_disabled]: the menu item \"Format > Font > Bold\" is disabled in TextEdit."),
        "{t}"
    );
    assert!(h.platform.activated().is_empty());
}

#[test]
fn an_app_already_in_front_is_not_activated_again() {
    let h = H::new(&["textedit", "finder"]);
    h.platform
        .set_since_user_input(Some(Duration::from_secs(5)));
    h.platform.on_activate(|_| {});
    let e = h.engine();
    fails(
        &e,
        &ctx("s1"),
        "mac_menu",
        json!({"app": "TextEdit", "path": "File > Revert To"}),
        ErrorCode::MenuItemDisabled,
    );
    assert!(h.platform.activated().is_empty());
}

#[test]
fn an_enabled_item_never_activates() {
    let h = background_textedit();
    validates_in_front(&h);
    h.ax.with_tree(|t| t.set(BOLD, "AXEnabled", json!(true)));
    let e = h.engine();
    let r = bold(&e);
    assert!(!r.output.is_error, "{}", r.output.text);
    assert!(h.platform.activated().is_empty());
    assert!(r.audit.activation.is_none());
    assert!(!r.output.text.contains("brought"), "{}", r.output.text);
}

#[test]
fn an_item_still_disabled_in_front_fails_after_a_bounded_wait_and_focus_goes_back() {
    let h = background_textedit();
    // Comes forward, but the item stays disabled (it needs a selection).
    h.platform.on_activate(|_| {});
    let e = h.engine();
    let start = h.now();
    let r = bold(&e);
    let t = &r.output.text;
    assert!(
        t.starts_with("Error [menu_item_disabled]: the menu item \"Format > Font > Bold\" is disabled in TextEdit, also with TextEdit in front."),
        "{t}"
    );
    assert!(
        t.contains("Note: brought TextEdit forward for this step, then returned to Finder."),
        "{t}"
    );
    let waited = h.now() - start;
    assert!(
        waited >= Duration::from_secs(1) && waited < Duration::from_secs(2),
        "{waited:?}"
    );
    assert_eq!(h.platform.activated(), vec![TEXTEDIT, FINDER]);
    assert_eq!(h.platform.frontmost_pid(), Some(FINDER));
    assert!(!pressed_bold(&h));
    let a = r.audit.activation.expect("audited");
    assert_eq!(a.outcome, ActivationOutcome::BroughtForward);
    assert!(a.returned);
}

#[test]
fn when_the_system_declines_accessibility_brings_the_app_forward_and_back() {
    let h = background_textedit();
    h.platform.set_activate_result(Err("declined".into()));
    // AXFrontmost on the app elements: TextEdit is 1, Finder 2001.
    let p = h.platform.clone();
    h.ax.on_set(1, "AXFrontmost", move |t, _| {
        p.set_frontmost(Some(TEXTEDIT));
        t.set(BOLD, "AXEnabled", json!(true));
    });
    let p = h.platform.clone();
    h.ax.on_set(2001, "AXFrontmost", move |t, _| {
        p.set_frontmost(Some(FINDER));
        t.set(BOLD, "AXEnabled", json!(false));
    });
    let e = h.engine();
    let r = bold(&e);
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(
        t.contains("Note: brought TextEdit forward for this step, then returned to Finder."),
        "{t}"
    );
    let fronts: Vec<u64> =
        h.ax.sets()
            .into_iter()
            .filter(|(_, a, _)| a == "AXFrontmost")
            .map(|(id, _, _)| id)
            .collect();
    assert_eq!(fronts, vec![1, 2001]);
    assert_eq!(h.platform.activated(), vec![TEXTEDIT, FINDER]);
    assert_eq!(h.platform.frontmost_pid(), Some(FINDER));
    assert!(pressed_bold(&h));
}

#[test]
fn when_nothing_brings_the_app_forward_the_step_says_so() {
    let h = background_textedit();
    h.platform.set_activate_result(Err("declined".into()));
    let e = h.engine();
    let r = bold(&e);
    let t = &r.output.text;
    assert!(t.starts_with("Error [needs_foreground]: "), "{t}");
    assert!(
        t.contains("asked to bring TextEdit forward for this step, but macOS did not."),
        "{t}"
    );
    assert!(!pressed_bold(&h));
    assert_eq!(h.platform.frontmost_pid(), Some(FINDER));
    assert_eq!(
        r.audit.activation.map(|a| a.outcome),
        Some(ActivationOutcome::Refused)
    );
}

#[test]
fn focus_is_left_where_the_user_moved_it_meanwhile() {
    let mut h = background_textedit();
    validates_in_front(&h);
    h.load("fixture_form", false);
    // The user clicks the fixture while Bold runs.
    let p = h.platform.clone();
    h.ax.on_perform(BOLD, "AXPress", move |t| {
        t.set(TEXT_AREA, "AXValue", json!("**Dear Sam**"));
        p.set_frontmost(Some(700));
    });
    let e = h.engine();
    let r = bold(&e);
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(
        t.contains("Note: brought TextEdit forward for this step; Familiar Fixture came to the front meanwhile, so focus was left there."),
        "{t}"
    );
    assert_eq!(h.platform.activated(), vec![TEXTEDIT]);
    assert_eq!(h.platform.frontmost_pid(), Some(700));
    let a = r.audit.activation.expect("audited");
    assert!(!a.returned);
}

#[test]
fn a_disabled_menu_item_ref_is_pressed_in_front_too() {
    let h = background_textedit();
    // An open menu in the window (a pop-up's or a context menu) whose Paste
    // item is disabled while TextEdit is in the background; no sheet.
    h.ax.with_tree(|t| t.remove(9));
    h.ax.with_tree(|t| {
        t.add_child(
            2,
            SnapNode::new(900, "AXMenu")
                .attr("AXFrame", json!([700.0, 300.0, 120.0, 40.0]))
                .child(
                    SnapNode::new(901, "AXMenuItem")
                        .attr("AXTitle", json!("Paste"))
                        .attr("AXEnabled", json!(false))
                        .attr("AXFrame", json!([700.0, 300.0, 120.0, 20.0]))
                        .action("AXPress"),
                ),
        )
        .unwrap();
    });
    let ax = h.ax.clone();
    h.platform
        .on_activate(move |pid| ax.with_tree(|t| t.set(901, "AXEnabled", json!(pid == TEXTEDIT))));
    h.ax.on_perform(901, "AXPress", |t| {
        t.set(TEXT_AREA, "AXValue", json!("pasted"))
    });
    let e = h.engine();
    let c = ctx("s1");
    let read = ok(
        &e,
        &c,
        "mac_read",
        json!({"app": "TextEdit", "filter": "all"}),
    );
    let paste = ref_of(&read, "\"Paste\"");
    let r = call(&e, &c, "mac_press", json!({"ref": paste}));
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(
        t.contains("Note: brought TextEdit forward for this step, then returned to Finder."),
        "{t}"
    );
    assert!(t.contains("Verified"), "{t}");
    assert_eq!(h.platform.activated(), vec![TEXTEDIT, FINDER]);
    assert_eq!(
        r.audit.activation.map(|a| a.outcome),
        Some(ActivationOutcome::BroughtForward)
    );
    // While the user is active, the press is refused before anything moves.
    h.platform
        .set_since_user_input(Some(Duration::from_millis(100)));
    let t = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": paste}),
        ErrorCode::NeedsForeground,
    );
    assert!(
        t.contains("is disabled in TextEdit, and TextEdit is in the background"),
        "{t}"
    );
    assert_eq!(h.platform.activated().len(), 2);
}

#[test]
fn a_disabled_button_is_left_alone() {
    let h = background_textedit();
    h.platform.on_activate(|_| {});
    h.ax.with_tree(|t| t.remove(9));
    h.ax.with_tree(|t| t.set(4, "AXEnabled", json!(false)));
    let e = h.engine();
    let c = ctx("s1");
    let read = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let b = ref_of(&read, "button \"Bold\"");
    let r = call(&e, &c, "mac_press", json!({"ref": b}));
    assert!(
        r.output.text.starts_with("Pressed button \"Bold\""),
        "{}",
        r.output.text
    );
    assert!(h.platform.activated().is_empty(), "{}", r.output.text);
    assert!(r.audit.activation.is_none());
}

#[test]
fn the_wait_is_configurable() {
    let h = background_textedit();
    h.platform.on_activate(|_| {});
    let e = h.engine_with(EngineConfig {
        activate_wait: Duration::from_millis(200),
        ..H::config()
    });
    let start = h.now();
    let r = bold(&e);
    assert!(r.output.is_error);
    assert!(
        h.now() - start < Duration::from_secs(1),
        "{:?}",
        h.now() - start
    );
}

#[test]
fn a_request_macos_takes_but_honours_late_asks_for_the_previous_app_again() {
    let h = background_textedit();
    validates_in_front(&h);
    h.platform.set_activate_defers(true);
    let e = h.engine();
    let r = bold(&e);
    let t = &r.output.text;
    assert!(t.starts_with("Error [needs_foreground]: "), "{t}");
    assert!(t.contains("but macOS did not."), "{t}");
    assert!(
        t.contains(
            "In case the request lands late, Familiar for Mac asked macOS to keep Finder in front."
        ),
        "{t}"
    );
    // TextEdit was asked for, then Finder after it, so Finder wins.
    assert_eq!(h.platform.activated(), vec![TEXTEDIT, FINDER]);
    assert!(!pressed_bold(&h));
    assert_eq!(
        r.audit.activation.map(|a| a.outcome),
        Some(ActivationOutcome::Refused)
    );
}

#[test]
fn nothing_is_brought_forward_over_a_refused_app_or_secure_input() {
    // A password manager in front: the user may be typing a password.
    let mut h = background_textedit();
    validates_in_front(&h);
    h.load("fixture_form", false);
    let mut pm = h
        .platform
        .running_apps()
        .into_iter()
        .find(|a| a.pid == 700)
        .unwrap();
    pm.bundle_id = Some("com.1password.1password".into());
    pm.name = "1Password".into();
    h.platform.add_app(pm);
    h.platform.set_frontmost(Some(700));
    let e = h.engine();
    let r = bold(&e);
    let t = &r.output.text;
    assert!(t.starts_with("Error [needs_foreground]: "), "{t}");
    assert!(
        t.contains("1Password is in front, and Familiar for Mac never acts in it"),
        "{t}"
    );
    assert!(h.platform.activated().is_empty());
    assert_eq!(
        r.audit.activation.map(|a| a.outcome),
        Some(ActivationOutcome::Guarded)
    );
    // Secure input on (here: the lock screen): the same.
    let h = background_textedit();
    validates_in_front(&h);
    h.platform
        .set_secure_input(fm_ax_api::SecureInput::On(Some(426)));
    let e = h.engine();
    let r = bold(&e);
    let t = &r.output.text;
    assert!(t.contains("Secure input is on"), "{t}");
    assert!(h.platform.activated().is_empty());
    assert!(!pressed_bold(&h));
}

#[test]
fn input_after_the_app_came_forward_stops_the_press_and_keeps_focus_where_it_is() {
    let h = background_textedit();
    // The user starts typing just as TextEdit comes forward.
    let ax = h.ax.clone();
    let p = h.platform.clone();
    h.platform.on_activate(move |pid| {
        ax.with_tree(|t| t.set(BOLD, "AXEnabled", json!(pid == TEXTEDIT)));
        p.set_since_user_input(Some(Duration::from_millis(100)));
    });
    let e = h.engine();
    let r = bold(&e);
    let t = &r.output.text;
    assert!(t.starts_with("Error [needs_foreground]: the user started using the mouse or keyboard after TextEdit was brought forward"), "{t}");
    assert!(
        t.contains("the user gave input 0.1 s ago, so focus was left on TextEdit rather than switched back to Finder under their hands"),
        "{t}"
    );
    assert!(!pressed_bold(&h));
    assert_eq!(h.platform.activated(), vec![TEXTEDIT]);
    let a = r.audit.activation.expect("audited");
    assert!(!a.returned);
}

#[test]
fn input_during_the_step_leaves_focus_on_the_app() {
    let h = background_textedit();
    validates_in_front(&h);
    let p = h.platform.clone();
    h.ax.on_perform(BOLD, "AXPress", move |t| {
        t.set(TEXT_AREA, "AXValue", json!("**Dear Sam**"));
        p.set_since_user_input(Some(Duration::from_millis(300)));
    });
    let e = h.engine();
    let r = bold(&e);
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(pressed_bold(&h));
    assert!(t.contains("so focus was left on TextEdit"), "{t}");
    assert_eq!(h.platform.activated(), vec![TEXTEDIT]);
}

#[test]
fn a_hidden_app_is_hidden_again_after_its_step() {
    let h = background_textedit();
    validates_in_front(&h);
    h.platform.set_hidden(TEXTEDIT, true);
    let e = h.engine();
    let r = bold(&e);
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(
        t.contains("Note: brought TextEdit forward for this step, then returned to Finder, and TextEdit was hidden again as it was before."),
        "{t}"
    );
    assert_eq!(h.platform.hide_requests(), vec![TEXTEDIT]);
    assert!(h.platform.is_hidden(TEXTEDIT));
    assert_eq!(h.platform.frontmost_pid(), Some(FINDER));
    // An app that was not hidden is not hidden afterwards.
    let h = background_textedit();
    validates_in_front(&h);
    let e = h.engine();
    assert!(!bold(&e).output.is_error);
    assert!(h.platform.hide_requests().is_empty());
}
