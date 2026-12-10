//! The engine's view of the system (DESIGN 19.5): the [`AxBackend`],
//! [`Platform`] and [`Clock`] traits, the AX names table, the snapshot format,
//! and the fakes the engine is tested against. Only fm-ax-live implements the
//! traits for real today; a Linux backend (fm-atspi-live, LINUX-VIABILITY
//! 4.3) is meant to implement them too, translating AT-SPI into the AX
//! vocabulary here. The default methods marked as seams keep the Mac's
//! behaviour, so such a backend overrides them without the engine
//! assuming AX specifics.

use std::time::{Duration, Instant};

use fm_proto::errors::ErrorCode;
use fm_proto::ids::AppSpec;
use serde::{Deserialize, Serialize};

pub mod capture;
pub mod fake;
pub mod global;
pub mod input;
pub mod mouse;
pub mod names;
pub mod observe;
pub mod record;
pub mod snapshot;

/// A process id.
pub type Pid = i32;

/// A rectangle in top-left points: origin `x`, `y`, size `w`, `h`, in the
/// backend's [`CoordSpace`] (global on the Mac). Serialized as
/// `[x, y, w, h]` (the snapshot format's `AXFrame`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(from = "[f64; 4]", into = "[f64; 4]")]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }

    pub fn contains(&self, px: f64, py: f64) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0.0 || self.h <= 0.0
    }
}

impl From<[f64; 4]> for Rect {
    fn from(a: [f64; 4]) -> Rect {
        Rect::new(a[0], a[1], a[2], a[3])
    }
}

impl From<Rect> for [f64; 4] {
    fn from(r: Rect) -> [f64; 4] {
        [r.x, r.y, r.w, r.h]
    }
}

/// An attribute value read from or written to an element.
#[derive(Debug, Clone, PartialEq)]
pub enum AxValue<E> {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Url(String),
    Point(f64, f64),
    Size(f64, f64),
    Rect(Rect),
    /// Location and length.
    Range(i64, i64),
    El(E),
    List(Vec<AxValue<E>>),
    /// A value of a type we do not convert, described.
    Other(String),
}

impl<E> AxValue<E> {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            AxValue::Str(s) | AxValue::Url(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            AxValue::Bool(b) => Some(*b),
            AxValue::Int(i) => Some(*i != 0),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            AxValue::Int(i) => Some(*i as f64),
            AxValue::Float(f) => Some(*f),
            _ => None,
        }
    }

    pub fn as_el(&self) -> Option<&E> {
        match self {
            AxValue::El(e) => Some(e),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[AxValue<E>]> {
        match self {
            AxValue::List(l) => Some(l),
            _ => None,
        }
    }
}

/// The coordinate space of a backend's frames and points (a seam for
/// Linux, LINUX-VIABILITY 4.3 item 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CoordSpace {
    /// One space for all displays, origin at the top-left of the main
    /// display (the Mac).
    #[default]
    Global,
    /// Each window has its own space with its origin at the window's
    /// top-left (Wayland: AT-SPI's WINDOW coordinate type). Window frames
    /// then say nothing about where windows are relative to each other.
    WindowRelative,
}

/// How strongly [`AxBackend::enable_tree`] asks an app to build its tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TreeMode {
    /// The normal request (the Mac: `AXManualAccessibility`).
    Manual,
    /// The stronger fallback for a browser that ignores [`TreeMode::Manual`]
    /// (the Mac: `AXEnhancedUserInterface`, which disturbs window animations
    /// and window managers, so it is asked for only when needed).
    Enhanced,
}

/// What [`AxBackend::enable_tree`] achieved.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TreeSwitch {
    /// The request was accepted; the tree fills in its own time.
    Enabled,
    /// The app builds its tree only when started a certain way (Linux:
    /// `--force-renderer-accessibility`, `GNOME_ACCESSIBILITY=1`); the hint
    /// says how, for the user.
    NeedsRestart(String),
    /// This backend cannot switch this app's tree on.
    Unsupported,
}

/// The error text of a [`Platform`] that cannot post key events to one
/// process (the default of [`Platform::post_keys`]).
pub const NO_KEY_POSTING: &str = "pid-targeted key events are not available";

/// AX errors, as AXError codes map to them. Another backend maps its own
/// failures onto the same kinds (AT-SPI: no reply is `CannotComplete`, an
/// unknown object `InvalidElement`, an unknown interface or method
/// `AttributeUnsupported` or `ActionUnsupported`, an unreachable bus
/// `ApiDisabled`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AxErr {
    /// Accessibility is not granted (kAXErrorAPIDisabled).
    ApiDisabled,
    /// The app did not answer in time (kAXErrorCannotComplete).
    CannotComplete,
    /// The element no longer exists.
    InvalidElement,
    AttributeUnsupported,
    ActionUnsupported,
    /// The attribute exists but has no value.
    NoValue,
    IllegalArgument,
    /// The app does not implement accessibility.
    NotImplemented,
    /// Any other AXError code.
    Failure(i32),
    /// The backend refused the step by policy before sending anything (the
    /// Linux action-name rules, LINUX-SPIKES spike 2: an app's own
    /// `delete`, `trash`, `format`, `quit` actions). Never produced on the
    /// Mac.
    Refused,
}

impl std::fmt::Display for AxErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            AxErr::ApiDisabled => "accessibility is not granted",
            AxErr::CannotComplete => "the app did not answer in time",
            AxErr::InvalidElement => "the element no longer exists",
            AxErr::AttributeUnsupported => "attribute not supported",
            AxErr::ActionUnsupported => "action not supported",
            AxErr::NoValue => "no value",
            AxErr::IllegalArgument => "illegal argument",
            AxErr::NotImplemented => "the app does not implement accessibility",
            AxErr::Failure(c) => return write!(f, "AX error {c}"),
            AxErr::Refused => "refused by the action rules",
        };
        f.write_str(s)
    }
}

impl std::error::Error for AxErr {}

/// The catalogue code for an AX error (DESIGN 19.5). `InvalidElement` is
/// `stale_ref` here; the engine first tries to re-resolve the ref (DESIGN 7).
pub fn ax_err_to_code(e: AxErr) -> ErrorCode {
    match e {
        AxErr::ApiDisabled => ErrorCode::PermissionMissing,
        AxErr::CannotComplete => ErrorCode::AxTimeout,
        AxErr::InvalidElement => ErrorCode::StaleRef,
        AxErr::AttributeUnsupported | AxErr::ActionUnsupported => ErrorCode::NotSettable,
        AxErr::IllegalArgument => ErrorCode::InvalidArgs,
        AxErr::NotImplemented => ErrorCode::TreeUnavailable,
        AxErr::NoValue | AxErr::Failure(_) => ErrorCode::Internal,
        AxErr::Refused => ErrorCode::RefusedApp,
    }
}

/// AX access to apps. The engine is generic over it.
pub trait AxBackend: Send + Sync + 'static {
    /// An element handle. Equality and hashing identify the same UI element.
    type El: Clone + Eq + std::hash::Hash + Send + Sync + std::fmt::Debug + 'static;

    /// The silent Accessibility check (never prompts).
    fn trusted(&self) -> bool;
    fn app_element(&self, pid: Pid) -> Self::El;
    fn pid_of(&self, el: &Self::El) -> Result<Pid, AxErr>;
    /// Several attributes in one round trip; unsupported or empty ones are `None`.
    fn attrs(
        &self,
        el: &Self::El,
        names: &[&'static str],
    ) -> Result<Vec<Option<AxValue<Self::El>>>, AxErr>;
    /// One attribute: `Ok(None)` when it exists without a value.
    fn attr(&self, el: &Self::El, name: &'static str) -> Result<Option<AxValue<Self::El>>, AxErr>;
    fn attr_names(&self, el: &Self::El) -> Result<Vec<String>, AxErr>;
    fn action_names(&self, el: &Self::El) -> Result<Vec<String>, AxErr>;
    fn settable(&self, el: &Self::El, name: &'static str) -> Result<bool, AxErr>;
    fn set_attr(
        &self,
        el: &Self::El,
        name: &'static str,
        v: AxValue<Self::El>,
    ) -> Result<(), AxErr>;
    fn perform(&self, el: &Self::El, action: &'static str) -> Result<(), AxErr>;
    /// The element at a point in the backend's [`CoordSpace`], within `app`.
    /// A window-relative backend cannot answer a global point; the engine
    /// should use [`AxBackend::element_at_in`], which works on both.
    fn element_at(&self, app: &Self::El, x: f64, y: f64) -> Result<Option<Self::El>, AxErr>;
    /// The coordinate space of every frame, point and size this backend
    /// reads or takes. Seam: the default is the Mac's, global.
    fn coord_space(&self) -> CoordSpace {
        CoordSpace::Global
    }
    /// The element at `x`, `y` measured from the top-left of `window`, within
    /// `app`: the way the engine reports positions to agents ("in the window
    /// frame"). Seam: the default, for a global backend, adds the window's
    /// origin (its `AXFrame`, else `AXPosition`) and asks
    /// [`AxBackend::element_at`]; a window-relative backend overrides it.
    fn element_at_in(
        &self,
        app: &Self::El,
        window: &Self::El,
        x: f64,
        y: f64,
    ) -> Result<Option<Self::El>, AxErr> {
        let v = self.attrs(window, &[names::attr::AXFrame, names::attr::AXPosition])?;
        let (ox, oy) = match (v.first().cloned().flatten(), v.get(1).cloned().flatten()) {
            (Some(AxValue::Rect(r)), _) => (r.x, r.y),
            (_, Some(AxValue::Point(px, py))) => (px, py),
            _ => return Err(AxErr::NoValue),
        };
        self.element_at(app, ox + x, oy + y)
    }
    /// A stable id for a window element: the same id [`Platform::windows`]
    /// lists for that window (`CgWindow::id`, shown to agents as `w<id>`).
    /// Seam: the default answers `Ok(None)`, and the engine then matches
    /// the window to [`Platform::windows`] by pid and bounds (the Mac today;
    /// `_AXUIElementGetWindow` would be its exact mapping). A Wayland backend
    /// must answer, because there every window's origin is (0, 0) and two
    /// windows of one app with the same size cannot be told apart by bounds.
    fn window_id(&self, window: &Self::El) -> Result<Option<u32>, AxErr> {
        let _ = window;
        Ok(None)
    }
    /// Asks app `pid` to build its accessibility tree (Chromium and Electron
    /// build it only for an assistive technology). Seam: the default is the
    /// Mac's way, a set of `AXManualAccessibility` ([`TreeMode::Manual`]) or
    /// `AXEnhancedUserInterface` ([`TreeMode::Enhanced`]) to true on the app
    /// element, whose error is returned as is. Linux enablement is global
    /// plus launch flags, so a backend there may answer
    /// [`TreeSwitch::NeedsRestart`] or [`TreeSwitch::Unsupported`].
    fn enable_tree(&self, pid: Pid, mode: TreeMode) -> Result<TreeSwitch, AxErr> {
        let name = match mode {
            TreeMode::Manual => names::attr::AXManualAccessibility,
            TreeMode::Enhanced => names::attr::AXEnhancedUserInterface,
        };
        self.set_attr(&self.app_element(pid), name, AxValue::Bool(true))?;
        Ok(TreeSwitch::Enabled)
    }
    /// Whether app `pid`'s tree switch for `mode` reads on: `Some` when the
    /// app answers (Electron and Chromium answer reads of the attribute),
    /// `None` when it does not. Seam: the default reads the Mac attribute
    /// on the app element.
    fn tree_on(&self, pid: Pid, mode: TreeMode) -> Result<Option<bool>, AxErr> {
        let name = match mode {
            TreeMode::Manual => names::attr::AXManualAccessibility,
            TreeMode::Enhanced => names::attr::AXEnhancedUserInterface,
        };
        match self.attr(&self.app_element(pid), name) {
            Ok(v) => Ok(v.and_then(|v| v.as_bool())),
            Err(AxErr::AttributeUnsupported) | Err(AxErr::NoValue) => Ok(None),
            Err(e) => Err(e),
        }
    }
    /// Turns a switch Familiar made back off, when the app's sessions end or
    /// it has been idle (the side effects should not outlast the work).
    /// Seam: the default sets the Mac attribute to false.
    fn disable_tree(&self, pid: Pid, mode: TreeMode) -> Result<(), AxErr> {
        let name = match mode {
            TreeMode::Manual => names::attr::AXManualAccessibility,
            TreeMode::Enhanced => names::attr::AXEnhancedUserInterface,
        };
        self.set_attr(&self.app_element(pid), name, AxValue::Bool(false))
    }
    fn param_attr(
        &self,
        el: &Self::El,
        name: &'static str,
        p: AxValue<Self::El>,
    ) -> Result<Option<AxValue<Self::El>>, AxErr>;
    /// The messaging timeout for every AX call this process makes, to any
    /// app. Process-wide on purpose: a timeout set on one element handle
    /// applies to that handle only, not to equal handles or children, so the
    /// live backend sets it on the system-wide element (no message is sent).
    /// On Linux it is the D-Bus method call timeout of the connection, with
    /// the same meaning.
    fn set_timeout(&self, seconds: f32);
    /// Starts delivering `notifications` from app `pid` (DESIGN 19.2
    /// "Observer"). Events queue in the returned subscription until drained;
    /// dropping it unregisters. Backends that cannot observe answer
    /// `NotImplemented`, and the engine then polls. The subscription carries
    /// names from [`names::notification`] over a channel, with no run loop
    /// types, so a Linux backend maps AT-SPI events onto the same names.
    fn subscribe(
        &self,
        pid: Pid,
        notifications: &[&'static str],
    ) -> Result<observe::Subscription<Self::El>, AxErr> {
        let _ = (pid, notifications);
        Err(AxErr::NotImplemented)
    }
}

/// How an app is configured to show itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationPolicy {
    #[default]
    Regular,
    Accessory,
    Prohibited,
}

/// A running app (NSWorkspace plus proc_pidinfo).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningApp {
    pub pid: Pid,
    /// Process start time (from proc_pidinfo), guarding against pid reuse.
    pub start_time: u64,
    /// The app's identity: its bundle id on the Mac, its desktop entry id
    /// on Linux (for example `org.gnome.TextEditor`). The field keeps its
    /// Mac name; [`RunningApp::app_id`] reads it under the neutral one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default)]
    pub frontmost: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub policy: ActivationPolicy,
}

impl RunningApp {
    /// The app's identity under its neutral name: the bundle id on the Mac,
    /// the desktop entry id on Linux (`fm_proto::os::Os::app_id_word`).
    pub fn app_id(&self) -> Option<&str> {
        self.bundle_id.as_deref()
    }
}

/// A window from CGWindowListCopyWindowInfo (no titles: those need Screen Recording).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CgWindow {
    pub id: u32,
    pub pid: Pid,
    pub bounds: Rect,
    pub layer: i32,
    pub on_screen: bool,
    /// Front-to-back position (0 is frontmost).
    pub order: u32,
}

/// What `mac_open` asks the platform to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenSpec {
    pub app: AppSpec,
    pub file: Option<String>,
    pub url: Option<String>,
    /// Never true in M1 (take-over acts as Never).
    pub activate: bool,
}

/// Secure event input (`IsSecureEventInputEnabled`): a password prompt
/// somewhere holds the keyboard for itself (DESIGN 11.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SecureInput {
    #[default]
    Off,
    /// On, held by this process when the system says which one.
    On(Option<Pid>),
}

impl SecureInput {
    /// True when secure input may guard `pid`'s keyboard: on and held by
    /// `pid`, or on with no holder known. Keys posted to one process cannot
    /// reach a prompt in another (the lock screen's `loginwindow`, say).
    pub fn guards(self, pid: Pid) -> bool {
        match self {
            SecureInput::Off => false,
            SecureInput::On(holder) => holder.is_none_or(|h| h == pid),
        }
    }
}

/// The `.app` bundles that strictly enclose `path`, innermost first:
/// `/A.app/Contents/Library/LoginItems/B.app` gives `/A.app`.
pub fn container_bundle_paths(path: &str) -> Vec<String> {
    let p = path.trim_end_matches('/');
    let mut out = Vec::new();
    let mut end = 0;
    while let Some(i) = p[end..].find(".app/") {
        let stop = end + i + ".app".len();
        out.push(p[..stop].to_string());
        end = stop + 1;
    }
    out.reverse();
    out
}

/// Apps, windows and launching.
pub trait Platform: Send + Sync + 'static {
    fn running_apps(&self) -> Vec<RunningApp>;
    fn frontmost_pid(&self) -> Option<Pid>;
    fn process_start(&self, pid: Pid) -> Option<u64>;
    fn windows(&self) -> Vec<CgWindow>;
    /// Whether the app at `app_path` contains `relative` (the Electron
    /// framework inside a bundle). A system without bundles may answer
    /// false; detection then relies on what else it knows.
    fn bundle_contains(&self, app_path: &str, relative: &str) -> bool {
        std::path::Path::new(app_path).join(relative).exists()
    }
    /// Whether [`Platform::post_keys`] can deliver key events to one process.
    /// Seam: the default is false, like `post_keys`' own default, and the
    /// engine then posts nothing and answers `needs_takeover`. A platform
    /// that implements `post_keys` answers true (the Mac); Linux has no
    /// pid-targeted posting.
    fn can_post_keys(&self) -> bool {
        false
    }
    /// Launches or reopens without activating (M1), returning the pid.
    fn open_app(&self, spec: &OpenSpec, timeout: Duration) -> Result<Pid, String>;
    /// The bundle identifier of the app bundle at `path` (`~/` allowed),
    /// read without launching it; `None` when it is not a readable bundle.
    /// On Linux: the app id of the desktop entry or executable at `path`.
    fn bundle_id_at(&self, path: &str) -> Option<String>;
    /// The bundle ids of the app bundles that enclose `path` (a login item
    /// or helper app inside another app), innermost first; `path` itself is
    /// not one of them. Read with [`Platform::bundle_id_at`], so nothing runs.
    fn container_bundle_ids(&self, path: &str) -> Vec<String> {
        container_bundle_paths(path)
            .iter()
            .filter_map(|p| self.bundle_id_at(p))
            .collect()
    }
    /// The language System Settings shows (the first of its
    /// `AppleLanguages`, a BCP 47 tag such as `de-DE`), when known. Seam:
    /// the default is `None` (unknown).
    fn settings_language(&self) -> Option<String> {
        None
    }
    /// Posts key events to one process only (`CGEventPostToPid`), never to
    /// the global event stream: each event carries its own modifier flags,
    /// and every key down is followed by its key up. `Err` when the events
    /// could not be posted.
    fn post_keys(&self, pid: Pid, events: &[input::KeyEvent]) -> Result<(), String> {
        let _ = (pid, events);
        Err(NO_KEY_POSTING.into())
    }
    /// Whether [`Platform::post_mouse`] can deliver mouse events to one
    /// process (M3). Seam: the default is false, and the engine then posts
    /// nothing and answers `needs_takeover`.
    fn can_post_mouse(&self) -> bool {
        false
    }
    /// Posts mouse events to one process only (`CGEventPostToPid`), never
    /// to the global event stream, so the real cursor does not move. Each
    /// event carries its own flags and the window-under-pointer fields; a
    /// button that went down is always released. `Err` when the events could
    /// not be posted.
    fn post_mouse(&self, pid: Pid, events: &[mouse::MouseEvent]) -> Result<(), String> {
        let _ = (pid, events);
        Err(mouse::NO_MOUSE_POSTING.into())
    }
    /// Whether this platform can take screenshots at all (whatever the
    /// permission says). Seam: the default is false (Linux today), so the
    /// engine says screenshots are not available here instead of asking for
    /// a permission that does not exist.
    fn can_capture(&self) -> bool {
        false
    }
    /// The silent Screen Recording check (the Mac:
    /// `CGPreflightScreenCaptureAccess`), which never prompts. Seam: the
    /// default is false, so no capture is ever asked for.
    fn screen_capture_allowed(&self) -> bool {
        false
    }
    /// The displays, in global top-left points. Seam: the default is none.
    fn displays(&self) -> Vec<capture::Display> {
        Vec::new()
    }
    /// One window (`CgWindow::id`) by itself, covered or not, without
    /// raising it. Called only after [`Platform::screen_capture_allowed`]
    /// answered true. Seam: the default is `NotImplemented`.
    fn capture_window(
        &self,
        window_id: u32,
        opts: &capture::CaptureOpts,
    ) -> Result<capture::Image, capture::CaptureErr> {
        let _ = (window_id, opts);
        Err(capture::CaptureErr::NotImplemented)
    }
    /// One display without the windows of `exclude_pids` and the windows
    /// `exclude_window_ids` (Familiar's own and every refused app's). Called
    /// only after [`Platform::screen_capture_allowed`] answered true. Seam:
    /// the default is `NotImplemented`.
    fn capture_display(
        &self,
        display_id: u32,
        exclude_pids: &[Pid],
        exclude_window_ids: &[u32],
        opts: &capture::CaptureOpts,
    ) -> Result<capture::Image, capture::CaptureErr> {
        let _ = (display_id, exclude_pids, exclude_window_ids, opts);
        Err(capture::CaptureErr::NotImplemented)
    }
    /// The image as a PNG or JPEG file. Seam: the default writes an
    /// uncompressed PNG in pure Rust and has no JPEG.
    fn encode(&self, img: &capture::Image, enc: capture::Encoding) -> Result<Vec<u8>, String> {
        match enc {
            capture::Encoding::Png => Ok(capture::encode_png(img)),
            capture::Encoding::Jpeg(_) => Err(capture::NO_JPEG.into()),
        }
    }
    /// Time since the user's last real input (keyboard, mouse, trackpad),
    /// for the user-active guard (DECISIONS 25). `None` when the platform
    /// cannot tell, and then no step ever brings an app forward.
    fn since_user_input(&self) -> Option<Duration> {
        None
    }
    /// Asks the system to bring the app forward (cooperative activation,
    /// DECISIONS 25). `Ok` means the request was sent, not that the app is
    /// frontmost now: the caller reads `frontmost_pid` to know.
    fn activate(&self, pid: Pid) -> Result<(), String> {
        let _ = pid;
        Err("bringing an app forward is not available".into())
    }
    /// Whether secure event input is on, and which process holds it. Seam:
    /// the default is off (a system without it).
    fn secure_input(&self) -> SecureInput {
        SecureInput::Off
    }
    /// Hides the app again (`NSRunningApplication hide`), after a step that
    /// brought a hidden app forward. `Err` when it could not be asked.
    fn hide(&self, pid: Pid) -> Result<(), String> {
        let _ = pid;
        Err("hiding an app is not available".into())
    }
    /// Asks the app to quit the way its own Quit menu item does
    /// (`NSRunningApplication terminate`), so it can still ask to save.
    /// Nothing is sent to the app through accessibility (DECISIONS 28: the
    /// way a refused app may be quit). `Ok` means the request was sent, not
    /// that the app has quit: the caller watches the process.
    fn terminate(&self, pid: Pid) -> Result<(), String> {
        let _ = pid;
        Err("quitting an app is not available".into())
    }
    /// Whether the user's screen is locked (the Mac: the session
    /// dictionary's `CGSSessionScreenIsLocked`). While it is, accessibility
    /// answers with nothing useful (AXWindows lists the application element
    /// itself). `None` when the platform cannot tell.
    fn screen_locked(&self) -> Option<bool> {
        None
    }
    /// Whether [`Platform::post_global`] can post to the global event
    /// stream (take-over, DESIGN 8.2). Seam: the default is false, and
    /// take-over then answers `needs_takeover` with nothing posted.
    fn can_post_global(&self) -> bool {
        false
    }
    /// Posts one event to the global HID event stream (the Mac:
    /// `CGEventPost` at the HID tap): a mouse event moves the real cursor
    /// and a key goes to the frontmost app. Take-over only, under its lease;
    /// one event at a time, so the caller checks the user-active guard and
    /// records what is down between events. `Err` when it was not posted.
    fn post_global(&self, ev: &global::GlobalEvent) -> Result<(), String> {
        let _ = ev;
        Err(global::NO_GLOBAL_POSTING.into())
    }
    /// The real cursor's position in global top-left points, when known.
    fn cursor_position(&self) -> Option<(f64, f64)> {
        None
    }
    /// Puts the real cursor at a global point without posting a mouse
    /// event (restoring it after take-over). `Err` when it could not.
    fn warp_cursor(&self, x: f64, y: f64) -> Result<(), String> {
        let _ = (x, y);
        Err("moving the cursor is not available".into())
    }
}

/// Time, so tests never sleep.
pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> Instant;
    /// FakeClock advances instead of sleeping.
    fn sleep(&self, d: Duration);
}

/// The real clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, d: Duration) {
        std::thread::sleep(d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_bundles_are_the_enclosing_apps_innermost_first() {
        assert_eq!(
            container_bundle_paths(
                "/System/Applications/Passwords.app/Contents/Library/LoginItems/PasswordsMenuBarExtra.app"
            ),
            vec!["/System/Applications/Passwords.app"]
        );
        assert_eq!(
            container_bundle_paths("/A.app/Contents/Helpers/B.app/Contents/C.app/"),
            vec!["/A.app/Contents/Helpers/B.app", "/A.app"]
        );
        assert!(container_bundle_paths("/Applications/TextEdit.app").is_empty());
        assert!(container_bundle_paths("/Applications/My.apps/X").is_empty());
        let p = fake::FakePlatform::new();
        p.add_bundle("/System/Applications/Passwords.app", "com.apple.Passwords");
        assert_eq!(
            p.container_bundle_ids(
                "/System/Applications/Passwords.app/Contents/Library/LoginItems/PasswordsMenuBarExtra.app"
            ),
            vec!["com.apple.Passwords"]
        );
    }

    #[test]
    fn rect_serializes_as_array() {
        let r = Rect::new(612.0, 140.0, 900.0, 700.0);
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            "[612.0,140.0,900.0,700.0]"
        );
        let back: Rect = serde_json::from_str("[612,140,900,700]").unwrap();
        assert_eq!(back, r);
        assert!(r.contains(612.0, 140.0));
        assert!(!r.contains(1512.0, 140.0));
    }

    #[test]
    fn ax_errors_map_to_catalogue_codes() {
        assert_eq!(ax_err_to_code(AxErr::CannotComplete), ErrorCode::AxTimeout);
        assert_eq!(ax_err_to_code(AxErr::InvalidElement), ErrorCode::StaleRef);
        assert_eq!(
            ax_err_to_code(AxErr::ApiDisabled),
            ErrorCode::PermissionMissing
        );
        assert_eq!(
            ax_err_to_code(AxErr::NotImplemented),
            ErrorCode::TreeUnavailable
        );
        assert_eq!(ax_err_to_code(AxErr::Failure(-25200)), ErrorCode::Internal);
        assert_eq!(AxErr::Failure(-1).to_string(), "AX error -1");
        assert_eq!(ax_err_to_code(AxErr::Refused), ErrorCode::RefusedApp);
    }

    #[test]
    fn value_accessors() {
        let v: AxValue<u8> = AxValue::List(vec![AxValue::El(3), AxValue::Str("a".into())]);
        let l = v.as_list().unwrap();
        assert_eq!(l[0].as_el(), Some(&3));
        assert_eq!(l[1].as_str(), Some("a"));
        assert_eq!(AxValue::<u8>::Int(1).as_bool(), Some(true));
        assert_eq!(AxValue::<u8>::Float(1.5).as_f64(), Some(1.5));
    }

    #[test]
    fn system_clock_moves() {
        let c = SystemClock;
        let a = c.now();
        c.sleep(Duration::from_millis(1));
        assert!(c.now() > a);
    }
}
