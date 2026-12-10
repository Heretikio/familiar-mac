//! Chromium and Electron tree switching (DESIGN 6.2, 6.4, 10.1, 15.4).
//!
//! Chromium browsers and Electron apps build their accessibility tree only
//! when they believe an assistive technology is watching. The first call
//! that resolves such an app's windows sets `AXManualAccessibility` on its
//! application element, in the background and once per app process (pid
//! plus start time). Other apps never get either attribute. The first call
//! after that which targets one of the app's windows gives it up to 1 s on
//! the Clock to fill; a Chromium browser whose web area is still empty
//! halfway through also gets `AXEnhancedUserInterface` (the fallback, set
//! only when needed because it disturbs window animations and window
//! managers). A window still empty after 1 s answers `tree_unavailable`,
//! saying the tree was just switched on.
//!
//! Full or thin is judged from the web content: the descendants of the
//! window's first `AXWebArea` for a Chromium or Electron app (their browser
//! UI is there even while the web content is empty), else the window. A
//! small native window (an alert, a palette) with at least
//! [`MIN_CONTROLS`] controls or texts besides its title bar buttons is full
//! however few elements it has.
//!
//! The `tree=` hint of `mac_context` lives here too ([`Engine::app_hints`]).

use fm_proto::os::PRODUCT;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use fm_ax_api::names::{attr, role, subrole};
use fm_ax_api::{AxBackend, AxErr, AxValue, Clock, Platform, TreeMode, TreeSwitch};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::CallContext;

use crate::context::FULL_TREE;
use crate::target::App;
use crate::walk::RawNode;
use crate::{Engine, ax_error};

/// Bundle ids of Chromium browsers, compared without case.
pub(crate) const CHROMIUM_IDS: &[&str] = &[
    "com.google.Chrome",
    "com.google.Chrome.beta",
    "com.google.Chrome.dev",
    "com.google.Chrome.canary",
    "com.microsoft.edgemac",
    "com.microsoft.edgemac.Beta",
    "com.microsoft.edgemac.Dev",
    "com.microsoft.edgemac.Canary",
    "com.brave.Browser",
    "com.brave.Browser.beta",
    "com.brave.Browser.nightly",
    "org.chromium.Chromium",
    "com.vivaldi.Vivaldi",
    "com.operasoftware.Opera",
    "com.operasoftware.OperaGX",
    "company.thebrowser.Browser",
    "company.thebrowser.dia",
];

/// What marks an Electron app, relative to its bundle.
pub(crate) const ELECTRON_FRAMEWORK: &str = "Contents/Frameworks/Electron Framework.framework";

/// How long a just switched tree gets to fill, on the Clock.
pub(crate) const SETTLE: Duration = Duration::from_secs(1);

/// When a Chromium web area still empty after this long gets
/// `AXEnhancedUserInterface` too.
pub(crate) const ENHANCE_AFTER: Duration = Duration::from_millis(500);

/// The most elements a probe looks at to find the web area.
const PROBE_MAX: usize = 400;

/// How long one probe may take, on the Clock.
const PROBE_BUDGET: Duration = Duration::from_millis(500);

/// Which kind of app gets its tree switched on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Chromium,
    Electron,
}

impl Kind {
    fn described(self) -> &'static str {
        match self {
            Kind::Chromium => "a Chromium browser",
            Kind::Electron => "an Electron app",
        }
    }
}

/// What was done about one app process, kept in the engine state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Switch {
    /// Neither Chromium nor Electron: its attributes are never set.
    Native,
    /// Familiar switched the tree on (or is doing so right now).
    On {
        kind: Kind,
        /// A window of the app was given its time to fill.
        settled: bool,
        /// `AXEnhancedUserInterface` was set (Chromium only).
        enhanced: bool,
        /// Familiar turned `AXManualAccessibility` on (it read off before),
        /// so it turns it off again when done.
        manual_ours: bool,
        /// The same for `AXEnhancedUserInterface`.
        enhanced_ours: bool,
        /// The last call that resolved the app's windows, on the Clock.
        used: Instant,
    },
    /// The app refused the switch; it is not tried again for this process.
    Refused(Kind, AxErr),
}

impl Switch {
    fn on(kind: Kind, now: Instant) -> Switch {
        Switch::On {
            kind,
            settled: false,
            enhanced: false,
            manual_ours: false,
            enhanced_ours: false,
            used: now,
        }
    }

    /// What Familiar turned on and must turn off again.
    fn ours(self) -> (bool, bool) {
        match self {
            Switch::On {
                manual_ours,
                enhanced_ours,
                ..
            } => (manual_ours, enhanced_ours),
            _ => (false, false),
        }
    }

    /// The kind of a switched app whose window has not had its time to fill.
    fn pending(self) -> Option<Kind> {
        match self {
            Switch::On {
                kind,
                settled: false,
                ..
            } => Some(kind),
            _ => None,
        }
    }

    fn kind(self) -> Option<Kind> {
        match self {
            Switch::Native => None,
            Switch::On { kind, .. } | Switch::Refused(kind, _) => Some(kind),
        }
    }
}

/// Chromium by bundle id, else Electron by its framework inside the bundle.
pub(crate) fn detect<P: Platform + ?Sized>(app: &App, platform: &P) -> Option<Kind> {
    if let Some(id) = &app.bundle_id
        && CHROMIUM_IDS.iter().any(|c| c.eq_ignore_ascii_case(id))
    {
        return Some(Kind::Chromium);
    }
    match &app.path {
        Some(p) if platform.bundle_contains(p, ELECTRON_FRAMEWORK) => Some(Kind::Electron),
        _ => None,
    }
}

/// Asks the backend to switch the tree on ([`AxBackend::enable_tree`]; on
/// the Mac a set of `AXManualAccessibility` or `AXEnhancedUserInterface`).
/// A backend that cannot, or needs the app restarted, counts as a refusal
/// (`AttributeUnsupported`), which is recorded and not tried again.
fn set_true<B: AxBackend>(b: &B, pid: i32, mode: TreeMode) -> Result<(), AxErr> {
    match b.enable_tree(pid, mode)? {
        TreeSwitch::Enabled => Ok(()),
        TreeSwitch::NeedsRestart(_) | TreeSwitch::Unsupported => Err(AxErr::AttributeUnsupported),
    }
}

/// What [`set_on`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct SetOn {
    /// `AXEnhancedUserInterface` is on now.
    enhanced: bool,
    /// Familiar turned `AXManualAccessibility` on (it did not read on).
    manual_ours: bool,
    /// Familiar turned `AXEnhancedUserInterface` on.
    enhanced_ours: bool,
}

/// Sets `AXManualAccessibility` on the app element, unless it already reads
/// on (then it is not Familiar's to turn off). A set that answers an error
/// is read back before it counts as refused. A Chromium browser that
/// refuses it (not just busy) gets `AXEnhancedUserInterface` at once
/// instead.
fn set_on<B: AxBackend>(b: &B, pid: i32, kind: Kind) -> Result<SetOn, AxErr> {
    let on = |mode| matches!(b.tree_on(pid, mode), Ok(Some(true)));
    if on(TreeMode::Manual) {
        return Ok(SetOn::default());
    }
    match set_true(b, pid, TreeMode::Manual) {
        Ok(()) => Ok(SetOn {
            manual_ours: true,
            ..SetOn::default()
        }),
        Err(AxErr::CannotComplete) => Err(AxErr::CannotComplete),
        // The set answered an error but took (Electron answers reads).
        Err(_) if on(TreeMode::Manual) => Ok(SetOn {
            manual_ours: true,
            ..SetOn::default()
        }),
        Err(e) if kind == Kind::Chromium => {
            if on(TreeMode::Enhanced) {
                return Ok(SetOn {
                    enhanced: true,
                    ..SetOn::default()
                });
            }
            match set_true(b, pid, TreeMode::Enhanced) {
                Ok(()) => Ok(SetOn {
                    enhanced: true,
                    enhanced_ours: true,
                    ..SetOn::default()
                }),
                Err(AxErr::CannotComplete) => Err(AxErr::CannotComplete),
                Err(_) => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}

/// A native window with this many controls or texts (window chrome and
/// layout containers not counted) shows its content, however small.
pub(crate) const MIN_CONTROLS: usize = 2;

/// Roles that only hold or frame other elements.
const FRAMING: &[&str] = &[
    "AXWindow",
    "AXSheet",
    "AXDrawer",
    "AXGroup",
    "AXScrollArea",
    "AXScrollBar",
    "AXSplitGroup",
    "AXSplitter",
    "AXLayoutArea",
    "AXLayoutItem",
    "AXToolbar",
    "AXGrowArea",
    "AXMatte",
    "AXRuler",
    "AXValueIndicator",
    "AXImage",
    "AXUnknown",
];

/// An element that is content (a control or a text), not a container, an
/// image or a title bar button.
pub(crate) fn is_control(ax_role: &str, sub: Option<&str>) -> bool {
    !ax_role.is_empty()
        && !FRAMING.contains(&ax_role)
        && !matches!(
            sub,
            Some(subrole::AXCloseButton)
                | Some(subrole::AXMinimizeButton)
                | Some(subrole::AXZoomButton)
                | Some(subrole::AXFullScreenButton)
        )
}

/// True when a walked native window shows enough content to count as
/// full, whatever its element count (see [`MIN_CONTROLS`]). A window with a
/// web area is judged by its count as before: the web area may be the
/// empty part.
pub(crate) fn native_full<E: Clone>(root: &RawNode<E>) -> bool {
    let (mut n, mut web) = (0, false);
    root.visit(&mut |x, _| {
        web |= x.ax_role == role::AXWebArea;
        n += usize::from(is_control(&x.ax_role, x.subrole.as_deref()));
    });
    !web && n >= MIN_CONTROLS
}

/// What a small look at a window found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Probe {
    /// Elements looked at, the window included (at most [`PROBE_MAX`], or
    /// [`FULL_TREE`] when no web area was looked for).
    pub count: usize,
    /// Descendants of the first `AXWebArea`, up to [`FULL_TREE`], when one
    /// was looked for and found.
    pub web: Option<usize>,
    /// Controls and texts seen ([`is_control`]), counted only when no web
    /// area was looked for, and 0 when the window holds one anyway.
    pub controls: usize,
}

impl Probe {
    /// True once a just switched window has something to read: its web
    /// area has children, or (without one) the window is full.
    fn filled(&self) -> bool {
        match self.web {
            Some(n) => n > 0,
            None => self.count >= FULL_TREE,
        }
    }
}

/// What [`role_children`] read: whether the element is a web area, and
/// whether it is a control or text.
struct Seen<E> {
    web: bool,
    control: bool,
    kids: Vec<E>,
}

/// An element's role, subrole and children, in one round trip.
fn role_children<B: AxBackend>(b: &B, el: &B::El) -> Result<Seen<B::El>, AxErr> {
    let v = b.attrs(el, &[attr::AXRole, attr::AXChildren, attr::AXSubrole])?;
    let str_at = |i: usize| match v.get(i) {
        Some(Some(AxValue::Str(s))) => Some(s.as_str()),
        _ => None,
    };
    let r = str_at(0).unwrap_or("");
    let kids = match v.get(1) {
        Some(Some(AxValue::List(l))) => l.iter().filter_map(|x| x.as_el().cloned()).collect(),
        _ => Vec::new(),
    };
    Ok(Seen {
        web: r == role::AXWebArea,
        control: is_control(r, str_at(2)),
        kids,
    })
}

/// A breadth-first look at `win` that reads only roles and children. With
/// `web`, it looks for the first `AXWebArea` (up to [`PROBE_MAX`] elements)
/// and counts what is inside it; without, it stops at [`FULL_TREE`]. An app
/// that stops answering ends the probe with `CannotComplete`; other errors
/// on the window itself are returned, on a child they skip that child.
pub(crate) fn probe<B: AxBackend, C: Clock + ?Sized>(
    b: &B,
    clock: &C,
    win: &B::El,
    web: bool,
) -> Result<Probe, AxErr> {
    let start = clock.now();
    let over = || clock.now().saturating_duration_since(start) >= PROBE_BUDGET;
    let cap = if web { PROBE_MAX } else { FULL_TREE };
    let mut queue = VecDeque::from([win.clone()]);
    let (mut count, mut controls, mut saw_web) = (0, 0, false);
    while let Some(el) = queue.pop_front() {
        let seen = match role_children(b, &el) {
            Ok(x) => x,
            Err(e) if count == 0 || e == AxErr::CannotComplete => return Err(e),
            Err(_) => continue,
        };
        count += 1;
        if web && seen.web {
            let inside = descendants(b, seen.kids, &over)?;
            return Ok(Probe {
                count,
                web: Some(inside),
                controls: 0,
            });
        }
        saw_web |= seen.web;
        if !web {
            controls += usize::from(seen.control);
        }
        if count >= cap || over() {
            break;
        }
        queue.extend(seen.kids);
    }
    Ok(Probe {
        count,
        web: None,
        controls: if saw_web { 0 } else { controls },
    })
}

/// Counts the elements under `kids`, up to [`FULL_TREE`].
fn descendants<B: AxBackend>(
    b: &B,
    kids: Vec<B::El>,
    over: &dyn Fn() -> bool,
) -> Result<usize, AxErr> {
    let mut queue = VecDeque::from(kids);
    let mut n = 0;
    while let Some(el) = queue.pop_front() {
        n += 1;
        if n >= FULL_TREE || over() {
            break;
        }
        match role_children(b, &el) {
            Ok(seen) => queue.extend(seen.kids),
            Err(AxErr::CannotComplete) => return Err(AxErr::CannotComplete),
            Err(_) => {}
        }
    }
    Ok(n)
}

/// The descendants of the first `AXWebArea` in a walked tree, if any.
pub(crate) fn web_content<E: Clone>(root: &RawNode<E>) -> Option<usize> {
    let mut found: Option<usize> = None;
    root.visit(&mut |n, _| {
        if found.is_none() && n.ax_role == role::AXWebArea {
            let mut c = 0;
            n.visit(&mut |_, _| c += 1);
            found = Some(c - 1);
        }
    });
    found
}

/// How rich an app's tree looks, from a probe of its first window. A web
/// area is full with [`FULL_TREE`] elements inside it, else thin (the
/// window around it has the browser UI); a window without one counts as a
/// whole.
pub(crate) fn tree_hint(p: Option<Probe>) -> &'static str {
    match p {
        Some(Probe { web: Some(n), .. }) if n >= FULL_TREE => "full",
        Some(Probe { web: Some(_), .. }) => "thin",
        Some(Probe { count, .. }) if count >= FULL_TREE => "full",
        Some(Probe { controls, .. }) if controls >= MIN_CONTROLS => "full",
        Some(Probe { count, .. }) if count >= 2 => "thin",
        _ => "none",
    }
}

/// The `tree=` word: a full tree that Familiar switched on says so.
pub(crate) fn tree_word(p: Option<Probe>, switch: Option<Switch>) -> &'static str {
    let base = tree_hint(p);
    match switch {
        Some(Switch::On {
            kind: Kind::Chromium,
            ..
        }) if base == "full" => "enabled-by-familiar",
        Some(Switch::On {
            kind: Kind::Electron,
            ..
        }) if base == "full" => "electron-enabled",
        _ => base,
    }
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    /// The hints on an app's `mac_context` line (DESIGN 6.2), from a probe
    /// of its first window, plus `background=unreliable` once background
    /// keys failed for this app in this session (DESIGN 8.1).
    pub(crate) fn app_hints(
        &self,
        ctx: &CallContext,
        app: &App,
        probe: Option<Probe>,
    ) -> Vec<String> {
        let switch = self.lock().enabled.get(&app.key).copied();
        let mut hints = vec![format!("tree={}", tree_word(probe, switch))];
        if self.background_unreliable(&ctx.session, &app.key) {
            hints.push("background=unreliable".into());
        }
        hints
    }

    /// Chromium or Electron, from what was recorded for the process, else
    /// from the bundle. Never switches anything.
    pub(crate) fn web_kind(&self, app: &App) -> Option<Kind> {
        if let Some(s) = self.lock().enabled.get(&app.key).copied() {
            return s.kind();
        }
        detect(app, &*self.platform)
    }

    /// Switches a Chromium or Electron app's tree on, once per process.
    /// Returns the kind while the app is switched on but none of its
    /// windows has had its time to fill yet (see [`Self::settle_switched`]).
    pub(crate) fn switch_tree_on(&self, app: &App) -> Option<Kind> {
        let now = self.clock.now();
        self.restore_idle_trees(&app.key, now);
        {
            let mut st = self.lock();
            if let Some(s) = st.enabled.get_mut(&app.key) {
                if let Switch::On { used, .. } = s {
                    *used = now;
                }
                return s.pending();
            }
        }
        // Never touch a refused app, not even to switch its tree on.
        if self.app_refusal(app).is_some() {
            return None;
        }
        // Outside the lock: detection may look at the disk.
        let kind = detect(app, &*self.platform);
        let running: Vec<_> = self.apps().into_iter().map(|a| a.key).collect();
        {
            let mut st = self.lock();
            if let Some(s) = st.enabled.get(&app.key).copied() {
                return s.pending();
            }
            // Forget processes that are gone.
            st.enabled.retain(|k, _| running.contains(k));
            match kind {
                None => {
                    st.enabled.insert(app.key, Switch::Native);
                    return None;
                }
                // Claimed before the set, so a parallel call does not set again.
                Some(k) => st.enabled.insert(app.key, Switch::on(k, now)),
            };
        }
        let kind = kind?;
        let pid = app.key.pid;
        let r = self.ax(&app.key, &app.name, move |b, _| set_on(b, pid, kind));
        let mut st = self.lock();
        match r {
            Ok(Ok(done)) => {
                if let Some(Switch::On {
                    enhanced,
                    manual_ours,
                    enhanced_ours,
                    ..
                }) = st.enabled.get_mut(&app.key)
                {
                    *enhanced |= done.enhanced;
                    *manual_ours |= done.manual_ours;
                    *enhanced_ours |= done.enhanced_ours;
                }
                st.enabled.get(&app.key).and_then(|s| s.pending())
            }
            // Busy, not refused: the next call tries again.
            Ok(Err(AxErr::CannotComplete)) | Err(_) => {
                st.enabled.remove(&app.key);
                None
            }
            Ok(Err(e)) => {
                st.enabled.insert(app.key, Switch::Refused(kind, e));
                None
            }
        }
    }

    /// Sets `AXEnhancedUserInterface` on a switched Chromium browser, once
    /// per process (a set that times out is not tried again).
    fn enhance(&self, app: &App) {
        {
            let mut st = self.lock();
            match st.enabled.get_mut(&app.key) {
                Some(Switch::On {
                    kind: Kind::Chromium,
                    enhanced,
                    ..
                }) if !*enhanced => *enhanced = true,
                _ => return,
            }
        }
        let pid = app.key.pid;
        let ours = self
            .ax(&app.key, &app.name, move |b, _| {
                if matches!(b.tree_on(pid, TreeMode::Enhanced), Ok(Some(true))) {
                    return false;
                }
                set_true(b, pid, TreeMode::Enhanced).is_ok()
            })
            .unwrap_or(false);
        if ours
            && let Some(Switch::On { enhanced_ours, .. }) = self.lock().enabled.get_mut(&app.key)
        {
            *enhanced_ours = true;
        }
    }

    /// True when the app reads `AXManualAccessibility` on: a web area that
    /// is empty then is loading (or blank), not ignored.
    fn manual_reads_on(&self, app: &App) -> bool {
        let pid = app.key.pid;
        matches!(
            self.ax(&app.key, &app.name, move |b, _| b
                .tree_on(pid, TreeMode::Manual)),
            Ok(Ok(Some(true)))
        )
    }

    /// Turns off what Familiar turned on in the app, and forgets the
    /// switch (a later call switches it on again).
    pub(crate) fn restore_tree(&self, key: &crate::refs::AppKey) {
        let Some(s) = self.lock().enabled.remove(key) else {
            return;
        };
        let (manual, enhanced) = s.ours();
        if !(manual || enhanced) {
            return;
        }
        let Some(app) = self.apps().into_iter().find(|a| a.key == *key) else {
            return;
        };
        let pid = key.pid;
        let _ = self.ax(&app.key, &app.name, move |b, _| {
            if enhanced {
                let _ = b.disable_tree(pid, TreeMode::Enhanced);
            }
            if manual {
                let _ = b.disable_tree(pid, TreeMode::Manual);
            }
        });
    }

    /// Restores the trees of switched apps (other than `but`) that no call
    /// has used for [`crate::EngineConfig::tree_idle`].
    fn restore_idle_trees(&self, but: &crate::refs::AppKey, now: Instant) {
        let idle: Vec<_> = self
            .lock()
            .enabled
            .iter()
            .filter(|(k, s)| {
                *k != but
                    && matches!(s, Switch::On { used, .. }
                        if now.saturating_duration_since(*used) >= self.cfg.tree_idle)
                    && s.ours() != (false, false)
            })
            .map(|(k, _)| *k)
            .collect();
        for k in idle {
            self.restore_tree(&k);
        }
    }

    /// After a session ended: restores the trees of switched apps that no
    /// remaining session holds refs in.
    pub(crate) fn restore_unused_trees(&self) {
        let unused: Vec<_> = {
            let st = self.lock();
            st.enabled
                .iter()
                .filter(|(k, s)| {
                    s.ours() != (false, false)
                        && !st.sessions.values().any(|ss| ss.refs.has_app(**k))
                })
                .map(|(k, _)| *k)
                .collect()
        };
        for k in unused {
            self.restore_tree(&k);
        }
    }

    /// True once `AXEnhancedUserInterface` was asked for.
    fn enhanced(&self, app: &App) -> bool {
        matches!(
            self.lock().enabled.get(&app.key),
            Some(Switch::On { enhanced: true, .. })
        )
    }

    fn mark_settled(&self, app: &App) {
        if let Some(Switch::On { settled, .. }) = self.lock().enabled.get_mut(&app.key) {
            *settled = true;
        }
    }

    /// The first window target after a switch: waits up to [`SETTLE`] for
    /// `win` to fill (a Chromium web area still empty after
    /// [`ENHANCE_AFTER`] gets `AXEnhancedUserInterface`), then answers
    /// `tree_unavailable` when it is still empty.
    pub(crate) fn settle_switched(
        &self,
        app: &App,
        kind: Kind,
        win: &B::El,
    ) -> Result<(), ToolError> {
        let start = self.clock.now();
        loop {
            let w = win.clone();
            let p = self.ax(&app.key, &app.name, move |b, c| probe(b, c, &w, true))?;
            let p = match p {
                Ok(p) => p,
                // The window went away: the tool reports that itself.
                Err(AxErr::InvalidElement) => return Ok(()),
                Err(AxErr::ApiDisabled) => return Err(ax_error(AxErr::ApiDisabled, &app.name)),
                Err(_) => Probe {
                    count: 0,
                    web: None,
                    controls: 0,
                },
            };
            if p.filled() {
                self.mark_settled(app);
                return Ok(());
            }
            let waited = self.clock.now().saturating_duration_since(start);
            if waited >= SETTLE {
                self.mark_settled(app);
                let still = match p.web {
                    Some(_) => "its web content is still empty".to_string(),
                    None => format!(
                        "the window still shows only {} element{}",
                        p.count,
                        if p.count == 1 { "" } else { "s" }
                    ),
                };
                return Err(ToolError::new(
                    ErrorCode::TreeUnavailable,
                    format!(
                        "{} is {}; {PRODUCT} just switched its accessibility tree on, but after {} {still}.",
                        app.name,
                        kind.described(),
                        fm_proto::results::seconds(SETTLE),
                    ),
                ));
            }
            // An empty web area in a browser that reads the switch on is
            // loading (or a blank tab), not ignoring it: no fallback.
            if kind == Kind::Chromium
                && waited >= ENHANCE_AFTER
                && !self.enhanced(app)
                && !(p.web == Some(0) && self.manual_reads_on(app))
            {
                self.enhance(app);
            }
            let next = if waited < ENHANCE_AFTER && kind == Kind::Chromium {
                ENHANCE_AFTER - waited
            } else {
                SETTLE - waited
            };
            self.clock.sleep(self.cfg.poll.min(next));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints() {
        let win = |count| {
            Some(Probe {
                count,
                web: None,
                controls: 0,
            })
        };
        let web = |n| {
            Some(Probe {
                count: 30,
                web: Some(n),
                controls: 0,
            })
        };
        assert_eq!(tree_hint(win(40)), "full");
        assert_eq!(tree_hint(win(3)), "thin");
        // A small native window with a few controls shows its content.
        let small = |controls| {
            Some(Probe {
                count: 8,
                web: None,
                controls,
            })
        };
        assert_eq!(tree_hint(small(MIN_CONTROLS)), "full");
        assert_eq!(tree_hint(small(1)), "thin");
        assert!(is_control("AXButton", None));
        assert!(is_control("AXStaticText", None));
        assert!(!is_control("AXButton", Some(subrole::AXCloseButton)));
        assert!(!is_control("AXGroup", None));
        assert_eq!(tree_hint(win(1)), "none");
        assert_eq!(tree_hint(None), "none");
        // Browser UI around an empty or small web area is thin.
        assert_eq!(tree_hint(web(0)), "thin");
        assert_eq!(tree_hint(web(5)), "thin");
        assert_eq!(tree_hint(web(10)), "full");
        let chrome = Some(Switch::on(Kind::Chromium, Instant::now()));
        let electron = Some(Switch::on(Kind::Electron, Instant::now()));
        assert_eq!(tree_word(win(40), chrome), "enabled-by-familiar");
        assert_eq!(tree_word(web(10), chrome), "enabled-by-familiar");
        assert_eq!(tree_word(win(40), electron), "electron-enabled");
        // A switched tree that stayed thin says so.
        assert_eq!(tree_word(win(3), chrome), "thin");
        assert_eq!(tree_word(web(0), chrome), "thin");
        assert_eq!(tree_word(None, electron), "none");
        let refused = Some(Switch::Refused(Kind::Electron, AxErr::AttributeUnsupported));
        assert_eq!(tree_word(win(40), refused), "full");
        assert_eq!(tree_word(win(40), Some(Switch::Native)), "full");
    }

    #[test]
    fn chromium_ids_are_known_browsers_only() {
        let fp = fm_ax_api::fake::FakePlatform::new();
        let app = |id: &str| App {
            key: crate::refs::AppKey { pid: 1, start: 1 },
            name: "X".into(),
            bundle_id: Some(id.into()),
            path: None,
            frontmost: false,
            hidden: false,
            policy: fm_ax_api::ActivationPolicy::Regular,
        };
        for id in [
            "com.google.Chrome",
            "com.google.chrome.canary",
            "com.microsoft.edgemac",
            "com.microsoft.edgemac.Beta",
            "com.microsoft.edgemac.Dev",
            "com.microsoft.edgemac.Canary",
            "com.brave.Browser.beta",
            "com.brave.Browser.nightly",
            "com.operasoftware.OperaGX",
            "company.thebrowser.Browser",
            "company.thebrowser.dia",
        ] {
            assert_eq!(detect(&app(id), &fp), Some(Kind::Chromium), "{id}");
        }
        for id in [
            "com.apple.Safari",
            "com.google.Chrome.helper",
            "com.apple.TextEdit",
        ] {
            assert_eq!(detect(&app(id), &fp), None, "{id}");
        }
    }

    /// A window with `toolbar` buttons beside an `AXWebArea` holding `web` links.
    fn browser(toolbar: usize, web: usize) -> fm_ax_api::fake::FakeAx {
        use fm_ax_api::snapshot::{SnapNode, Snapshot, SnapshotApp};
        let mut bar = SnapNode::new(3, "AXToolbar");
        for i in 0..toolbar as u64 {
            bar = bar.child(SnapNode::new(100 + i, "AXButton"));
        }
        let mut area = SnapNode::new(5, "AXWebArea");
        for i in 0..web as u64 {
            area = area.child(SnapNode::new(500 + i, "AXLink"));
        }
        let win = SnapNode::new(2, "AXWindow")
            .child(bar)
            .child(SnapNode::new(4, "AXGroup").child(area));
        let s = Snapshot {
            app: SnapshotApp {
                pid: 1,
                bundle_id: Some("com.google.Chrome".into()),
                name: "Google Chrome".into(),
            },
            root: SnapNode::new(1, "AXApplication").child(win),
        };
        fm_ax_api::fake::FakeAx::from_snapshot(s).unwrap()
    }

    #[test]
    fn a_probe_judges_web_content_not_browser_ui() {
        use fm_ax_api::fake::FakeEl;
        let f = browser(20, 0);
        let c = f.clock();
        let p = probe(&f, c.as_ref(), &FakeEl(2), true).unwrap();
        assert_eq!(p.web, Some(0));
        assert!(p.count >= FULL_TREE, "{p:?}");
        assert!(!p.filled());
        assert_eq!(tree_hint(Some(p)), "thin");
        // Without looking for a web area it is a full window.
        let p = probe(&f, c.as_ref(), &FakeEl(2), false).unwrap();
        assert_eq!((p.count, p.web), (FULL_TREE, None));
        let f = browser(20, 3);
        let p = probe(&f, c.as_ref(), &FakeEl(2), true).unwrap();
        assert_eq!(p.web, Some(3));
        assert!(p.filled());
        assert_eq!(tree_hint(Some(p)), "thin");
        let f = browser(20, 30);
        let p = probe(&f, c.as_ref(), &FakeEl(2), true).unwrap();
        assert_eq!(p.web, Some(FULL_TREE));
        assert_eq!(tree_hint(Some(p)), "full");
    }

    /// A native window: the three title bar buttons, a group, and
    /// `content` buttons.
    fn small_window(content: usize) -> fm_ax_api::fake::FakeAx {
        use fm_ax_api::snapshot::{SnapNode, Snapshot, SnapshotApp};
        let mut win = SnapNode::new(2, "AXWindow");
        for (i, sub) in ["AXCloseButton", "AXMinimizeButton", "AXZoomButton"]
            .iter()
            .enumerate()
        {
            win = win.child(
                SnapNode::new(10 + i as u64, "AXButton").attr("AXSubrole", serde_json::json!(sub)),
            );
        }
        let mut group = SnapNode::new(3, "AXGroup");
        for i in 0..content as u64 {
            group = group.child(SnapNode::new(100 + i, "AXButton"));
        }
        let s = Snapshot {
            app: SnapshotApp {
                pid: 1,
                bundle_id: Some("com.example.small".into()),
                name: "Small".into(),
            },
            root: SnapNode::new(1, "AXApplication").child(win.child(group)),
        };
        fm_ax_api::fake::FakeAx::from_snapshot(s).unwrap()
    }

    #[test]
    fn a_small_native_window_with_controls_is_full() {
        use fm_ax_api::fake::FakeEl;
        // Title bar buttons and a group only: thin.
        let f = small_window(0);
        let p = probe(&f, f.clock().as_ref(), &FakeEl(2), false).unwrap();
        assert_eq!((p.count, p.controls), (5, 0));
        assert_eq!(tree_hint(Some(p)), "thin");
        // Two controls of its own (an alert, the fixture's timing window).
        let f = small_window(2);
        let p = probe(&f, f.clock().as_ref(), &FakeEl(2), false).unwrap();
        assert_eq!((p.count, p.controls), (7, 2));
        assert_eq!(tree_hint(Some(p)), "full");
    }
}
