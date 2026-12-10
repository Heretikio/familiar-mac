//! FakeAx, FakePlatform and FakeClock behave as DESIGN 19.5 specifies.

use std::sync::Arc;
use std::time::Duration;

use fm_ax_api::fake::{FakeAx, FakeClock, FakeEl, FakeOp, FakePlatform, FaultEffect};
use fm_ax_api::names::{action, attr, param, role};
use fm_ax_api::snapshot::Snapshot;
use fm_ax_api::{AxBackend, AxErr, AxValue, CgWindow, Clock, OpenSpec, Platform, Rect};
use fm_proto::ids::AppSpec;
use serde_json::json;

const TEXTEDIT: &str = include_str!("../testdata/textedit.json");

fn fake() -> FakeAx {
    FakeAx::from_snapshot(Snapshot::from_json(TEXTEDIT).unwrap()).unwrap()
}

fn s(v: &str) -> AxValue<FakeEl> {
    AxValue::Str(v.to_string())
}

#[test]
fn loads_a_snapshot_and_answers_reads() {
    let f = fake();
    let app = f.app_element(812);
    assert_eq!(app, FakeEl(1));
    assert_eq!(f.pid_of(&FakeEl(13)).unwrap(), 812);
    assert_eq!(
        f.attr(&app, attr::AXRole).unwrap(),
        Some(s(role::AXApplication))
    );
    assert_eq!(
        f.attr(&app, attr::AXWindows).unwrap(),
        Some(AxValue::List(vec![AxValue::El(FakeEl(2))]))
    );
    assert_eq!(
        f.attr(&app, attr::AXMenuBar).unwrap(),
        Some(AxValue::El(FakeEl(20)))
    );
    assert_eq!(
        f.attr(&app, attr::AXFocusedWindow).unwrap(),
        Some(AxValue::El(FakeEl(2)))
    );
    assert_eq!(f.attr(&FakeEl(13), attr::AXTitle).unwrap(), Some(s("Save")));
    assert_eq!(
        f.attr(&FakeEl(13), attr::AXParent).unwrap(),
        Some(AxValue::El(FakeEl(9)))
    );
    assert_eq!(
        f.attr(&FakeEl(2), attr::AXFrame).unwrap(),
        Some(AxValue::Rect(Rect::new(612.0, 140.0, 900.0, 700.0)))
    );
    assert_eq!(
        f.attr(&FakeEl(7), attr::AXSelectedTextRange).unwrap(),
        Some(AxValue::Range(0, 0))
    );
    assert_eq!(
        f.attr(&FakeEl(12), attr::AXValue).unwrap(),
        Some(AxValue::Int(0))
    );
    // Present without a value, and absent.
    assert_eq!(f.attr(&FakeEl(11), attr::AXValue).unwrap(), None);
    assert_eq!(
        f.attr(&FakeEl(13), attr::AXHelp),
        Err(AxErr::AttributeUnsupported)
    );
    // Several at once: unsupported ones are None.
    assert_eq!(
        f.attrs(&FakeEl(10), &[attr::AXRole, attr::AXValue, attr::AXHelp])
            .unwrap(),
        vec![Some(s(role::AXTextField)), Some(s("Untitled 2")), None]
    );
    let kids = f.attr(&FakeEl(9), attr::AXChildren).unwrap().unwrap();
    assert_eq!(kids.as_list().unwrap().len(), 5);
    assert_eq!(
        f.action_names(&FakeEl(5)).unwrap(),
        vec!["AXPress", "AXShowMenu"]
    );
    assert!(f.settable(&FakeEl(10), attr::AXValue).unwrap());
    assert!(!f.settable(&FakeEl(13), attr::AXTitle).unwrap());
    let names = f.attr_names(&FakeEl(10)).unwrap();
    for n in [
        "AXRole",
        "AXChildren",
        "AXParent",
        "AXDescription",
        "AXValue",
    ] {
        assert!(names.iter().any(|x| x == n), "{n} missing from {names:?}");
    }
    assert_eq!(
        f.param_attr(&FakeEl(7), param::AXStringForRange, AxValue::Range(0, 4))
            .unwrap(),
        Some(s("Dear"))
    );
    // An app that was never loaded.
    let ghost = f.app_element(999);
    assert_eq!(f.attr(&ghost, attr::AXRole), Err(AxErr::InvalidElement));
}

#[test]
fn records_sets_and_performs() {
    let f = fake();
    f.set_attr(&FakeEl(10), attr::AXValue, s("Letter")).unwrap();
    assert_eq!(
        f.attr(&FakeEl(10), attr::AXValue).unwrap(),
        Some(s("Letter"))
    );
    f.perform(&FakeEl(4), action::AXPress).unwrap();
    assert_eq!(
        f.perform(&FakeEl(4), action::AXShowMenu),
        Err(AxErr::ActionUnsupported)
    );
    assert_eq!(
        f.set_attr(&FakeEl(13), attr::AXTitle, s("x")),
        Err(AxErr::AttributeUnsupported)
    );
    assert_eq!(
        f.sets(),
        vec![
            (10, "AXValue".to_string(), s("Letter")),
            (13, "AXTitle".to_string(), s("x")),
        ]
    );
    assert_eq!(
        f.performs(),
        vec![(4, "AXPress".to_string()), (4, "AXShowMenu".to_string())]
    );
    assert!(f.calls().iter().any(|c| c.op == FakeOp::Attr && c.el == 10));
    f.clear_calls();
    assert!(f.calls().is_empty());
}

#[test]
fn a_hook_closes_the_sheet() {
    let f = fake();
    f.on_perform(13, action::AXPress, |t| {
        t.remove(9);
        t.set(2, attr::AXTitle, json!("Letter.rtf"));
    });
    f.perform(&FakeEl(13), action::AXPress).unwrap();
    assert!(!f.with_tree(|t| t.contains(9)));
    assert!(
        !f.with_tree(|t| t.contains(13)),
        "the subtree went with the sheet"
    );
    assert_eq!(
        f.attr(&FakeEl(10), attr::AXValue),
        Err(AxErr::InvalidElement)
    );
    assert_eq!(
        f.attr(&FakeEl(2), attr::AXTitle).unwrap(),
        Some(s("Letter.rtf"))
    );
    assert_eq!(f.with_tree(|t| t.children(2)), vec![3, 7]);
}

#[test]
fn a_set_hook_can_ignore_writes() {
    let f = fake();
    f.on_set(7, attr::AXValue, |_, _| {});
    f.set_attr(&FakeEl(7), attr::AXValue, s("changed")).unwrap();
    assert_eq!(
        f.attr(&FakeEl(7), attr::AXValue).unwrap(),
        Some(s("Dear Sam, thanks for the letter."))
    );
    assert_eq!(f.sets().len(), 1, "the write was still sent");
}

#[test]
fn injected_cannot_complete() {
    let f = fake();
    f.fail(FakeOp::Perform, 13, AxErr::CannotComplete);
    assert_eq!(
        f.perform(&FakeEl(13), action::AXPress),
        Err(AxErr::CannotComplete)
    );
    assert_eq!(
        f.performs(),
        vec![(13, "AXPress".to_string())],
        "recorded as sent"
    );
    // Other elements and other operations are unaffected.
    f.perform(&FakeEl(4), action::AXPress).unwrap();
    assert!(f.attr(&FakeEl(13), attr::AXTitle).is_ok());
    // A one-shot fault on reads of a single attribute.
    f.inject(
        Some(FakeOp::Attr),
        Some(10),
        Some(attr::AXValue),
        FaultEffect::Error(AxErr::CannotComplete),
        Some(1),
    );
    assert_eq!(
        f.attr(&FakeEl(10), attr::AXValue),
        Err(AxErr::CannotComplete)
    );
    assert!(f.attr(&FakeEl(10), attr::AXValue).is_ok());
    f.clear_faults();
    f.perform(&FakeEl(13), action::AXPress).unwrap();
}

#[test]
fn delays_run_on_the_fake_clock_and_respect_the_timeout() {
    let clock = Arc::new(FakeClock::new());
    let f = FakeAx::with_clock(clock.clone());
    f.load_json(TEXTEDIT).unwrap();
    let start = clock.now();
    f.set_timeout(2.0);
    assert_eq!(f.timeout(), Some(2.0));

    f.delay(FakeOp::Perform, 4, Duration::from_secs(1));
    f.perform(&FakeEl(4), action::AXPress).unwrap();
    assert_eq!(clock.elapsed(), Duration::from_secs(1));

    f.inject(
        Some(FakeOp::Perform),
        Some(13),
        None,
        FaultEffect::Delay(Duration::from_secs(3)),
        Some(1),
    );
    let real = std::time::Instant::now();
    assert_eq!(
        f.perform(&FakeEl(13), action::AXPress),
        Err(AxErr::CannotComplete)
    );
    assert_eq!(
        clock.elapsed(),
        Duration::from_secs(3),
        "advanced by the 2 s timeout"
    );
    assert!(real.elapsed() < Duration::from_millis(50), "no real sleep");
    f.perform(&FakeEl(13), action::AXPress).unwrap();
    assert_eq!(clock.now() - start, Duration::from_secs(3));
    clock.sleep(Duration::from_millis(1500));
    assert_eq!(clock.elapsed(), Duration::from_millis(4500));
}

#[test]
fn elements_can_be_recreated_with_new_ids() {
    let f = fake();
    let new = f.with_tree(|t| t.recreate(13)).unwrap();
    assert_ne!(new, 13);
    assert_eq!(
        f.attr(&FakeEl(13), attr::AXTitle),
        Err(AxErr::InvalidElement)
    );
    assert_eq!(
        f.attr(&FakeEl(new), attr::AXTitle).unwrap(),
        Some(s("Save"))
    );
    assert_eq!(
        f.attr(&FakeEl(new), attr::AXParent).unwrap(),
        Some(AxValue::El(FakeEl(9)))
    );
    assert_eq!(
        *f.with_tree(|t| t.children(9)).last().unwrap(),
        new,
        "same position"
    );
    assert_eq!(
        f.attr(&FakeEl(9), attr::AXDefaultButton).unwrap(),
        Some(AxValue::El(FakeEl(new))),
        "references follow the new id"
    );
    // A whole subtree.
    let sheet = f.with_tree(|t| t.recreate(9)).unwrap();
    let kids = f.with_tree(|t| t.children(sheet));
    assert_eq!(kids.len(), 5);
    assert!(!kids.contains(&10));
    assert_eq!(
        f.with_tree(|t| t.find_by_text("Hide extension")),
        Some(kids[2])
    );
}

#[test]
fn hit_testing_finds_the_topmost_deepest_element() {
    let f = fake();
    let app = f.app_element(812);
    assert_eq!(f.element_at(&app, 1120.0, 430.0).unwrap(), Some(FakeEl(13)));
    assert_eq!(f.element_at(&app, 650.0, 600.0).unwrap(), Some(FakeEl(7)));
    assert_eq!(f.element_at(&app, 10.0, 10.0).unwrap(), None);
}

#[test]
fn trust_can_be_switched_off() {
    let f = fake();
    assert!(f.trusted());
    f.set_trusted(false);
    assert!(!f.trusted());
}

#[test]
fn fake_platform_holds_apps_windows_and_opens() {
    let p = FakePlatform::new();
    let snap = Snapshot::from_json(TEXTEDIT).unwrap();
    p.add_app(FakePlatform::app_for(&snap.app, 1_000));
    let mut finder = FakePlatform::app_for(&snap.app, 5);
    finder.pid = 300;
    finder.name = "Finder".into();
    finder.bundle_id = Some("com.apple.finder".into());
    finder.frontmost = true;
    p.add_app(finder);
    assert_eq!(p.frontmost_pid(), Some(300));
    assert_eq!(p.running_apps().iter().filter(|a| a.frontmost).count(), 1);
    assert_eq!(p.process_start(812), Some(1_000));
    assert_eq!(p.process_start(1), None);
    p.set_frontmost(Some(812));
    assert!(
        p.running_apps()
            .iter()
            .find(|a| a.pid == 812)
            .unwrap()
            .frontmost
    );
    p.set_windows(vec![CgWindow {
        id: 4821,
        pid: 812,
        bounds: Rect::new(612.0, 140.0, 900.0, 700.0),
        layer: 0,
        on_screen: true,
        order: 0,
    }]);
    assert_eq!(p.windows()[0].id, 4821);
    let spec = OpenSpec {
        app: AppSpec::parse("com.apple.TextEdit"),
        file: Some("/tmp/a.rtf".into()),
        url: None,
        activate: false,
    };
    assert!(p.open_app(&spec, Duration::from_secs(15)).is_err());
    p.set_open_result(Ok(812));
    assert_eq!(p.open_app(&spec, Duration::from_secs(15)), Ok(812));
    assert_eq!(p.opened(), vec![spec.clone(), spec]);
    p.remove_app(812);
    assert_eq!(p.frontmost_pid(), None);
}
