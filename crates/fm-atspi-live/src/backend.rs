//! The one `impl AxBackend` and the one `impl Platform` (scaffold, fixed).
//! Every method forwards to the module that owns it, so package 1 (reading)
//! and package 2 (acting) never edit the same file. Changing a forwarding
//! signature is an integrator change (LINUX-PACKAGES.md).

use std::sync::Arc;
use std::time::Duration;

use fm_ax_api::input::KeyEvent;
use fm_ax_api::observe::Subscription;
use fm_ax_api::{
    AxBackend, AxErr, AxValue, CgWindow, CoordSpace, OpenSpec, Pid, Platform, RunningApp, TreeMode,
    TreeSwitch,
};

use crate::{Conn, El, act, enable, events, hit, open, platform, text, tree, value};

/// The action-name rules (LINUX-SPIKES spike 2): GTK 4.22 exposes an app's
/// own actions (`view.delete-permanently-shortcut`, `row.empty-trash`,
/// `row.format`, `quit`, `kill`) as one-call AT-SPI and `org.gtk.Actions`
/// actions. Package 2 asks this before sending any app action and answers
/// [`AxErr::Refused`] when it says no; package 3 supplies the rules from the
/// refused table and settings (`fm_core::policy_linux`).
pub trait ActionPolicy: Send + Sync + 'static {
    /// Whether the app action `action` (its GTK or AT-SPI name) of the app
    /// with desktop app id `app_id` must not be sent.
    fn refused(&self, app_id: Option<&str>, action: &str) -> bool;
}

/// No rule: every action may be sent. Tests only; the daemon always passes
/// package 3's rules.
#[derive(Debug, Default, Clone, Copy)]
pub struct AllowAllActions;

impl ActionPolicy for AllowAllActions {
    fn refused(&self, _app_id: Option<&str>, _action: &str) -> bool {
        false
    }
}

/// The AT-SPI backend.
#[derive(Clone)]
pub struct AtspiAx {
    pub conn: Arc<Conn>,
    pub policy: Arc<dyn ActionPolicy>,
}

impl AtspiAx {
    pub fn new(conn: Arc<Conn>, policy: Arc<dyn ActionPolicy>) -> AtspiAx {
        AtspiAx { conn, policy }
    }
}

impl AxBackend for AtspiAx {
    type El = El;

    fn trusted(&self) -> bool {
        tree::trusted(&self.conn)
    }

    fn app_element(&self, pid: Pid) -> El {
        tree::app_element(&self.conn, pid)
    }

    fn pid_of(&self, el: &El) -> Result<Pid, AxErr> {
        tree::pid_of(&self.conn, el)
    }

    fn attrs(&self, el: &El, names: &[&'static str]) -> Result<Vec<Option<AxValue<El>>>, AxErr> {
        tree::attrs(&self.conn, el, names)
    }

    fn attr(&self, el: &El, name: &'static str) -> Result<Option<AxValue<El>>, AxErr> {
        tree::attr(&self.conn, el, name)
    }

    fn attr_names(&self, el: &El) -> Result<Vec<String>, AxErr> {
        tree::attr_names(&self.conn, el)
    }

    fn action_names(&self, el: &El) -> Result<Vec<String>, AxErr> {
        tree::action_names(&self.conn, el)
    }

    fn settable(&self, el: &El, name: &'static str) -> Result<bool, AxErr> {
        value::settable(&self.conn, el, name)
    }

    fn set_attr(&self, el: &El, name: &'static str, v: AxValue<El>) -> Result<(), AxErr> {
        value::set_attr(&self.conn, el, name, v)
    }

    fn perform(&self, el: &El, action: &'static str) -> Result<(), AxErr> {
        act::perform(&self.conn, self.policy.as_ref(), el, action)
    }

    fn element_at(&self, app: &El, x: f64, y: f64) -> Result<Option<El>, AxErr> {
        hit::element_at(&self.conn, app, x, y)
    }

    fn coord_space(&self) -> CoordSpace {
        CoordSpace::WindowRelative
    }

    fn element_at_in(&self, app: &El, window: &El, x: f64, y: f64) -> Result<Option<El>, AxErr> {
        hit::element_at_in(&self.conn, app, window, x, y)
    }

    fn window_id(&self, window: &El) -> Result<Option<u32>, AxErr> {
        tree::window_id(&self.conn, window)
    }

    fn enable_tree(&self, pid: Pid, mode: TreeMode) -> Result<TreeSwitch, AxErr> {
        enable::enable_tree(&self.conn, pid, mode)
    }

    fn tree_on(&self, pid: Pid, mode: TreeMode) -> Result<Option<bool>, AxErr> {
        enable::tree_on(&self.conn, pid, mode)
    }

    fn disable_tree(&self, pid: Pid, mode: TreeMode) -> Result<(), AxErr> {
        enable::disable_tree(&self.conn, pid, mode)
    }

    fn param_attr(
        &self,
        el: &El,
        name: &'static str,
        p: AxValue<El>,
    ) -> Result<Option<AxValue<El>>, AxErr> {
        text::param_attr(&self.conn, el, name, p)
    }

    fn set_timeout(&self, seconds: f32) {
        self.conn
            .set_timeout(Duration::from_secs_f32(seconds.max(0.001)));
    }

    fn subscribe(
        &self,
        pid: Pid,
        notifications: &[&'static str],
    ) -> Result<Subscription<El>, AxErr> {
        events::subscribe(&self.conn, pid, notifications)
    }
}

/// Apps, windows and launching on Linux.
#[derive(Clone)]
pub struct AtspiPlatform {
    pub conn: Arc<Conn>,
}

impl AtspiPlatform {
    pub fn new(conn: Arc<Conn>) -> AtspiPlatform {
        AtspiPlatform { conn }
    }
}

impl Platform for AtspiPlatform {
    fn running_apps(&self) -> Vec<RunningApp> {
        platform::running_apps(&self.conn)
    }

    fn frontmost_pid(&self) -> Option<Pid> {
        platform::frontmost_pid(&self.conn)
    }

    fn process_start(&self, pid: Pid) -> Option<u64> {
        platform::process_start(pid)
    }

    fn windows(&self) -> Vec<CgWindow> {
        platform::windows(&self.conn)
    }

    /// No bundles on Linux (fm-ax-api allows false).
    fn bundle_contains(&self, _app_path: &str, _relative: &str) -> bool {
        false
    }

    /// No pid-targeted key posting on Wayland (LINUX-VIABILITY 4.3 item 4):
    /// key tools answer `needs_takeover`.
    fn can_post_keys(&self) -> bool {
        false
    }

    fn open_app(&self, spec: &OpenSpec, timeout: Duration) -> Result<Pid, String> {
        open::open_app(&self.conn, spec, timeout)
    }

    fn bundle_id_at(&self, path: &str) -> Option<String> {
        platform::app_id_at(path)
    }

    fn post_keys(&self, _pid: Pid, _events: &[KeyEvent]) -> Result<(), String> {
        Err(fm_ax_api::NO_KEY_POSTING.into())
    }

    fn terminate(&self, pid: Pid) -> Result<(), String> {
        open::terminate(&self.conn, pid)
    }

    fn screen_locked(&self) -> Option<bool> {
        platform::screen_locked(&self.conn)
    }
}
