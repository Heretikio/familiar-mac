//! `mac_wait_for` (DESIGN 6.2): every condition, the timeout and its cap,
//! all on the FakeClock. The app "changes" through edits scheduled on the
//! clock (see `Wrap::at`).

mod common;

use std::time::{Duration, Instant};

use common::*;
use fm_ax_api::snapshot::SnapNode;
use fm_engine::EngineConfig;
use fm_proto::errors::ErrorCode;
use fm_proto::results::VerdictCode;
use serde_json::json;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn value_is_on_a_password_field_is_refused_and_never_reads_it() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let pw = ref_of(&a, "password field");
    for guess in ["wrong", "hunter2"] {
        let r = call(
            &e,
            &c,
            "mac_wait_for",
            json!({"ref": pw, "value_is": guess, "timeout_s": 0.2}),
        );
        let t = &r.output.text;
        assert!(t.starts_with("Error [refused_field]"), "{t}");
        assert!(!t.contains("hunter2"), "{t}");
        assert!(r.audit.password_input);
        assert_eq!(r.audit.verdict, None);
    }
    // A field that turns into a password field after its ref was given is
    // refused too, never matched, and marked so the guess stays out of the
    // audit.
    let name = ref_of(&a, "text field");
    h.ax.with_tree(|t| {
        t.set(1011, "AXValue", json!("hunter2"));
        t.set(1011, "AXSubrole", json!("AXSecureTextField"));
    });
    let r = call(
        &e,
        &c,
        "mac_wait_for",
        json!({"ref": name, "value_is": "hunter2", "timeout_s": 0.2}),
    );
    let t = &r.output.text;
    assert!(!t.contains("hunter2\""), "{t}");
    assert!(!t.contains("Condition met"), "{t}");
    assert!(t.starts_with("Error [refused_field]"), "{t}");
    assert!(r.audit.password_input);
}

#[test]
fn a_field_that_turns_secure_during_the_wait_is_refused() {
    let h = H::new(&["fixture_form"]);
    let w = Wrap::new(&h);
    let e = h.engine_over(w.clone(), H::config());
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let name = ref_of(&a, "text field");
    w.at(ms(500), |t| {
        t.set(1011, "AXValue", json!("hunter2"));
        t.set(1011, "AXSubrole", json!("AXSecureTextField"));
    });
    let r = call(
        &e,
        &c,
        "mac_wait_for",
        json!({"ref": name, "value_is": "hunter2", "timeout_s": 2}),
    );
    let t = &r.output.text;
    assert!(t.starts_with("Error [refused_field]"), "{t}");
    assert!(t.contains("became a password field"), "{t}");
    assert!(!t.contains("hunter2"), "{t}");
    assert!(r.audit.password_input);
}

#[test]
fn text_appears_and_goes() {
    let h = H::new(&["fixture_form"]);
    let w = Wrap::new(&h);
    let e = h.engine_over(w.clone(), H::config());
    let c = ctx("s1");
    w.at(ms(1000), |t| t.set(1032, "AXValue", json!("Status: saved")));
    let real = Instant::now();
    let t = ok(
        &e,
        &c,
        "mac_wait_for",
        json!({"app": "Familiar Fixture", "text": "saved"}),
    );
    assert_eq!(
        t,
        "Condition met after 1 s in Familiar Fixture (w7001): text \"saved\" is shown."
    );
    assert!(real.elapsed() < Duration::from_secs(2));
    // A met condition is Verified (a batch reads it from the audit facts).
    w.at(ms(250), |t| {
        t.set(1032, "AXValue", json!("Status: saved again"))
    });
    let r = call(&e, &c, "mac_wait_for", json!({"text": "again"}));
    assert_eq!(r.audit.verdict, Some(VerdictCode::Verified));
    w.at(ms(500), |t| t.set(1032, "AXValue", json!("Status: ready")));
    let t = ok(&e, &c, "mac_wait_for", json!({"text_gone": "SAVED"}));
    assert_eq!(
        t,
        "Condition met after 0.5 s in Familiar Fixture (w7001): text \"SAVED\" is gone."
    );
}

#[test]
fn an_element_appears_with_refs() {
    let h = H::new(&["fixture_form"]);
    let w = Wrap::new(&h);
    let e = h.engine_over(w.clone(), H::config());
    w.at(ms(750), |t| {
        t.add_child(
            1002,
            SnapNode::new(1500, "AXButton")
                .attr("AXTitle", json!("Retry"))
                .attr("AXFrame", json!([200, 450, 80, 24]))
                .action("AXPress"),
        )
        .unwrap();
    });
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_wait_for",
        json!({"app": "Familiar Fixture", "element": "retry button"}),
    );
    assert!(t.starts_with("Condition met after 0.75 s in Familiar Fixture (w7001): 1 matches \"retry button\":\n[m"), "{t}");
    assert!(t.contains("button \"Retry\" at (140, 362)"), "{t}");
    // The ref works.
    let r = ref_of(&t, "button \"Retry\"");
    ok(&e, &ctx("s1"), "mac_press", json!({"ref": r}));
}

#[test]
fn a_ref_goes_and_a_ref_reaches_a_value() {
    let h = H::new(&["fixture_form"]);
    let w = Wrap::new(&h);
    let e = h.engine_over(w.clone(), H::config());
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let help = ref_of(&a, "button \"Help\"");
    let vol = ref_of(&a, "slider \"Volume\"");
    w.at(ms(500), |t| t.remove(1035));
    let t = ok(&e, &c, "mac_wait_for", json!({"ref_gone": help}));
    assert_eq!(
        t,
        format!("Condition met after 0.5 s in Familiar Fixture (w7001): {help} is gone.")
    );
    w.at(ms(1250), |t| t.set(1028, "AXValue", json!(0.75)));
    let t = ok(
        &e,
        &c,
        "mac_wait_for",
        json!({"ref": vol, "value_is": "0.75"}),
    );
    assert_eq!(
        t,
        format!(
            "Condition met after 1.25 s in Familiar Fixture (w7001): slider \"Volume\" [{vol}] value is \"0.75\"."
        )
    );
}

#[test]
fn a_new_window_and_a_title() {
    let h = H::new(&["textedit"]);
    let w = Wrap::new(&h);
    let e = h.engine_over(w.clone(), H::config());
    let c = ctx("s1");
    w.at(ms(500), |t| {
        t.add_child(
            1,
            SnapNode::new(900, "AXWindow")
                .attr("AXTitle", json!("Untitled 3"))
                .attr("AXFrame", json!([640, 160, 900, 700])),
        )
        .unwrap();
    });
    let t = ok(
        &e,
        &c,
        "mac_wait_for",
        json!({"app": "TextEdit", "new_window": true}),
    );
    assert_eq!(
        t,
        "Condition met after 0.5 s in TextEdit (w4821): new window \"Untitled 3\"."
    );
    w.at(ms(250), |t| t.set(2, "AXTitle", json!("Letter.rtf")));
    let t = ok(
        &e,
        &c,
        "mac_wait_for",
        json!({"app": "TextEdit", "title_contains": "letter"}),
    );
    assert_eq!(
        t,
        "Condition met after 0.25 s in TextEdit (w4821): window title \"Letter.rtf\" contains \"letter\"."
    );
}

#[test]
fn idle_waits_for_quiet() {
    let h = H::new(&["fixture_form"]);
    let w = Wrap::new(&h);
    let e = h.engine_over(w.clone(), H::config());
    let c = ctx("s1");
    let t = ok(
        &e,
        &c,
        "mac_wait_for",
        json!({"app": "Familiar Fixture", "idle": true}),
    );
    assert_eq!(
        t,
        "Condition met after 0.5 s in Familiar Fixture (w7001): nothing changed for 0.5 s."
    );
    for k in 1..=4u64 {
        w.at(ms(250 * k), move |t| {
            t.set(1032, "AXValue", json!(format!("Status: step {k}")))
        });
    }
    let t = ok(
        &e,
        &c,
        "mac_wait_for",
        json!({"app": "Familiar Fixture", "idle": true}),
    );
    assert_eq!(
        t,
        "Condition met after 1.5 s in Familiar Fixture (w7001): nothing changed for 0.5 s."
    );
}

#[test]
fn the_timeout_and_its_cap() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let c = ctx("s1");
    let before = h.clock.elapsed();
    let t = ok(
        &e,
        &c,
        "mac_wait_for",
        json!({"app": "Familiar Fixture", "text": "never", "timeout_s": 2}),
    );
    assert_eq!(
        t,
        "Condition not met within 2 s in Familiar Fixture (w7001): text \"never\" not shown. Call mac_read to see the window now, or wait again with a longer timeout_s (up to 30)."
    );
    let spent = h.clock.elapsed() - before;
    assert!(
        spent >= Duration::from_secs(2) && spent < Duration::from_millis(2300),
        "{spent:?}"
    );
    // A timeout is not an error, but its verdict is NoChange, never Verified,
    // so a batch stops there.
    let r = call(
        &e,
        &c,
        "mac_wait_for",
        json!({"text": "never", "timeout_s": 1}),
    );
    assert!(!r.output.is_error);
    assert!(r.output.text.starts_with("Condition not met"));
    assert_eq!(r.audit.verdict, Some(VerdictCode::NoChange));
    // The default is 10 s.
    let before = h.clock.elapsed();
    ok(&e, &c, "mac_wait_for", json!({"text": "never"}));
    let spent = h.clock.elapsed() - before;
    assert!(
        spent >= Duration::from_secs(10) && spent < Duration::from_millis(10300),
        "{spent:?}"
    );
}

#[test]
fn several_conditions_must_all_hold() {
    let h = H::new(&["fixture_form"]);
    let w = Wrap::new(&h);
    let e = h.engine_over(w.clone(), H::config());
    w.at(ms(250), |t| t.set(1032, "AXValue", json!("Status: saved")));
    w.at(ms(1000), |t| t.set(1002, "AXTitle", json!("Form (saved)")));
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_wait_for",
        json!({"app": "Familiar Fixture", "text": "saved", "title_contains": "(saved)"}),
    );
    assert!(t.starts_with("Condition met after 1 s"), "{t}");
}

#[test]
fn bad_conditions_are_invalid_args() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let c = ctx("s1");
    fails(
        &e,
        &c,
        "mac_wait_for",
        json!({"app": "Familiar Fixture"}),
        ErrorCode::InvalidArgs,
    );
    fails(
        &e,
        &c,
        "mac_wait_for",
        json!({"value_is": "1"}),
        ErrorCode::InvalidArgs,
    );
    fails(
        &e,
        &c,
        "mac_wait_for",
        json!({"ref_gone": "nope"}),
        ErrorCode::InvalidArgs,
    );
}

#[test]
fn a_cancelled_wait_stops() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let c = ctx("s1");
    c.cancel.cancel();
    let t = ok(
        &e,
        &c,
        "mac_wait_for",
        json!({"app": "Familiar Fixture", "text": "never"}),
    );
    assert!(t.starts_with("Stopped: the wait was cancelled"), "{t}");
}

#[test]
fn a_ref_in_another_window_is_not_gone_just_because_it_was_not_read() {
    let h = H::new(&["finder"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"window": "w4001"}));
    let back = ref_of(&a, "button \"Back\"");
    let t = ok(
        &e,
        &c,
        "mac_wait_for",
        json!({"window": "w4002", "ref_gone": back, "timeout_s": 1}),
    );
    assert!(t.starts_with("Condition not met"), "{t}");
    assert!(t.contains(&format!("{back} is still there")), "{t}");
}

#[test]
fn text_past_a_cut_walk_is_not_gone() {
    let h = H::new(&["textedit"]);
    let cfg = EngineConfig {
        max_raw: 4,
        ..H::config()
    };
    let e = h.engine_with(cfg);
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_wait_for",
        json!({"app": "TextEdit", "text_gone": "Hide extension", "timeout_s": 1}),
    );
    assert!(t.starts_with("Condition not met"), "{t}");
    assert!(t.contains("could not be read in full"), "{t}");
}

// M2: waits that answer on AX notifications. FakeAx sends a notification
// for each scheduled change; `Sched` runs the changes at set times while the
// engine sleeps on the clock, so the engine hears them between polls.

mod observed {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use fm_ax_api::fake::{FakeAx, FakeClock, FakePlatform};
    use fm_ax_api::names::notification as n;
    use fm_ax_api::snapshot::SnapNode;
    use fm_ax_api::{AxBackend, Clock};
    use fm_engine::Engine;
    use fm_proto::policy::RefusedRules;
    use serde_json::json;

    use super::common::*;
    use super::ms;

    type Job = Box<dyn FnOnce() + Send>;

    /// A FakeClock that runs scheduled jobs when sleeping reaches their time.
    pub struct Sched {
        clock: Arc<FakeClock>,
        jobs: Mutex<Vec<(Duration, Job)>>,
    }

    impl Sched {
        pub fn new(clock: Arc<FakeClock>) -> Arc<Sched> {
            Arc::new(Sched {
                clock,
                jobs: Mutex::new(Vec::new()),
            })
        }

        /// Runs `f` once the clock is `at` past now.
        pub fn at(&self, at: Duration, f: impl FnOnce() + Send + 'static) {
            let when = self.clock.elapsed() + at;
            self.jobs.lock().unwrap().push((when, Box::new(f)));
        }
    }

    impl Clock for Sched {
        fn now(&self) -> Instant {
            self.clock.now()
        }

        fn sleep(&self, d: Duration) {
            let target = self.clock.elapsed() + d;
            loop {
                let job = {
                    let mut j = self.jobs.lock().unwrap();
                    let next = j
                        .iter()
                        .enumerate()
                        .filter(|(_, (w, _))| *w <= target)
                        .min_by_key(|(_, (w, _))| *w)
                        .map(|(i, _)| i);
                    next.map(|i| j.remove(i))
                };
                let Some((when, f)) = job else { break };
                let now = self.clock.elapsed();
                if when > now {
                    self.clock.advance(when - now);
                }
                f();
            }
            let now = self.clock.elapsed();
            if target > now {
                self.clock.advance(target - now);
            }
        }
    }

    pub fn engine(h: &H, sched: &Arc<Sched>) -> Engine<FakeAx, FakePlatform, Sched> {
        Engine::with_config(
            h.ax.clone(),
            h.platform.clone(),
            sched.clone(),
            Arc::new(RefusedRules::defaults()),
            H::config(),
        )
    }

    fn setup(snap: &str) -> (H, Arc<Sched>, Engine<FakeAx, FakePlatform, Sched>) {
        let h = H::new(&[snap]);
        h.ax.set_observable(true);
        let s = Sched::new(h.clock.clone());
        let e = engine(&h, &s);
        (h, s, e)
    }

    /// Sets an attribute and sends its notification, at `at`.
    fn change_at(
        h: &H,
        s: &Sched,
        at: Duration,
        id: u64,
        name: &'static str,
        v: serde_json::Value,
        note: &'static str,
    ) {
        let ax = h.ax.clone();
        s.at(at, move || {
            ax.with_tree(|t| t.set(id, name, v));
            ax.emit(id, note);
        });
    }

    /// Runs a wait and returns its text and the clock time it took.
    fn wait(
        h: &H,
        e: &Engine<FakeAx, FakePlatform, Sched>,
        args: serde_json::Value,
    ) -> (String, Duration) {
        let before = h.clock.elapsed();
        let t = ok(e, &ctx("s1"), "mac_wait_for", args);
        (t, h.clock.elapsed() - before)
    }

    #[test]
    fn text_and_text_gone_answer_on_the_notification() {
        let (h, s, e) = setup("fixture_form");
        change_at(
            &h,
            &s,
            ms(100),
            1032,
            "AXValue",
            json!("Status: saved"),
            n::AXValueChanged,
        );
        let (t, spent) = wait(&h, &e, json!({"app": "Familiar Fixture", "text": "saved"}));
        assert_eq!(
            t,
            "Condition met after 0.1 s in Familiar Fixture (w7001) on AXValueChanged: text \"saved\" is shown."
        );
        assert_eq!(spent, ms(100));
        change_at(
            &h,
            &s,
            ms(60),
            1032,
            "AXValue",
            json!("Status: ready"),
            n::AXValueChanged,
        );
        let (t, spent) = wait(&h, &e, json!({"text_gone": "saved"}));
        assert!(
            t.ends_with("on AXValueChanged: text \"saved\" is gone."),
            "{t}"
        );
        assert!(spent < ms(250), "{spent:?}");
    }

    #[test]
    fn an_element_answers_on_created() {
        let (h, s, e) = setup("fixture_form");
        let ax = h.ax.clone();
        s.at(ms(125), move || {
            ax.with_tree(|t| {
                t.add_child(
                    1002,
                    SnapNode::new(1500, "AXButton")
                        .attr("AXTitle", json!("Retry"))
                        .attr("AXFrame", json!([200, 450, 80, 24]))
                        .action("AXPress"),
                )
                .unwrap();
            });
            ax.emit(1500, n::AXCreated);
        });
        let (t, spent) = wait(
            &h,
            &e,
            json!({"app": "Familiar Fixture", "element": "retry button"}),
        );
        assert!(
            t.starts_with("Condition met after 0.1 s in Familiar Fixture (w7001) on AXCreated: 1 matches \"retry button\":\n[m"),
            "{t}"
        );
        assert_eq!(spent, ms(125));
    }

    #[test]
    fn ref_gone_and_value_is_answer_on_the_notification() {
        let (h, s, e) = setup("fixture_form");
        let c = ctx("s1");
        let a = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
        let help = ref_of(&a, "button \"Help\"");
        let vol = ref_of(&a, "slider \"Volume\"");
        let ax = h.ax.clone();
        s.at(ms(100), move || {
            ax.emit(1035, n::AXUIElementDestroyed);
            ax.with_tree(|t| t.remove(1035));
        });
        let (t, spent) = wait(&h, &e, json!({"ref_gone": help}));
        assert_eq!(
            t,
            format!(
                "Condition met after 0.1 s in Familiar Fixture (w7001) on AXUIElementDestroyed: {help} is gone."
            )
        );
        assert_eq!(spent, ms(100));
        change_at(
            &h,
            &s,
            ms(175),
            1028,
            "AXValue",
            json!(0.75),
            n::AXValueChanged,
        );
        let (t, spent) = wait(&h, &e, json!({"ref": vol, "value_is": "0.75"}));
        assert!(
            t.ends_with(&format!(
                "on AXValueChanged: slider \"Volume\" [{vol}] value is \"0.75\"."
            )),
            "{t}"
        );
        assert_eq!(spent, ms(175));
    }

    #[test]
    fn new_window_and_title_answer_on_the_notification() {
        let (h, s, e) = setup("textedit");
        let ax = h.ax.clone();
        s.at(ms(100), move || {
            ax.with_tree(|t| {
                t.add_child(
                    1,
                    SnapNode::new(900, "AXWindow")
                        .attr("AXTitle", json!("Untitled 3"))
                        .attr("AXFrame", json!([640, 160, 900, 700])),
                )
                .unwrap();
            });
            ax.emit(900, n::AXWindowCreated);
        });
        let (t, spent) = wait(&h, &e, json!({"app": "TextEdit", "new_window": true}));
        assert_eq!(
            t,
            "Condition met after 0.1 s in TextEdit (w4821) on AXWindowCreated: new window \"Untitled 3\"."
        );
        assert_eq!(spent, ms(100));
        change_at(
            &h,
            &s,
            ms(50),
            2,
            "AXTitle",
            json!("Letter.rtf"),
            n::AXTitleChanged,
        );
        let (t, spent) = wait(
            &h,
            &e,
            json!({"app": "TextEdit", "title_contains": "letter"}),
        );
        assert_eq!(
            t,
            "Condition met after 0.05 s in TextEdit (w4821) on AXTitleChanged: window title \"Letter.rtf\" contains \"letter\"."
        );
        assert_eq!(spent, ms(50));
    }

    #[test]
    fn a_hook_driven_change_is_heard_too() {
        // The change comes from an action's hook, which sends its own
        // notifications (here a sheet closing in TextEdit).
        let (h, s, e) = setup("textedit");
        h.ax.on_perform(13, "AXPress", |t| t.remove(9));
        let ax = h.ax.clone();
        s.at(ms(75), move || {
            ax.perform(&fm_ax_api::fake::FakeEl(13), "AXPress").unwrap();
        });
        let (t, spent) = wait(
            &h,
            &e,
            json!({"app": "TextEdit", "text_gone": "Hide extension"}),
        );
        assert!(t.contains("on AXUIElementDestroyed: text"), "{t}");
        assert_eq!(spent, ms(75));
    }

    #[test]
    fn idle_counts_from_the_last_notification() {
        let (h, s, e) = setup("fixture_form");
        // No notifications: idle after 0.5 s, as before.
        let (t, spent) = wait(&h, &e, json!({"app": "Familiar Fixture", "idle": true}));
        assert_eq!(
            t,
            "Condition met after 0.5 s in Familiar Fixture (w7001): nothing changed for 0.5 s."
        );
        assert_eq!(spent, ms(500));
        // One notification at 0.1 s with nothing visible changing: idle at
        // 0.6 s, not at the next poll (0.75 s).
        let ax = h.ax.clone();
        s.at(ms(100), move || ax.emit(1032, n::AXLayoutChanged));
        let (t, spent) = wait(&h, &e, json!({"app": "Familiar Fixture", "idle": true}));
        assert_eq!(
            t,
            "Condition met after 0.6 s in Familiar Fixture (w7001): nothing changed for 0.5 s."
        );
        assert_eq!(spent, ms(600));
        // Notifications every 0.2 s up to 0.8 s: idle needs 0.5 s after the last.
        for k in 1..=4u64 {
            let ax = h.ax.clone();
            s.at(ms(200 * k), move || ax.emit(1032, n::AXValueChanged));
        }
        let (t, spent) = wait(&h, &e, json!({"app": "Familiar Fixture", "idle": true}));
        assert!(t.starts_with("Condition met after 1.3 s"), "{t}");
        assert_eq!(spent, ms(1300));
    }

    #[test]
    fn notifications_do_not_stop_a_timeout() {
        let (h, s, e) = setup("fixture_form");
        for k in 1..=15u64 {
            let ax = h.ax.clone();
            s.at(ms(100 * k), move || ax.emit(1032, n::AXValueChanged));
        }
        let (t, spent) = wait(
            &h,
            &e,
            json!({"app": "Familiar Fixture", "text": "never", "timeout_s": 1}),
        );
        assert!(
            t.starts_with("Condition not met within 1 s in Familiar Fixture (w7001): text \"never\" not shown."),
            "{t}"
        );
        assert!(spent >= ms(1000) && spent < ms(1300), "{spent:?}");
        let (t, spent) = wait(
            &h,
            &e,
            json!({"app": "Familiar Fixture", "idle": true, "text": "never", "timeout_s": 1}),
        );
        assert!(t.starts_with("Condition not met within 1 s"), "{t}");
        assert!(spent >= ms(1000) && spent < ms(1300), "{spent:?}");
        // Idle reached but the text never shows: polled, not spun.
        let (t, spent) = wait(
            &h,
            &e,
            json!({"app": "Familiar Fixture", "idle": true, "text": "never", "timeout_s": 1}),
        );
        assert!(t.starts_with("Condition not met within 1 s"), "{t}");
        assert!(spent >= ms(1000) && spent < ms(1300), "{spent:?}");
    }

    #[test]
    fn idle_kept_from_by_notifications_says_so() {
        let (h, s, e) = setup("fixture_form");
        // A clock in the app: notifications all the time, nothing visible moves.
        for k in 1..=30u64 {
            let ax = h.ax.clone();
            s.at(ms(100 * k), move || ax.emit(1032, n::AXValueChanged));
        }
        let (t, _) = wait(
            &h,
            &e,
            json!({"app": "Familiar Fixture", "idle": true, "timeout_s": 1}),
        );
        assert!(
            t.starts_with("Condition not met within 1 s in Familiar Fixture (w7001): the window looked the same, but the app kept sending AX notifications (such as AXValueChanged; the latest "),
            "{t}"
        );
        assert!(
            t.ends_with("This app never goes quiet, so idle cannot be met here; wait for something concrete instead (text, text_gone, element or title_contains), or call mac_read to see the window now."),
            "{t}"
        );
        assert!(!t.contains("longer timeout_s"), "{t}");
    }

    #[test]
    fn idle_kept_from_by_visible_changes_suggests_a_longer_wait() {
        let (h, s, e) = setup("fixture_form");
        for k in 1..=15u64 {
            let ax = h.ax.clone();
            s.at(ms(100 * k), move || {
                ax.with_tree(|t| t.set(1032, "AXValue", json!(format!("Status: {k}"))));
            });
        }
        let (t, _) = wait(
            &h,
            &e,
            json!({"app": "Familiar Fixture", "idle": true, "timeout_s": 1}),
        );
        assert!(
            t.contains(": the window kept changing. Call mac_read"),
            "{t}"
        );
        assert!(t.contains("longer timeout_s"), "{t}");
    }

    #[test]
    fn a_cancelled_wait_returns_promptly() {
        let (h, s, e) = setup("fixture_form");
        let c = ctx("s1");
        let token = c.cancel.clone();
        s.at(ms(100), move || token.cancel());
        let before = h.clock.elapsed();
        let t = ok(
            &e,
            &c,
            "mac_wait_for",
            json!({"app": "Familiar Fixture", "text": "never"}),
        );
        assert_eq!(t, "Stopped: the wait was cancelled after 0.1 s.");
        assert_eq!(h.clock.elapsed() - before, ms(100));
    }

    #[test]
    fn an_app_without_notifications_is_polled() {
        let (h, s, e) = setup("fixture_form");
        h.ax.set_observable(false);
        // A new engine: the first one remembers the app as observable.
        let e2 = engine(&h, &s);
        drop(e);
        change_at(
            &h,
            &s,
            ms(100),
            1032,
            "AXValue",
            json!("Status: saved"),
            n::AXValueChanged,
        );
        let (t, spent) = wait(&h, &e2, json!({"app": "Familiar Fixture", "text": "saved"}));
        assert_eq!(
            t,
            "Condition met after 0.25 s in Familiar Fixture (w7001): text \"saved\" is shown."
        );
        assert_eq!(spent, ms(250));
    }
}
