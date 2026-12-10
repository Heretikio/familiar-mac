//! Take-over (DESIGN 8.2, M3) on FakeAx and FakePlatform: the gate, the
//! ask, the lease and `takeover_busy`, the indicator, the user-active guard
//! (and Familiar's own posts within 100 ms), the stop key, the release of
//! every key and button on every exit path (an error, a failed post, a
//! panic, a crash recovered at the next start), and the front and cursor
//! given back. Nothing here posts a real event.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use fm_ax_api::capture::Display;
use fm_ax_api::fake::{FakeAx, FakeClock, FakePlatform};
use fm_ax_api::global::{GlobalEvent, Held, KEY_COMMAND};
use fm_ax_api::mouse::{MouseButton, MouseKind};
use fm_ax_api::{Rect, SecureInput};
use fm_engine::{Engine, EngineConfig};
use fm_proto::approval::TakeoverGate;
use fm_proto::audit::Mode;
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{EngineApi, TakeoverShown, TakeoverWatch};
use fm_proto::ids::SessionId;
use serde_json::json;

const SAFARI: i32 = 77;
const CANVAS: i32 = 900;

/// The indicator as a list: the app shown, or `None` when it went.
#[derive(Default)]
struct Watch(Mutex<Vec<Option<String>>>);

impl TakeoverWatch for Watch {
    fn changed(&self, shown: Option<&TakeoverShown>) {
        self.0
            .lock()
            .unwrap()
            .push(shown.map(|s| format!("{} / {}", s.client, s.app)));
    }
}

impl Watch {
    fn seen(&self) -> Vec<Option<String>> {
        self.0.lock().unwrap().clone()
    }
}

/// The Sketch Pad canvas with Safari in front, the user idle for 10 s, the
/// cursor at (5, 5), and a platform that can post globally and activate.
fn setup() -> H {
    setup_with(&["pixels_canvas"])
}

fn setup_with(names: &[&str]) -> H {
    let mut h = H::new(names);
    h.platform.set_displays(vec![Display {
        id: 1,
        frame: Rect::new(0.0, 0.0, 1512.0, 982.0),
        scale: 2.0,
        main: true,
    }]);
    h.platform.set_screen_capture_allowed(true);
    h.add_plain_app(SAFARI, "com.apple.Safari", "Safari", None);
    h.platform.set_frontmost(Some(SAFARI));
    h.platform.set_can_post_global(true);
    h.platform.set_activate_result(Ok(()));
    h.platform
        .set_since_user_input(Some(Duration::from_secs(10)));
    h.platform.set_cursor(Some((5.0, 5.0)));
    // Pid-posted clicks reach the app but change nothing (the background
    // did not work), so a call needs take-over.
    h.platform.on_mouse(|_, _| {});
    h
}

/// Global clicks reach the canvas: its label counts them.
fn canvas_reacts(h: &H) {
    let ax = h.ax.clone();
    h.platform.on_global(move |ev| {
        if let GlobalEvent::Mouse(m) = ev
            && m.kind == MouseKind::Up
        {
            ax.with_tree(|t| t.set(9005, "AXValue", json!("Clicks: 1")));
        }
    });
}

fn engine(h: &H, rules: Arc<GateRules>) -> Engine<FakeAx, FakePlatform, FakeClock> {
    h.engine_gate_with(rules, H::config())
}

fn allowed() -> Arc<GateRules> {
    Arc::new(GateRules::new(TakeoverGate::Allowed))
}

fn shot(e: &impl EngineApi, c: &fm_proto::handler::CallContext) {
    ok(
        e,
        c,
        "mac_computer",
        json!({"action": "screenshot", "window": "w9000"}),
    );
}

fn click_args() -> serde_json::Value {
    json!({"action": "left_click", "coordinate": [450, 400], "takeover": true})
}

/// Every key and button that went down came up again later.
fn balanced(evs: &[GlobalEvent]) {
    let mut held = Held::default();
    for e in evs {
        held.note(e);
    }
    assert!(held.is_empty(), "left down: {held:?} after {evs:?}");
}

#[test]
fn a_coordinate_click_takes_over_then_gives_the_front_and_the_cursor_back() {
    let h = setup();
    canvas_reacts(&h);
    let e = engine(&h, allowed());
    let w = Arc::new(Watch::default());
    e.set_takeover_watch(w.clone());
    let c = ctx("s1");
    shot(&e, &c);
    let r = call(&e, &c, "mac_computer", click_args());
    assert!(!r.output.is_error, "{}", r.output.text);
    let t = &r.output.text;
    assert!(
        t.starts_with(
            "Clicked (450, 400) in s1 in Sketch Pad (w9000) with the real mouse (take-over)."
        ),
        "{t}"
    );
    assert!(t.contains("Verified:"), "{t}");
    assert!(
        t.contains("took over the mouse and keyboard in Sketch Pad for this step, then gave the front back to Safari, and put the cursor back."),
        "{t}"
    );
    assert_eq!(r.audit.mode, Mode::Takeover);
    assert_eq!(r.audit.route.as_deref(), Some("takeover-mouse"));
    // The cursor moved to the point first, then down and up there.
    let evs = h.platform.global_posted();
    let kinds: Vec<MouseKind> = evs
        .iter()
        .map(|e| match e {
            GlobalEvent::Mouse(m) => {
                assert_eq!((m.x, m.y), (550.0, 450.0));
                assert_eq!(m.window, None);
                m.kind
            }
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        kinds,
        vec![MouseKind::Moved, MouseKind::Down, MouseKind::Up]
    );
    balanced(&evs);
    // Brought forward, then the front given back; the cursor put back.
    assert_eq!(h.platform.activated(), vec![CANVAS, SAFARI]);
    assert_eq!(frontmost(&h.platform), Some(SAFARI));
    assert_eq!(h.platform.warps(), vec![(5.0, 5.0)]);
    // The indicator showed for the step and went.
    assert_eq!(w.seen(), vec![Some("test / Sketch Pad".to_string()), None]);
    assert_eq!(e.takeover_holder(), None);
}

#[test]
fn the_setting_never_answers_needs_takeover_and_nothing_moves() {
    let h = setup();
    let e = engine(&h, Arc::new(GateRules::new(TakeoverGate::Never)));
    let c = ctx("s1");
    shot(&e, &c);
    let t = fails(
        &e,
        &c,
        "mac_computer",
        click_args(),
        ErrorCode::NeedsTakeover,
    );
    assert!(
        t.contains("take-over is off in Familiar for Mac's settings"),
        "{t}"
    );
    assert!(h.platform.global_posted().is_empty());
    assert!(h.platform.activated().is_empty());
    // A call without takeover gets no retry line while it is off.
    let t = fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click", "coordinate": [450, 400]}),
        ErrorCode::NeedsTakeover,
    );
    assert!(!t.contains("Retry with take-over:"), "{t}");
    // mac_context says it.
    let ctxt = ok(&e, &c, "mac_context", json!({}));
    assert!(ctxt.contains("background mode (take-over off)"), "{ctxt}");
}

#[test]
fn ask_first_asks_right_before_the_lease_and_a_denial_moves_nothing() {
    let h = setup();
    canvas_reacts(&h);
    let rules = Arc::new(GateRules::new(TakeoverGate::AskFirst));
    *rules.answer.lock().unwrap() = Err(ToolError::new(
        ErrorCode::Denied,
        "the user denied the take-over.",
    ));
    let e = engine(&h, rules.clone());
    let c = ctx("s1");
    shot(&e, &c);
    fails(&e, &c, "mac_computer", click_args(), ErrorCode::Denied);
    assert!(h.platform.global_posted().is_empty());
    assert!(h.platform.activated().is_empty());
    assert_eq!(e.takeover_holder(), None);
    let asks = rules.asks.lock().unwrap().clone();
    assert_eq!(asks.len(), 1);
    assert!(
        asks[0].starts_with("Sketch Pad: click at (450, 400) in s1 in Sketch Pad"),
        "{asks:?}"
    );
    // Allowed once: the step runs.
    *rules.answer.lock().unwrap() = Ok(());
    ok(&e, &c, "mac_computer", click_args());
    assert_eq!(rules.asks.lock().unwrap().len(), 2, "each take-over asks");
    balanced(&h.platform.global_posted());
    let ctxt = ok(&e, &c, "mac_context", json!({}));
    assert!(
        ctxt.contains("background mode (take-over asks first)"),
        "{ctxt}"
    );
}

/// A settings store with the gate at AskFirst that does not override the
/// ask (no prompts in this build): the trait's default refuses.
struct AskWithoutPrompts(fm_proto::policy::RefusedRules);

impl fm_proto::handler::Refusals for AskWithoutPrompts {
    fn check(
        &self,
        t: &fm_proto::policy::TargetIdentity,
    ) -> Option<fm_proto::policy::RefusalReason> {
        self.0.check(t)
    }
    fn takeover_gate(&self) -> TakeoverGate {
        TakeoverGate::AskFirst
    }
}

#[test]
fn without_prompts_ask_first_refuses_and_the_default_gate_is_never() {
    let h = setup();
    let e = Engine::with_config(
        h.ax.clone(),
        h.platform.clone(),
        h.clock.clone(),
        Arc::new(AskWithoutPrompts(fm_proto::policy::RefusedRules::defaults())),
        H::config(),
    );
    let c = ctx("s1");
    shot(&e, &c);
    let t = fails(
        &e,
        &c,
        "mac_computer",
        click_args(),
        ErrorCode::PermissionRequired,
    );
    assert!(t.contains("cannot ask yet"), "{t}");
    assert!(h.platform.global_posted().is_empty());
    // The trait's default gate (RefusedRules, no settings) is Never.
    let d = h.engine();
    shot(&d, &c);
    let t = fails(
        &d,
        &c,
        "mac_computer",
        click_args(),
        ErrorCode::NeedsTakeover,
    );
    assert!(t.contains("is off"), "{t}");
}

#[test]
fn with_take_over_on_the_needs_takeover_answer_ends_with_the_exact_retry() {
    let c = ctx("s1");
    // A press of plain text (no accessibility action) in the fixture form.
    let h2 = setup_with(&["fixture_form"]);
    let e2 = engine(&h2, allowed());
    let f = ok(
        &e2,
        &c,
        "mac_find",
        json!({"query": "status", "app": "Familiar Fixture"}),
    );
    let status = ref_of(&f, "text \"Status: ready\"");
    let t = fails(
        &e2,
        &c,
        "mac_press",
        json!({"ref": status}),
        ErrorCode::NeedsTakeover,
    );
    assert!(
        t.ends_with(&format!(
            "Retry with take-over: mac_press {{\"ref\":\"{status}\",\"takeover\":true}}"
        )),
        "{t}"
    );
    // The retry clicks the centre of the text with the real mouse.
    let t = ok(
        &e2,
        &c,
        "mac_press",
        json!({"ref": status, "takeover": true}),
    );
    assert!(
        t.starts_with(&format!(
            "Clicked text \"Status: ready\" [{status}] in Familiar Fixture (w7001) with the real mouse (take-over)."
        )),
        "{t}"
    );
    let evs = h2.platform.global_posted();
    assert!(
        matches!(
            evs[1],
            GlobalEvent::Mouse(m) if m.kind == MouseKind::Down && (m.x, m.y) == (220.0, 435.0)
        ),
        "{evs:?}"
    );
    balanced(&evs);
}

#[test]
fn real_input_during_take_over_stops_it_with_user_active_and_releases_the_button() {
    let h = setup();
    let p = h.platform.clone();
    // The user grabs the mouse right after the button went down: input
    // 300 ms ago is long before any of Familiar's own posts.
    h.platform.on_global(move |ev| {
        if let GlobalEvent::Mouse(m) = ev
            && m.kind == MouseKind::Down
        {
            p.set_since_user_input(Some(Duration::from_millis(300)));
        }
    });
    let e = engine(&h, allowed());
    let w = Arc::new(Watch::default());
    e.set_takeover_watch(w.clone());
    let c = ctx("s1");
    shot(&e, &c);
    let t = fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click_drag", "start_coordinate": [100, 100], "coordinate": [450, 400], "takeover": true}),
        ErrorCode::UserActive,
    );
    assert!(t.contains("the user wins"), "{t}");
    let evs = h.platform.global_posted();
    // Moved, Down, then the guard stopped it; the button came up anyway.
    assert!(matches!(evs.last(), Some(GlobalEvent::Mouse(m)) if m.kind == MouseKind::Up));
    assert!(
        !evs.iter()
            .any(|e| matches!(e, GlobalEvent::Mouse(m) if m.kind == MouseKind::Dragged)),
        "{evs:?}"
    );
    balanced(&evs);
    // Never under the user's hands: no front given back, no cursor moved.
    assert!(h.platform.warps().is_empty());
    assert_eq!(frontmost(&h.platform), Some(CANVAS));
    assert_eq!(w.seen().last(), Some(&None));
    assert_eq!(e.takeover_holder(), None);
}

#[test]
fn input_within_100_ms_of_familiars_own_posts_is_not_taken_for_the_user() {
    let h = setup();
    let p = h.platform.clone();
    // As if our own posts reset the HID idle counter: input "now" after
    // every event.
    h.platform
        .on_global(move |_| p.set_since_user_input(Some(Duration::ZERO)));
    let e = engine(&h, allowed());
    let c = ctx("s1");
    shot(&e, &c);
    let r = call(
        &e,
        &c,
        "mac_computer",
        json!({"action": "double_click", "coordinate": [450, 400], "takeover": true}),
    );
    assert!(!r.output.is_error, "{}", r.output.text);
    let evs = h.platform.global_posted();
    assert_eq!(evs.len(), 5, "moved, then two downs and ups: {evs:?}");
    balanced(&evs);
}

#[test]
fn the_user_active_before_the_start_moves_nothing() {
    let h = setup();
    h.platform
        .set_since_user_input(Some(Duration::from_millis(800)));
    let e = engine(&h, allowed());
    let c = ctx("s1");
    shot(&e, &c);
    let t = fails(&e, &c, "mac_computer", click_args(), ErrorCode::UserActive);
    assert!(t.contains("Nothing was moved"), "{t}");
    assert!(h.platform.global_posted().is_empty());
    assert!(h.platform.activated().is_empty());
    // A platform that cannot tell never takes over.
    h.platform.set_since_user_input(None);
    let t = fails(
        &e,
        &c,
        "mac_computer",
        click_args(),
        ErrorCode::NeedsTakeover,
    );
    assert!(
        t.contains("cannot tell whether the user is using the Mac"),
        "{t}"
    );
}

#[test]
fn secure_input_or_a_refused_app_in_front_refuses_before_anything_moves() {
    let mut h = setup();
    h.platform.set_secure_input(SecureInput::On(None));
    let e = engine(&h, allowed());
    let c = ctx("s1");
    shot(&e, &c);
    fails(
        &e,
        &c,
        "mac_computer",
        click_args(),
        ErrorCode::SecureInputActive,
    );
    h.platform.set_secure_input(SecureInput::Off);
    h.add_plain_app(55, "com.1password.1password", "1Password", None);
    h.platform.set_frontmost(Some(55));
    let t = fails(
        &e,
        &c,
        "mac_computer",
        click_args(),
        ErrorCode::NeedsForeground,
    );
    assert!(t.contains("1Password is in front"), "{t}");
    assert!(h.platform.global_posted().is_empty());
    assert!(h.platform.activated().is_empty());
}

#[test]
fn a_window_of_another_app_on_top_at_the_point_is_never_clicked() {
    let mut h = setup();
    let e = engine(&h, allowed());
    let c = ctx("s1");
    shot(&e, &c);
    // A Notes window comes on top of the canvas at the point.
    h.add_plain_app(
        66,
        "com.apple.Notes",
        "Notes",
        Some(Rect::new(500.0, 400.0, 200.0, 200.0)),
    );
    let t = fails(
        &e,
        &c,
        "mac_computer",
        click_args(),
        ErrorCode::NeedsForeground,
    );
    assert!(t.contains("a window of Notes covers"), "{t}");
    assert!(
        h.platform.global_posted().is_empty(),
        "{:?}",
        h.platform.global_posted()
    );
}

#[test]
fn a_second_session_waits_for_the_lease_then_gets_takeover_busy() {
    let h = setup();
    let e = engine(&h, allowed());
    let c = ctx("s1");
    shot(&e, &c);
    let other = SessionId::new("s2").unwrap();
    e.hold_takeover_for_test(&other, "Sketch Pad");
    let start = h.now();
    let t = fails(
        &e,
        &c,
        "mac_computer",
        click_args(),
        ErrorCode::TakeoverBusy,
    );
    assert!(t.contains("another agent session"), "{t}");
    assert!(h.now().duration_since(start) >= Duration::from_secs(10));
    assert!(h.platform.global_posted().is_empty());
    assert_eq!(e.takeover_holder(), Some(other));
}

#[test]
fn the_stop_key_stops_a_take_over_before_its_next_event() {
    let h = setup();
    let e = Arc::new(engine(&h, allowed()));
    let weak = Arc::downgrade(&e);
    h.platform.on_global(move |ev| {
        if let GlobalEvent::Mouse(m) = ev
            && m.kind == MouseKind::Down
            && let Some(e) = weak.upgrade()
        {
            e.stop_takeover();
        }
    });
    let c = ctx("s1");
    shot(&*e, &c);
    let t = fails(&*e, &c, "mac_computer", click_args(), ErrorCode::Paused);
    assert!(t.contains("the user stopped the take-over"), "{t}");
    let evs = h.platform.global_posted();
    balanced(&evs);
    assert_eq!(evs.len(), 3, "moved, down, then the release: {evs:?}");
    assert_eq!(e.takeover_holder(), None);
}

#[test]
fn a_failed_post_still_brings_every_key_up() {
    let h2 = setup_with(&["textedit"]);
    h2.ax.with_tree(|t| t.remove(9));
    h2.platform.fail_global_from(Some(2));
    h2.platform.set_post_result(Ok(()));
    let e = engine(&h2, allowed());
    let c = ctx("s1");
    // shift+x (text the field ignores in the background): shift down, x
    // down, then the x up fails, and so does every later post.
    let t = fails(
        &e,
        &c,
        "mac_key",
        json!({"text": "shift+x", "app": "TextEdit", "takeover": true}),
        ErrorCode::NeedsTakeover,
    );
    assert!(t.contains("could not be posted"), "{t}");
    let evs = h2.platform.global_posted();
    // The x up and the shift up were still sent (each recorded, though the
    // platform failed them), so nothing is left down.
    balanced(&evs);
    assert_eq!(evs.len(), 5, "{evs:?}");
}

#[test]
fn a_panic_mid_take_over_still_brings_every_key_and_button_up() {
    let h = setup();
    let dir = scratch("panic");
    let file = dir.join(fm_engine::TAKEOVER_PRESSED_FILE);
    let once = Arc::new(Mutex::new(true));
    let o = once.clone();
    h.platform.on_global(move |ev| {
        if let GlobalEvent::Mouse(m) = ev
            && m.kind == MouseKind::Down
            && std::mem::replace(&mut *o.lock().unwrap(), false)
        {
            panic!("the app fell over");
        }
    });
    let e = h.engine_gate_with(
        allowed(),
        EngineConfig {
            takeover_pressed: Some(file.clone()),
            ..H::config()
        },
    );
    let w = Arc::new(Watch::default());
    e.set_takeover_watch(w.clone());
    let c = ctx("s1");
    shot(&e, &c);
    fails(&e, &c, "mac_computer", click_args(), ErrorCode::Internal);
    let evs = h.platform.global_posted();
    balanced(&evs);
    assert!(!file.exists(), "the pressed file is removed");
    assert_eq!(e.takeover_holder(), None);
    assert_eq!(w.seen().last(), Some(&None));
}

#[test]
fn what_is_down_is_on_disk_before_it_goes_down_and_a_crash_is_cleaned_up_at_start() {
    let h = setup();
    let dir = scratch("pressed");
    let file = dir.join(fm_engine::TAKEOVER_PRESSED_FILE);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (f2, s2) = (file.clone(), seen.clone());
    h.platform.on_global(move |ev| {
        if Held::is_down(ev) {
            s2.lock()
                .unwrap()
                .push(std::fs::read_to_string(&f2).unwrap_or_default());
        }
    });
    let cfg = EngineConfig {
        takeover_pressed: Some(file.clone()),
        ..H::config()
    };
    let e = h.engine_gate_with(allowed(), cfg.clone());
    let c = ctx("s1");
    shot(&e, &c);
    ok(&e, &c, "mac_computer", click_args());
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let held: Held = serde_json::from_str(&seen[0]).unwrap();
    assert_eq!(held.buttons.len(), 1, "{held:?}");
    assert!(!file.exists());
    // A crash left cmd and the left button down: the next start brings
    // them up and removes the file.
    let left = Held {
        keys: vec![KEY_COMMAND],
        buttons: vec![fm_ax_api::global::HeldButton {
            button: MouseButton::Left.into(),
            x: 10.0,
            y: 20.0,
        }],
    };
    std::fs::write(&file, serde_json::to_string(&left).unwrap()).unwrap();
    let before = h.platform.global_posted().len();
    let e2 = h.engine_gate_with(allowed(), cfg);
    let line = e2.recover_takeover().expect("a log line");
    assert!(
        line.contains("brought up 1 key(s) and 1 button(s)"),
        "{line}"
    );
    let evs = h.platform.global_posted()[before..].to_vec();
    assert_eq!(evs.len(), 2, "{evs:?}");
    assert!(matches!(evs[0], GlobalEvent::Mouse(m) if m.kind == MouseKind::Up));
    assert!(matches!(
        evs[1],
        GlobalEvent::Key {
            code: KEY_COMMAND,
            down: false,
            ..
        }
    ));
    assert!(!file.exists());
    assert_eq!(e2.recover_takeover(), None, "nothing left");
}

#[test]
fn a_batch_holds_the_lease_until_it_ends() {
    let h = setup();
    canvas_reacts(&h);
    let e = engine(&h, allowed());
    let w = Arc::new(Watch::default());
    e.set_takeover_watch(w.clone());
    let c = ctx("s1");
    shot(&e, &c);
    e.batch_started(&c);
    let t = ok(&e, &c, "mac_computer", click_args());
    assert!(t.contains("stays on until the batch ends"), "{t}");
    assert_eq!(e.takeover_holder(), Some(SessionId::new("s1").unwrap()));
    assert_eq!(frontmost(&h.platform), Some(CANVAS), "not given back yet");
    ok(&e, &c, "mac_computer", click_args());
    // One indicator for the whole batch.
    assert_eq!(w.seen(), vec![Some("test / Sketch Pad".to_string())]);
    // Another session waits for the batch.
    fails(
        &e,
        &ctx("s2"),
        "mac_computer",
        click_args(),
        ErrorCode::TakeoverBusy,
    );
    e.batch_ended(&c);
    assert_eq!(e.takeover_holder(), None);
    assert_eq!(frontmost(&h.platform), Some(SAFARI));
    assert_eq!(w.seen().last(), Some(&None));
    balanced(&h.platform.global_posted());
}

#[test]
fn the_restore_setting_off_leaves_the_front_and_the_cursor() {
    let h = setup();
    let rules = allowed();
    *rules.restore.lock().unwrap() = false;
    let e = engine(&h, rules);
    let c = ctx("s1");
    shot(&e, &c);
    let t = ok(&e, &c, "mac_computer", click_args());
    assert!(
        t.contains("took over the mouse and keyboard in Sketch Pad for this step."),
        "{t}"
    );
    assert_eq!(frontmost(&h.platform), Some(CANVAS));
    assert!(h.platform.warps().is_empty());
}

#[test]
fn mac_key_with_take_over_presses_real_modifier_keys_around_the_key() {
    let h = setup_with(&["textedit"]);
    h.ax.with_tree(|t| t.remove(9));
    h.platform.set_post_result(Ok(()));
    let e = engine(&h, allowed());
    let c = ctx("s1");
    // Background text keys change nothing: needs_takeover with the retry.
    let t = fails(
        &e,
        &c,
        "mac_key",
        json!({"text": "x", "app": "TextEdit"}),
        ErrorCode::NeedsTakeover,
    );
    assert!(
        t.ends_with(
            r#"Retry with take-over: mac_key {"app":"TextEdit","takeover":true,"text":"x"}"#
        ),
        "{t}"
    );
    let r = call(
        &e,
        &c,
        "mac_key",
        json!({"text": "cmd+s", "app": "TextEdit", "takeover": true}),
    );
    // The background keys go first and change nothing visible (No change
    // is not a failure for a shortcut), so no take-over happens.
    assert!(!r.output.is_error, "{}", r.output.text);
    assert!(h.platform.global_posted().is_empty());
    // Text keys the field ignores go to take-over.
    let r = call(
        &e,
        &c,
        "mac_key",
        json!({"text": "shift+x", "app": "TextEdit", "takeover": true}),
    );
    assert!(!r.output.is_error, "{}", r.output.text);
    assert!(
        r.output.text.contains("with the real keyboard (take-over)"),
        "{}",
        r.output.text
    );
    assert_eq!(r.audit.route.as_deref(), Some("takeover-keys"));
    let codes: Vec<(u16, bool)> = h
        .platform
        .global_posted()
        .iter()
        .map(|e| match e {
            GlobalEvent::Key { code, down, .. } => (*code, *down),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        codes,
        vec![(0x38, true), (0x07, true), (0x07, false), (0x38, false)]
    );
}

#[test]
fn mac_type_with_take_over_types_on_the_real_keyboard() {
    let h = setup_with(&["textedit"]);
    h.ax.with_tree(|t| t.remove(9));
    h.platform.set_post_result(Ok(()));
    let ax = h.ax.clone();
    h.platform.on_global(move |ev| {
        if let GlobalEvent::Text(s) = ev {
            let s = s.clone();
            ax.with_tree(move |t| t.set(7, "AXValue", json!(format!("Dear Sam{s}"))));
        }
    });
    let e = engine(&h, allowed());
    let c = ctx("s1");
    let tree = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let area = ref_of(&tree, "text area");
    let r = call(
        &e,
        &c,
        "mac_type",
        json!({"ref": area, "text": "!!", "method": "keys", "takeover": true}),
    );
    assert!(!r.output.is_error, "{}", r.output.text);
    assert!(
        r.output.text.contains("with the real keyboard (take-over)"),
        "{}",
        r.output.text
    );
    assert!(r.output.text.contains("Verified"), "{}", r.output.text);
    let texts: Vec<GlobalEvent> = h.platform.global_posted();
    assert_eq!(texts, vec![GlobalEvent::Text("!!".into())]);
}

#[test]
fn focus_with_take_over_activates_the_app_and_leaves_it_in_front() {
    let h = setup();
    let e = engine(&h, allowed());
    let c = ctx("s1");
    let t = ok(
        &e,
        &c,
        "mac_window",
        json!({"window": "w9000", "action": "focus", "takeover": true}),
    );
    assert!(
        t.starts_with("Brought window \"Canvas\" (w9000) of Sketch Pad to the front (take-over)."),
        "{t}"
    );
    assert!(t.contains("Sketch Pad stays in front, as asked"), "{t}");
    assert_eq!(frontmost(&h.platform), Some(CANVAS));
    assert!(h.ax.performs().contains(&(9002, "AXRaise".to_string())));
    assert!(h.platform.global_posted().is_empty());
}

#[test]
fn open_with_activate_is_a_take_over_when_it_is_on() {
    let h = setup();
    h.platform.set_open_result(Ok(CANVAS));
    let off = h.engine();
    let c = ctx("s1");
    let t = fails(
        &off,
        &c,
        "mac_open",
        json!({"app": "Sketch Pad", "activate": true}),
        ErrorCode::TakeoverDisabled,
    );
    assert!(t.contains("take-over is off"), "{t}");
    let e = engine(&h, allowed());
    let r = call(
        &e,
        &c,
        "mac_open",
        json!({"app": "Sketch Pad", "activate": true}),
    );
    assert!(!r.output.is_error, "{}", r.output.text);
    assert!(
        r.output
            .text
            .contains("Sketch Pad was brought to the front (take-over, as activate asked)"),
        "{}",
        r.output.text
    );
    assert_eq!(frontmost(&h.platform), Some(CANVAS));
    assert_eq!(r.audit.mode, Mode::Takeover);
}

/// A fresh folder for one test, under FM_TEST_SCRATCH when set.
fn scratch(name: &str) -> std::path::PathBuf {
    let base = std::env::var_os("FM_TEST_SCRATCH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let d = base.join(format!("takeover-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn ask_first_waits_for_the_allow_click_to_settle_then_takes_over() {
    // The Allow click is real input: right after it, the step waits until
    // the user's hands are off (the idle setting) instead of failing with
    // user_active on its first event.
    let h = setup();
    canvas_reacts(&h);
    let rules = Arc::new(GateRules::new(TakeoverGate::AskFirst));
    let (p, clock) = (h.platform.clone(), h.clock.clone());
    *rules.on_ask.lock().unwrap() = Some(Box::new(move || p.user_input_now(&clock)));
    let e = engine(&h, rules.clone());
    let c = ctx("s1");
    shot(&e, &c);
    let start = h.now();
    let t = ok(&e, &c, "mac_computer", click_args());
    assert!(t.contains("with the real mouse (take-over)"), "{t}");
    assert!(
        h.now().duration_since(start) >= Duration::from_millis(500),
        "waited for the click to settle"
    );
    assert!(!h.platform.global_posted().is_empty());
    balanced(&h.platform.global_posted());
    assert_eq!(rules.asks.lock().unwrap().len(), 1);
}

#[test]
fn ask_first_judges_the_guards_again_after_the_answer() {
    // A refused app (a password manager) came to the front while the
    // prompt was open: nothing moves.
    let mut h = setup();
    h.add_plain_app(55, "com.1password.1password", "1Password", None);
    let rules = Arc::new(GateRules::new(TakeoverGate::AskFirst));
    let p = h.platform.clone();
    *rules.on_ask.lock().unwrap() = Some(Box::new(move || p.set_frontmost(Some(55))));
    let e = engine(&h, rules);
    let c = ctx("s1");
    shot(&e, &c);
    let t = fails(
        &e,
        &c,
        "mac_computer",
        click_args(),
        ErrorCode::NeedsForeground,
    );
    assert!(t.contains("1Password is in front"), "{t}");
    assert!(h.platform.global_posted().is_empty());
    assert_eq!(e.takeover_holder(), None);
}

#[test]
fn the_stop_key_while_the_ask_is_open_stops_the_take_over_even_when_allowed() {
    let h = setup();
    canvas_reacts(&h);
    let rules = Arc::new(GateRules::new(TakeoverGate::AskFirst));
    let e = Arc::new(engine(&h, rules.clone()));
    let weak = Arc::downgrade(&e);
    *rules.on_ask.lock().unwrap() = Some(Box::new(move || {
        if let Some(e) = weak.upgrade() {
            e.stop_takeover();
        }
    }));
    let c = ctx("s1");
    shot(&*e, &c);
    let r = call(&*e, &c, "mac_computer", click_args());
    assert!(r.output.is_error, "{}", r.output.text);
    assert!(
        r.output
            .text
            .starts_with(&format!("Error [{}]", ErrorCode::Paused)),
        "{}",
        r.output.text
    );
    assert!(
        r.output
            .text
            .contains("before this one began; nothing was moved"),
        "{}",
        r.output.text
    );
    assert_eq!(r.audit.mode, Mode::Background, "nothing was taken over");
    assert!(h.platform.global_posted().is_empty());
    assert!(h.platform.activated().is_empty());
    assert_eq!(e.takeover_holder(), None);
}

#[test]
fn a_refused_or_denied_take_over_is_a_background_line_in_the_audit() {
    let h = setup();
    let rules = Arc::new(GateRules::new(TakeoverGate::AskFirst));
    *rules.answer.lock().unwrap() = Err(ToolError::new(
        ErrorCode::Denied,
        "the user denied the take-over.",
    ));
    let e = engine(&h, rules);
    let c = ctx("s1");
    shot(&e, &c);
    let r = call(&e, &c, "mac_computer", click_args());
    assert!(
        r.output
            .text
            .starts_with(&format!("Error [{}]", ErrorCode::Denied)),
        "{}",
        r.output.text
    );
    assert_eq!(r.audit.mode, Mode::Background);
    assert_eq!(r.audit.route.as_deref(), Some("takeover-mouse"));
    // Busy: another session holds the lease.
    let e2 = engine(&h, allowed());
    shot(&e2, &c);
    e2.hold_takeover_for_test(&SessionId::new("s2").unwrap(), "Sketch Pad");
    let r = call(&e2, &c, "mac_computer", click_args());
    assert!(
        r.output
            .text
            .starts_with(&format!("Error [{}]", ErrorCode::TakeoverBusy)),
        "{}",
        r.output.text
    );
    assert_eq!(r.audit.mode, Mode::Background);
}

#[test]
fn a_second_call_of_the_same_session_waits_like_any_other_and_skips_nothing() {
    // The session's own lease is in use by another of its calls (calls run
    // on their own threads): this one is not let in under it.
    let h = setup();
    let rules = Arc::new(GateRules::new(TakeoverGate::AskFirst));
    let e = engine(&h, rules.clone());
    let c = ctx("s1");
    shot(&e, &c);
    e.hold_takeover_for_test(&SessionId::new("s1").unwrap(), "Sketch Pad");
    let t = fails(
        &e,
        &c,
        "mac_computer",
        click_args(),
        ErrorCode::TakeoverBusy,
    );
    assert!(t.contains("another call of this same session"), "{t}");
    assert_eq!(rules.asks.lock().unwrap().len(), 1, "it was asked about");
    assert!(h.platform.global_posted().is_empty());
}

#[test]
fn a_step_whose_lease_was_replaced_stops_before_its_next_event() {
    let h = setup();
    let e = Arc::new(engine(&h, allowed()));
    let weak = Arc::downgrade(&e);
    h.platform.on_global(move |ev| {
        if let GlobalEvent::Mouse(m) = ev
            && m.kind == MouseKind::Down
            && let Some(e) = weak.upgrade()
        {
            e.hold_takeover_for_test(&SessionId::new("s2").unwrap(), "Sketch Pad");
        }
    });
    let c = ctx("s1");
    shot(&*e, &c);
    let t = fails(
        &*e,
        &c,
        "mac_computer",
        click_args(),
        ErrorCode::NeedsTakeover,
    );
    assert!(
        t.contains("the take-over lease this step held ended"),
        "{t}"
    );
    balanced(&h.platform.global_posted());
    assert_eq!(
        e.takeover_holder(),
        Some(SessionId::new("s2").unwrap()),
        "the step did not end a lease that is not its own"
    );
}

#[test]
fn a_batch_asks_again_and_runs_the_guards_when_a_step_moves_to_another_app() {
    let h = setup_with(&["pixels_canvas", "textedit"]);
    canvas_reacts(&h);
    h.ax.with_tree(|t| t.remove(9));
    h.platform.set_post_result(Ok(()));
    let rules = Arc::new(GateRules::new(TakeoverGate::AskFirst));
    let e = engine(&h, rules.clone());
    let c = ctx("s1");
    shot(&e, &c);
    e.batch_started(&c);
    ok(&e, &c, "mac_computer", click_args());
    ok(&e, &c, "mac_computer", click_args());
    assert_eq!(
        rules.asks.lock().unwrap().len(),
        1,
        "a later step on the same app goes on under the batch's lease"
    );
    let r = call(
        &e,
        &c,
        "mac_key",
        json!({"text": "shift+x", "app": "TextEdit", "takeover": true}),
    );
    assert!(!r.output.is_error, "{}", r.output.text);
    let asks = rules.asks.lock().unwrap().clone();
    assert_eq!(asks.len(), 2, "{asks:?}");
    assert!(asks[1].starts_with("TextEdit:"), "{asks:?}");
    // Denied for a third app move: nothing is sent to it.
    *rules.answer.lock().unwrap() = Err(ToolError::new(ErrorCode::Denied, "denied."));
    shot(&e, &c);
    let before = h.platform.global_posted().len();
    fails(&e, &c, "mac_computer", click_args(), ErrorCode::Denied);
    assert_eq!(h.platform.global_posted().len(), before);
    e.batch_ended(&c);
    assert_eq!(e.takeover_holder(), None);
    balanced(&h.platform.global_posted());
}

#[test]
fn a_take_over_drag_checks_the_press_point_too() {
    let mut h = setup();
    let e = engine(&h, allowed());
    let c = ctx("s1");
    shot(&e, &c);
    // A Notes window covers the drag's start point, not its end.
    h.add_plain_app(
        66,
        "com.apple.Notes",
        "Notes",
        Some(Rect::new(500.0, 400.0, 200.0, 200.0)),
    );
    let t = fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click_drag", "start_coordinate": [450, 400], "coordinate": [100, 100], "takeover": true}),
        ErrorCode::NeedsForeground,
    );
    assert!(t.contains("a window of Notes covers ("), "{t}");
    assert!(
        h.platform.global_posted().is_empty(),
        "{:?}",
        h.platform.global_posted()
    );
}

#[test]
fn the_background_try_before_a_take_over_is_not_taken_for_the_user() {
    // On macOS 27.2 the mouse events posted to the app's pid count as input
    // for the HID idle counter. A coordinate call with takeover first tries
    // the background (posts, then waits 1.5 s for a change), so the guard
    // then sees "input 1.5 s ago": that input is Familiar's own, not the
    // user's, and the take-over goes ahead.
    let h = setup();
    canvas_reacts(&h);
    let (p, clock) = (h.platform.clone(), h.clock.clone());
    h.platform.on_mouse(move |_, _| p.user_input_now(&clock));
    let e = engine(&h, allowed());
    let c = ctx("s1");
    shot(&e, &c);
    let r = call(&e, &c, "mac_computer", click_args());
    assert!(!r.output.is_error, "{}", r.output.text);
    assert!(
        r.output.text.contains("with the real mouse (take-over)"),
        "{}",
        r.output.text
    );
}

#[test]
fn a_coordinate_take_over_raises_the_target_window_before_the_mouse_goes() {
    // Bringing an app forward does not raise every window it has (live,
    // macOS 27.2: the fixture's canvas stayed under the terminal), so the
    // real click would land in another app: the window is raised first.
    let h = setup();
    canvas_reacts(&h);
    let raised = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let r2 = raised.clone();
    h.ax.on_perform(9002, "AXRaise", move |_| {
        r2.store(true, std::sync::atomic::Ordering::SeqCst)
    });
    let r3 = raised.clone();
    let early = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let e2 = early.clone();
    h.platform.on_global(move |_| {
        if !r3.load(std::sync::atomic::Ordering::SeqCst) {
            e2.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    });
    let e = engine(&h, allowed());
    let c = ctx("s1");
    shot(&e, &c);
    let r = call(&e, &c, "mac_computer", click_args());
    assert!(!r.output.is_error, "{}", r.output.text);
    assert!(
        raised.load(std::sync::atomic::Ordering::SeqCst),
        "{:?}",
        h.ax.performs()
    );
    assert!(
        !early.load(std::sync::atomic::Ordering::SeqCst),
        "an event went out before the raise"
    );
}

#[test]
fn the_user_moving_the_cursor_mid_drag_stops_it_even_when_the_idle_counter_misses_it() {
    // Live on macOS 27.2: moving the mouse while the step held the button
    // down did not stop a slow drag (the idle counter stayed quiet). The
    // cursor away from where the step put it is the user's.
    let h = setup();
    let p = h.platform.clone();
    h.platform.on_global(move |ev| {
        if let GlobalEvent::Mouse(m) = ev
            && m.kind == MouseKind::Down
        {
            p.set_cursor(Some((900.0, 700.0)));
        }
    });
    let e = engine(&h, allowed());
    let c = ctx("s1");
    shot(&e, &c);
    let t = fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "left_click_drag", "start_coordinate": [100, 100], "coordinate": [450, 400], "takeover": true}),
        ErrorCode::UserActive,
    );
    assert!(t.contains("the user moved the mouse"), "{t}");
    let evs = h.platform.global_posted();
    assert!(
        !evs.iter()
            .any(|e| matches!(e, GlobalEvent::Mouse(m) if m.kind == MouseKind::Dragged)),
        "{evs:?}"
    );
    balanced(&evs);
}
