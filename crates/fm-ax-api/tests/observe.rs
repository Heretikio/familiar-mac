//! FakeAx notifications (M2, DESIGN 19.2 "Observer"): `subscribe`, the events
//! that `set_attr`, hooks and `emit` send, dropping, and `set_observable`.

use fm_ax_api::fake::{FakeAx, FakeEl};
use fm_ax_api::names::{action, attr, notification as n, role};
use fm_ax_api::observe::{AxEvent, SETTLE_NOTIFICATIONS};
use fm_ax_api::snapshot::{SnapNode, Snapshot};
use fm_ax_api::{AxBackend, AxErr, AxValue};
use serde_json::json;

const TEXTEDIT: &str = include_str!("../testdata/textedit.json");

fn fake() -> FakeAx {
    let f = FakeAx::from_snapshot(Snapshot::from_json(TEXTEDIT).unwrap()).unwrap();
    // Independent of FM_FAKE_AX_OBSERVABLE in the environment.
    f.set_observable(true);
    f
}

fn names(ev: &[AxEvent<FakeEl>]) -> Vec<(&'static str, Option<u64>)> {
    ev.iter()
        .map(|e| (e.notification, e.element.map(|x| x.0)))
        .collect()
}

#[test]
fn set_attr_sends_value_changed() {
    let f = fake();
    let sub = f.subscribe(812, SETTLE_NOTIFICATIONS).unwrap();
    assert!(sub.try_next().is_none());
    f.set_attr(&FakeEl(7), attr::AXValue, AxValue::Str("Dear Ann".into()))
        .unwrap();
    let e = sub.try_next().unwrap();
    assert_eq!(e.pid, 812);
    assert_eq!(e.element, Some(FakeEl(7)));
    assert_eq!(e.notification, n::AXValueChanged);
    f.set_attr(&FakeEl(7), attr::AXFocused, AxValue::Bool(true))
        .unwrap();
    assert_eq!(
        names(&sub.drain()),
        vec![(n::AXFocusedUIElementChanged, Some(7))]
    );
    // An attribute with no notification, and a failed set, send nothing.
    f.set_attr(&FakeEl(7), attr::AXSelectedTextRange, AxValue::Range(0, 1))
        .unwrap();
    assert!(
        f.set_attr(&FakeEl(13), attr::AXValue, AxValue::Int(1))
            .is_err()
    );
    assert!(sub.drain().is_empty());
}

#[test]
fn only_asked_for_notifications_arrive() {
    let f = fake();
    let sub = f.subscribe(812, &[n::AXTitleChanged]).unwrap();
    f.set_attr(&FakeEl(7), attr::AXValue, AxValue::Str("x".into()))
        .unwrap();
    assert!(sub.drain().is_empty());
    f.emit(2, n::AXTitleChanged);
    assert_eq!(names(&sub.drain()), vec![(n::AXTitleChanged, Some(2))]);
}

#[test]
fn hooks_send_sheet_created_and_destroyed() {
    let f = fake();
    f.on_perform(13, action::AXPress, |t| {
        t.remove(9);
        t.set(2, attr::AXTitle, json!("Letter.rtf"));
    });
    f.on_perform(4, action::AXPress, |t| {
        t.add_child(
            2,
            SnapNode::new(300, role::AXSheet)
                .child(SnapNode::new(301, role::AXButton).attr(attr::AXTitle, json!("OK"))),
        )
        .unwrap();
    });
    let sub = f.subscribe(812, SETTLE_NOTIFICATIONS).unwrap();
    f.perform(&FakeEl(13), action::AXPress).unwrap();
    assert_eq!(
        names(&sub.drain()),
        vec![
            (n::AXUIElementDestroyed, Some(9)),
            (n::AXTitleChanged, Some(2)),
            (n::AXLayoutChanged, Some(1)),
        ]
    );
    f.perform(&FakeEl(4), action::AXPress).unwrap();
    assert_eq!(
        names(&sub.drain()),
        vec![
            (n::AXCreated, Some(300)),
            (n::AXSheetCreated, Some(300)),
            (n::AXLayoutChanged, Some(1)),
        ]
    );
}

#[test]
fn recreating_and_new_windows_send_their_events() {
    let f = fake();
    f.on_perform(5, action::AXPress, |t| {
        t.recreate(3).unwrap();
        t.add_child(
            1,
            SnapNode::new(900, role::AXWindow).attr(attr::AXTitle, json!("Untitled 3")),
        )
        .unwrap();
    });
    let sub = f.subscribe(812, SETTLE_NOTIFICATIONS).unwrap();
    f.perform(&FakeEl(5), action::AXPress).unwrap();
    let ev = names(&sub.drain());
    assert_eq!(ev[0], (n::AXUIElementDestroyed, Some(3)));
    assert!(ev.contains(&(n::AXWindowCreated, Some(900))), "{ev:?}");
    assert_eq!(
        ev.iter().filter(|(x, _)| *x == n::AXCreated).count(),
        2,
        "the new toolbar and the new window: {ev:?}"
    );
    assert_eq!(ev.last(), Some(&(n::AXLayoutChanged, Some(1))));
}

#[test]
fn set_hooks_send_what_they_change() {
    let f = fake();
    // A field that ignores writes sends nothing; one that rewrites sends.
    f.on_set(11, attr::AXValue, |_, _| {});
    f.on_set(10, attr::AXValue, |t, v| {
        t.set(10, attr::AXValue, json!(v.as_str().unwrap().to_uppercase()))
    });
    let sub = f.subscribe(812, SETTLE_NOTIFICATIONS).unwrap();
    f.set_attr(&FakeEl(11), attr::AXValue, AxValue::Str("a".into()))
        .unwrap();
    assert!(sub.drain().is_empty());
    f.set_attr(&FakeEl(10), attr::AXValue, AxValue::Str("a".into()))
        .unwrap();
    assert_eq!(names(&sub.drain()), vec![(n::AXValueChanged, Some(10))]);
}

#[test]
fn nothing_arrives_after_the_subscription_is_dropped() {
    let f = fake();
    let a = f.subscribe(812, SETTLE_NOTIFICATIONS).unwrap();
    let b = f.subscribe(812, SETTLE_NOTIFICATIONS).unwrap();
    drop(a);
    f.set_attr(&FakeEl(7), attr::AXValue, AxValue::Str("x".into()))
        .unwrap();
    assert_eq!(b.drain().len(), 1);
    drop(b);
    // No receiver left: sending is a no-op, not a panic.
    f.set_attr(&FakeEl(7), attr::AXValue, AxValue::Str("y".into()))
        .unwrap();
    f.emit(7, n::AXValueChanged);
    let c = f.subscribe(812, SETTLE_NOTIFICATIONS).unwrap();
    assert!(c.drain().is_empty(), "nothing from before it existed");
}

#[test]
fn unobservable_and_unknown_apps_are_not_implemented() {
    let f = fake();
    f.set_observable(false);
    assert_eq!(
        f.subscribe(812, SETTLE_NOTIFICATIONS).unwrap_err(),
        AxErr::NotImplemented
    );
    f.set_observable(true);
    assert!(f.subscribe(812, SETTLE_NOTIFICATIONS).is_ok());
    assert_eq!(
        f.subscribe(4242, SETTLE_NOTIFICATIONS).unwrap_err(),
        AxErr::NotImplemented
    );
    // An event for an element that does not exist goes nowhere.
    let s = f.subscribe(812, SETTLE_NOTIFICATIONS).unwrap();
    f.emit(99_999, n::AXCreated);
    assert!(s.drain().is_empty());
}

/// A backend that does not override `subscribe` gets the default answer.
#[test]
fn the_default_subscribe_is_not_implemented() {
    struct Bare(FakeAx);
    impl AxBackend for Bare {
        type El = FakeEl;
        fn trusted(&self) -> bool {
            true
        }
        fn app_element(&self, pid: i32) -> FakeEl {
            self.0.app_element(pid)
        }
        fn pid_of(&self, el: &FakeEl) -> Result<i32, AxErr> {
            self.0.pid_of(el)
        }
        fn attrs(
            &self,
            el: &FakeEl,
            names: &[&'static str],
        ) -> Result<Vec<Option<AxValue<FakeEl>>>, AxErr> {
            self.0.attrs(el, names)
        }
        fn attr(&self, el: &FakeEl, name: &'static str) -> Result<Option<AxValue<FakeEl>>, AxErr> {
            self.0.attr(el, name)
        }
        fn attr_names(&self, el: &FakeEl) -> Result<Vec<String>, AxErr> {
            self.0.attr_names(el)
        }
        fn action_names(&self, el: &FakeEl) -> Result<Vec<String>, AxErr> {
            self.0.action_names(el)
        }
        fn settable(&self, el: &FakeEl, name: &'static str) -> Result<bool, AxErr> {
            self.0.settable(el, name)
        }
        fn set_attr(
            &self,
            el: &FakeEl,
            name: &'static str,
            v: AxValue<FakeEl>,
        ) -> Result<(), AxErr> {
            self.0.set_attr(el, name, v)
        }
        fn perform(&self, el: &FakeEl, action: &'static str) -> Result<(), AxErr> {
            self.0.perform(el, action)
        }
        fn element_at(&self, app: &FakeEl, x: f64, y: f64) -> Result<Option<FakeEl>, AxErr> {
            self.0.element_at(app, x, y)
        }
        fn param_attr(
            &self,
            el: &FakeEl,
            name: &'static str,
            p: AxValue<FakeEl>,
        ) -> Result<Option<AxValue<FakeEl>>, AxErr> {
            self.0.param_attr(el, name, p)
        }
        fn set_timeout(&self, seconds: f32) {
            self.0.set_timeout(seconds)
        }
    }
    let b = Bare(fake());
    assert_eq!(
        b.subscribe(812, SETTLE_NOTIFICATIONS).unwrap_err(),
        AxErr::NotImplemented
    );
}
