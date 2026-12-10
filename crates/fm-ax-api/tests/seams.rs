//! The trait seams for a second backend (LINUX-VIABILITY 4.3, decision 27):
//! their defaults keep the Mac's behaviour, and the fakes can play a
//! backend that answers them differently.

use fm_ax_api::fake::{FakeAx, FakeEl, FakePlatform};
use fm_ax_api::names::attr;
use fm_ax_api::snapshot::Snapshot;
use fm_ax_api::{
    ActivationPolicy, AxBackend, AxErr, AxValue, CgWindow, CoordSpace, NO_KEY_POSTING, OpenSpec,
    Pid, Platform, RunningApp, TreeMode, TreeSwitch,
};

const TEXTEDIT: &str = include_str!("../testdata/textedit.json");

fn fake() -> FakeAx {
    FakeAx::from_snapshot(Snapshot::from_json(TEXTEDIT).unwrap()).unwrap()
}

/// A backend that overrides nothing it does not have to, so every seam
/// answers with its trait default.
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
    fn set_attr(&self, el: &FakeEl, name: &'static str, v: AxValue<FakeEl>) -> Result<(), AxErr> {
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

#[test]
fn the_default_coordinate_space_is_global() {
    assert_eq!(Bare(fake()).coord_space(), CoordSpace::Global);
    assert_eq!(fake().coord_space(), CoordSpace::Global);
    assert_eq!(CoordSpace::default(), CoordSpace::Global);
}

fn check_element_at_in<B: AxBackend<El = FakeEl>>(b: &B) {
    let app = b.app_element(812);
    let win = FakeEl(2);
    // The window's frame starts at (612, 140); the Bold button sits at
    // (620, 172) globally, so (10, 34) inside the window.
    assert_eq!(
        b.element_at_in(&app, &win, 10.0, 34.0).unwrap(),
        b.element_at(&app, 622.0, 174.0).unwrap()
    );
    assert_eq!(
        b.element_at_in(&app, &win, 10.0, 34.0).unwrap(),
        Some(FakeEl(4))
    );
    // A point inside the window that hits no child is the window.
    assert_eq!(
        b.element_at_in(&app, &win, 1.0, 1.0).unwrap(),
        Some(FakeEl(2))
    );
}

#[test]
fn element_at_in_measures_from_the_window_top_left() {
    check_element_at_in(&Bare(fake()));
    check_element_at_in(&fake());
}

#[test]
fn element_at_in_uses_the_position_when_there_is_no_frame() {
    let f = fake();
    f.with_tree(|t| {
        t.set(2, attr::AXFrame, serde_json::Value::Null);
        t.set(2, attr::AXPosition, serde_json::json!([612, 140]));
    });
    let app = f.app_element(812);
    assert_eq!(
        f.element_at_in(&app, &FakeEl(2), 10.0, 34.0).unwrap(),
        Some(FakeEl(4))
    );
    // The application element has neither, so it has no origin.
    assert_eq!(
        f.element_at_in(&app, &FakeEl(1), 0.0, 0.0).unwrap_err(),
        AxErr::NoValue
    );
}

#[test]
fn window_ids_default_to_none_and_the_fake_can_answer_them() {
    assert_eq!(Bare(fake()).window_id(&FakeEl(2)), Ok(None));
    let f = fake();
    assert_eq!(f.window_id(&FakeEl(2)), Ok(None));
    f.set_window_id(2, 4821);
    assert_eq!(f.window_id(&FakeEl(2)), Ok(Some(4821)));
    assert_eq!(f.window_id(&FakeEl(99_999)), Err(AxErr::InvalidElement));
    // Asking for an id is not an AX call the engine's call counts see.
    assert!(f.calls().is_empty());
}

#[test]
fn enable_tree_defaults_to_the_mac_attributes() {
    let b = Bare(fake());
    // TextEdit does not take the attribute: the set's error comes back.
    assert_eq!(
        b.enable_tree(812, TreeMode::Manual),
        Err(AxErr::AttributeUnsupported)
    );
    b.0.on_set(1, attr::AXManualAccessibility, |_, _| {});
    b.0.on_set(1, attr::AXEnhancedUserInterface, |_, _| {});
    assert_eq!(
        b.enable_tree(812, TreeMode::Manual),
        Ok(TreeSwitch::Enabled)
    );
    assert_eq!(
        b.enable_tree(812, TreeMode::Enhanced),
        Ok(TreeSwitch::Enabled)
    );
    let sets: Vec<(u64, String)> = b.0.sets().into_iter().map(|(id, n, _)| (id, n)).collect();
    assert_eq!(
        sets,
        vec![
            (1, attr::AXManualAccessibility.to_string()),
            (1, attr::AXManualAccessibility.to_string()),
            (1, attr::AXEnhancedUserInterface.to_string()),
        ]
    );
    assert!(b.0.sets().iter().all(|(_, _, v)| *v == AxValue::Bool(true)));
}

/// A platform with only the required methods.
struct BarePlatform;

impl Platform for BarePlatform {
    fn running_apps(&self) -> Vec<RunningApp> {
        Vec::new()
    }
    fn frontmost_pid(&self) -> Option<Pid> {
        None
    }
    fn process_start(&self, _: Pid) -> Option<u64> {
        None
    }
    fn windows(&self) -> Vec<CgWindow> {
        Vec::new()
    }
    fn open_app(&self, _: &OpenSpec, _: std::time::Duration) -> Result<Pid, String> {
        Err("no".into())
    }
    fn bundle_id_at(&self, _: &str) -> Option<String> {
        None
    }
}

#[test]
fn key_posting_is_optional() {
    assert!(!BarePlatform.can_post_keys());
    assert_eq!(BarePlatform.post_keys(1, &[]), Err(NO_KEY_POSTING.into()));
    let p = FakePlatform::new();
    assert!(p.can_post_keys());
    p.set_can_post_keys(false);
    assert!(!p.can_post_keys());
    p.set_can_post_keys(true);
    assert!(p.can_post_keys());
}

#[test]
fn bundle_contains_answers_false_without_a_bundle() {
    assert!(!BarePlatform.bundle_contains("/nonexistent/App.app", "Contents"));
}

#[test]
fn app_id_reads_the_bundle_id() {
    let mut a = RunningApp {
        pid: 1,
        start_time: 1,
        bundle_id: Some("org.gnome.TextEditor".into()),
        name: "Text Editor".into(),
        path: None,
        frontmost: false,
        hidden: false,
        policy: ActivationPolicy::Regular,
    };
    assert_eq!(a.app_id(), Some("org.gnome.TextEditor"));
    a.bundle_id = None;
    assert_eq!(a.app_id(), None);
}
