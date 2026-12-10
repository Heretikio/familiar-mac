//! The engine over the trait seams a second backend answers differently
//! (LINUX-VIABILITY 4.3, decision 27): window ids from the backend, a
//! platform without key posting, and an `enable_tree` that cannot switch a
//! tree on. The Mac answers each seam with its default, which the other
//! suites cover.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::*;
use fm_ax_api::fake::{FakeAx, FakeEl};
use fm_ax_api::snapshot::SnapNode;
use fm_ax_api::{AxBackend, AxErr, AxValue, CgWindow, Pid, Rect, TreeMode, TreeSwitch};
use fm_proto::errors::ErrorCode;
use serde_json::json;

/// TextEdit with a second window of the same size at the same place, and
/// two CG windows with those bounds (4821 in front, then 4822).
fn two_alike_windows() -> H {
    let h = H::new(&["textedit"]);
    h.ax.with_tree(|t| {
        t.remove(9);
        let w = SnapNode::new(8030, "AXWindow")
            .attr("AXTitle", json!("Untitled 3"))
            .attr("AXSubrole", json!("AXStandardWindow"))
            .attr("AXFrame", json!([612, 140, 900, 700]));
        t.add_child(1, w).unwrap();
        let text = SnapNode::new(8031, "AXTextArea")
            .attr("AXValue", json!("The second letter."))
            .attr("AXFrame", json!([612, 200, 900, 640]));
        t.add_child(8030, text).unwrap();
    });
    let b = Rect::new(612.0, 140.0, 900.0, 700.0);
    let cg = |id, order| CgWindow {
        id,
        pid: 812,
        bounds: b,
        layer: 0,
        on_screen: true,
        order,
    };
    h.platform.set_windows(vec![cg(4821, 0), cg(4822, 1)]);
    h
}

#[test]
fn window_ids_from_the_backend_win_over_bounds() {
    // Matched by bounds and order (the Mac): the second AX window is w4822.
    let h = two_alike_windows();
    let e = h.engine();
    let t = ok(&e, &ctx("s1"), "mac_read", json!({"window": "w4822"}));
    assert!(t.contains("The second letter."), "{t}");
    // A backend that knows the ids says the opposite, and is believed.
    let h = two_alike_windows();
    h.ax.set_window_id(2, 4822);
    h.ax.set_window_id(8030, 4821);
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(&e, &c, "mac_read", json!({"window": "w4822"}));
    assert!(t.contains("Dear Sam"), "{t}");
    assert!(!t.contains("The second letter."), "{t}");
    let t = ok(&e, &c, "mac_read", json!({"window": "w4821"}));
    assert!(t.contains("The second letter."), "{t}");
    let t = ok(&e, &c, "mac_context", json!({}));
    assert!(t.contains("w4822 \"Untitled 2\""), "{t}");
    assert!(t.contains("w4821 \"Untitled 3\""), "{t}");
}

#[test]
fn a_platform_without_key_posting_needs_takeover_and_posts_nothing() {
    let h = H::new(&["textedit"]);
    h.ax.with_tree(|t| t.remove(9));
    h.platform.set_post_result(Ok(()));
    h.platform.set_can_post_keys(false);
    let e = h.engine();
    let c = ctx("s1");
    let r = fails(
        &e,
        &c,
        "mac_key",
        json!({"text": "cmd+b", "app": "TextEdit"}),
        ErrorCode::NeedsTakeover,
    );
    assert!(r.contains(fm_ax_api::NO_KEY_POSTING), "{r}");
    assert!(h.platform.posted().is_empty());
}

/// A backend whose `enable_tree` answers `answer` (Linux: a restart hint,
/// or no way at all), counting the calls; everything else is the fake.
struct NoSwitch {
    inner: Arc<FakeAx>,
    answer: TreeSwitch,
    asked: AtomicUsize,
}

impl AxBackend for NoSwitch {
    type El = FakeEl;
    fn trusted(&self) -> bool {
        self.inner.trusted()
    }
    fn app_element(&self, pid: Pid) -> FakeEl {
        self.inner.app_element(pid)
    }
    fn pid_of(&self, el: &FakeEl) -> Result<Pid, AxErr> {
        self.inner.pid_of(el)
    }
    fn attrs(
        &self,
        el: &FakeEl,
        names: &[&'static str],
    ) -> Result<Vec<Option<AxValue<FakeEl>>>, AxErr> {
        self.inner.attrs(el, names)
    }
    fn attr(&self, el: &FakeEl, name: &'static str) -> Result<Option<AxValue<FakeEl>>, AxErr> {
        self.inner.attr(el, name)
    }
    fn attr_names(&self, el: &FakeEl) -> Result<Vec<String>, AxErr> {
        self.inner.attr_names(el)
    }
    fn action_names(&self, el: &FakeEl) -> Result<Vec<String>, AxErr> {
        self.inner.action_names(el)
    }
    fn settable(&self, el: &FakeEl, name: &'static str) -> Result<bool, AxErr> {
        self.inner.settable(el, name)
    }
    fn set_attr(&self, el: &FakeEl, name: &'static str, v: AxValue<FakeEl>) -> Result<(), AxErr> {
        self.inner.set_attr(el, name, v)
    }
    fn perform(&self, el: &FakeEl, action: &'static str) -> Result<(), AxErr> {
        self.inner.perform(el, action)
    }
    fn element_at(&self, app: &FakeEl, x: f64, y: f64) -> Result<Option<FakeEl>, AxErr> {
        self.inner.element_at(app, x, y)
    }
    fn param_attr(
        &self,
        el: &FakeEl,
        name: &'static str,
        p: AxValue<FakeEl>,
    ) -> Result<Option<AxValue<FakeEl>>, AxErr> {
        self.inner.param_attr(el, name, p)
    }
    fn set_timeout(&self, seconds: f32) {
        self.inner.set_timeout(seconds)
    }
    fn enable_tree(&self, _pid: Pid, _mode: TreeMode) -> Result<TreeSwitch, AxErr> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        Ok(self.answer.clone())
    }
}

#[test]
fn a_tree_the_backend_cannot_switch_on_is_asked_once_and_never_set() {
    for answer in [
        TreeSwitch::Unsupported,
        TreeSwitch::NeedsRestart("start it with --force-renderer-accessibility".into()),
    ] {
        let h = H::new(&["chrome_thin"]);
        let b = Arc::new(NoSwitch {
            inner: h.ax.clone(),
            answer: answer.clone(),
            asked: AtomicUsize::new(0),
        });
        let e = h.engine_over(b.clone(), H::config());
        let c = ctx("s1");
        let t = ok(&e, &c, "mac_read", json!({"app": "Google Chrome"}));
        assert!(t.contains("Few elements"), "{answer:?}: {t}");
        // Manual, then the Chromium fallback; both answered the same way.
        assert_eq!(b.asked.load(Ordering::SeqCst), 2, "{answer:?}");
        // Recorded as refused: later calls do not ask again.
        ok(&e, &c, "mac_read", json!({"app": "Google Chrome"}));
        assert_eq!(b.asked.load(Ordering::SeqCst), 2, "{answer:?}");
        // The backend owns the switch: no Mac attribute was written.
        assert!(h.ax.sets().is_empty(), "{answer:?}: {:?}", h.ax.sets());
    }
}
