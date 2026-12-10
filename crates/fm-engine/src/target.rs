//! Targets (DESIGN 6.1, 7, 11.3): apps by name, bundle id or `pid:N`,
//! windows `w<CGWindowID>` matched from AX to CGWindowList without Screen
//! Recording, the session's default target, and the refusal check for every
//! target, including System Settings pane detection.

use std::time::Duration;

use fm_ax_api::names::{attr, role};
use fm_ax_api::{
    ActivationPolicy, AxBackend, AxErr, AxValue, CgWindow, Clock, Platform, Rect, RunningApp,
};
use fm_proto::audit::{AuditElement, AuditTarget};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{AuditFacts, CallContext};
use fm_proto::ids::{AppSpec, WindowRef, browser_ref_error, is_browser_ref};
use fm_proto::policy::{GNOME_SETTINGS_IDS, RefusalReason, SYSTEM_SETTINGS_ID, TargetIdentity};
use fm_proto::text::{app_names_match, normalize_app_name};

use crate::enable::Kind;
use crate::refs::AppKey;
use crate::roles::quoted;
use crate::walk::{RawNode, WalkLimits, walk};
use crate::{Engine, Fail, Res, ax_error, err};

/// A running app.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct App {
    pub key: AppKey,
    pub name: String,
    pub bundle_id: Option<String>,
    pub path: Option<String>,
    pub frontmost: bool,
    pub hidden: bool,
    pub policy: ActivationPolicy,
}

impl App {
    pub fn from_running(r: &RunningApp) -> App {
        App {
            key: AppKey {
                pid: r.pid,
                start: r.start_time,
            },
            name: r.name.clone(),
            bundle_id: r.bundle_id.clone(),
            path: r.path.clone(),
            frontmost: r.frontmost,
            hidden: r.hidden,
            policy: r.policy,
        }
    }

    /// `TextEdit (com.apple.TextEdit) pid:812`.
    pub fn label(&self) -> String {
        match &self.bundle_id {
            Some(b) => format!("{} ({}) pid:{}", self.name, b, self.key.pid),
            None => format!("{} pid:{}", self.name, self.key.pid),
        }
    }

    pub fn identity(&self) -> TargetIdentity {
        TargetIdentity {
            pid: self.key.pid,
            bundle_id: self.bundle_id.clone(),
            name: self.name.clone(),
            path: self.path.clone(),
            window_title: None,
            settings_pane: None,
            containers: Vec::new(),
            settings_language: None,
        }
    }

    /// System Settings on the Mac, GNOME Settings on Linux.
    pub fn is_system_settings(&self) -> bool {
        self.bundle_id.as_deref().is_some_and(|b| {
            b.eq_ignore_ascii_case(SYSTEM_SETTINGS_ID)
                || GNOME_SETTINGS_IDS.iter().any(|g| b.eq_ignore_ascii_case(g))
        })
    }
}

/// An AX window of an app, matched to its CG window id when possible.
#[derive(Debug, Clone)]
pub(crate) struct Win<E> {
    pub el: E,
    pub title: String,
    pub frame: Option<Rect>,
    pub cg: Option<u32>,
    /// Two windows of the app share bounds and the order could not decide.
    pub id_ambiguous: bool,
    pub minimized: bool,
    pub focused: bool,
    pub main: bool,
    pub subrole: Option<String>,
    /// The name of an open sheet, when one is attached.
    pub sheet: Option<String>,
}

impl<E> Win<E> {
    /// `w4821`, when the window id is known.
    pub fn wref(&self) -> Option<String> {
        self.cg.map(|id| WindowRef(id).to_string())
    }

    /// `window "Untitled 2" (w4821)`.
    pub fn label(&self) -> String {
        let mut s = format!("window {}", quoted(&self.title, 80));
        if let Some(w) = self.wref() {
            s.push_str(&format!(" ({w})"));
        }
        s
    }
}

/// An app's windows, and the kind of app when the call just switched its
/// tree on.
pub(crate) type Switched<E> = (Vec<Win<E>>, Option<Kind>);

/// An app and one of its windows.
#[derive(Debug, Clone)]
pub(crate) struct Target<E> {
    pub app: App,
    pub win: Win<E>,
}

impl<E> Target<E> {
    pub fn audit(&self) -> AuditTarget {
        AuditTarget {
            bundle_id: self.app.bundle_id.clone(),
            pid: self.app.key.pid,
            window: self.win.wref(),
            title: Some(self.win.title.clone()),
            element: None,
        }
    }

    pub fn audit_el(&self, n: Option<u64>, role: &str, name: &str) -> AuditTarget {
        let mut t = self.audit();
        t.element = Some(AuditElement {
            element_ref: n.map(|n| format!("m{n}")).unwrap_or_default(),
            role: role.to_string(),
            name: name.to_string(),
        });
        t
    }

    /// `TextEdit (w4821)` or `TextEdit ("Untitled 2")`.
    pub fn where_(&self) -> String {
        match self.win.wref() {
            Some(w) => format!("{} ({w})", self.app.name),
            None => format!("{} (window {})", self.app.name, quoted(&self.win.title, 60)),
        }
    }
}

/// An AX window as read on the worker.
#[derive(Debug, Clone)]
pub(crate) struct AxWin<E> {
    pub el: E,
    /// The window id from the backend ([`AxBackend::window_id`]), when it
    /// knows it; otherwise the id comes from [`match_windows`].
    pub id: Option<u32>,
    pub title: String,
    pub frame: Option<Rect>,
    pub minimized: bool,
    pub main: bool,
    pub focused: bool,
    pub subrole: Option<String>,
    pub sheet: Option<String>,
}

impl<E> AxWin<E> {
    pub fn into_win(self) -> Win<E> {
        Win {
            el: self.el,
            title: self.title,
            frame: self.frame,
            cg: self.id,
            id_ambiguous: false,
            minimized: self.minimized,
            focused: self.focused,
            main: self.main,
            subrole: self.subrole,
            sheet: self.sheet,
        }
    }
}

fn str_of<E>(v: Option<&Option<AxValue<E>>>) -> Option<String> {
    v.and_then(|x| x.as_ref())
        .and_then(|x| x.as_str())
        .map(String::from)
}

fn bool_of<E>(v: Option<&Option<AxValue<E>>>) -> bool {
    v.and_then(|x| x.as_ref())
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
}

/// Why an app's windows could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WinsErr {
    Ax(AxErr),
    /// The app listed itself as its only window: what macOS answers while
    /// the screen is locked (seen with a probe on macOS 27).
    Locked,
}

impl From<AxErr> for WinsErr {
    fn from(e: AxErr) -> WinsErr {
        WinsErr::Ax(e)
    }
}

impl WinsErr {
    /// The catalogue error, for `what` (the app's name).
    pub fn to_error(self, what: &str) -> ToolError {
        match self {
            WinsErr::Ax(e) => ax_error(e, what),
            WinsErr::Locked => crate::screen_locked_error(),
        }
    }
}

/// An app's windows, its focused window, and whether the app listed
/// itself among them.
pub(crate) type WindowList<E> = (Vec<E>, Option<E>, bool);

/// The window list of an app element, without the app element itself
/// (while the screen is locked, macOS answers AXWindows and
/// AXFocusedWindow with it), and whether it was there.
pub(crate) fn window_list<B: AxBackend>(b: &B, app: &B::El) -> Result<WindowList<B::El>, AxErr> {
    let v = b.attrs(app, &[attr::AXWindows, attr::AXFocusedWindow])?;
    let mut nested = false;
    let mut list: Vec<B::El> = Vec::new();
    if let Some(AxValue::List(l)) = v.first().cloned().flatten() {
        for w in l.iter().filter_map(|x| x.as_el().cloned()) {
            if &w == app {
                nested = true;
            } else {
                list.push(w);
            }
        }
    }
    let mut focused = v.get(1).cloned().flatten().and_then(|x| x.as_el().cloned());
    if focused.as_ref() == Some(app) {
        nested = true;
        focused = None;
    }
    Ok((list, focused, nested))
}

/// Reads an app's windows: title, frame, state and an attached sheet.
/// [`WinsErr::Locked`] when the app lists only itself as a window.
pub(crate) fn read_windows<B: AxBackend>(b: &B, pid: i32) -> Result<Vec<AxWin<B::El>>, WinsErr> {
    let app = b.app_element(pid);
    let (mut list, focused, nested) = window_list(b, &app)?;
    // AppKit can leave the focused window out of AXWindows for a moment (a
    // background app that just made a window key, seen with the fixture's
    // form): list it anyway, first.
    if let Some(f) = &focused
        && !list.contains(f)
    {
        list.insert(0, f.clone());
    }
    if nested && list.is_empty() {
        return Err(WinsErr::Locked);
    }
    let mut out = Vec::new();
    for w in list {
        let a = match b.attrs(
            &w,
            &[
                attr::AXTitle,
                attr::AXFrame,
                attr::AXMinimized,
                attr::AXSubrole,
                attr::AXMain,
                attr::AXChildren,
                attr::AXPosition,
                attr::AXSize,
            ],
        ) {
            Ok(a) => a,
            Err(AxErr::InvalidElement) => continue,
            Err(e) => return Err(e.into()),
        };
        let frame = match (
            a.get(1).cloned().flatten(),
            a.get(6).cloned().flatten(),
            a.get(7).cloned().flatten(),
        ) {
            (Some(AxValue::Rect(r)), _, _) => Some(r),
            (_, Some(AxValue::Point(x, y)), Some(AxValue::Size(ww, hh))) => {
                Some(Rect::new(x, y, ww, hh))
            }
            _ => None,
        };
        let mut sheet = None;
        if let Some(Some(AxValue::List(kids))) = a.get(5) {
            for k in kids.iter().filter_map(|x| x.as_el()) {
                if let Ok(r) = b.attrs(k, &[attr::AXRole, attr::AXTitle, attr::AXDescription])
                    && r.first()
                        .cloned()
                        .flatten()
                        .and_then(|x| x.as_str().map(String::from))
                        == Some(role::AXSheet.to_string())
                {
                    let name = str_of(r.get(1))
                        .filter(|s| !s.is_empty())
                        .or_else(|| str_of(r.get(2)))
                        .unwrap_or_default();
                    sheet = Some(name);
                    break;
                }
            }
        }
        // A backend that knows the id (Linux) answers; the Mac matches by
        // bounds later. An error here only loses the exact id.
        let id = b.window_id(&w).ok().flatten();
        out.push(AxWin {
            focused: focused.as_ref() == Some(&w),
            id,
            el: w,
            title: str_of(a.first()).unwrap_or_default(),
            frame,
            minimized: bool_of(a.get(2)),
            subrole: str_of(a.get(3)),
            main: bool_of(a.get(4)),
            sheet,
        });
    }
    Ok(out)
}

fn bounds_key(r: &Rect) -> (i64, i64, i64, i64) {
    (
        r.x.round() as i64,
        r.y.round() as i64,
        r.w.round() as i64,
        r.h.round() as i64,
    )
}

/// Matches AX windows to CG windows of the same pid by bounds, layer 0, and
/// front-to-back order when several share bounds. Unequal groups stay
/// unmatched and are marked ambiguous: never a guess. A window whose id the
/// backend already gave keeps it, and that id is not matched again.
pub(crate) fn match_windows<E: Clone>(ax: &mut [Win<E>], cg: &[CgWindow], pid: i32) {
    let known: Vec<u32> = ax.iter().filter_map(|w| w.cg).collect();
    let mut cands: Vec<&CgWindow> = cg
        .iter()
        .filter(|w| w.pid == pid && w.layer == 0 && !known.contains(&w.id))
        .collect();
    cands.sort_by_key(|w| w.order);
    let mut keys: Vec<(i64, i64, i64, i64)> = Vec::new();
    for w in ax.iter().filter(|w| w.cg.is_none()) {
        if let Some(f) = w.frame {
            let k = bounds_key(&f);
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
    }
    for k in keys {
        let a_idx: Vec<usize> = ax
            .iter()
            .enumerate()
            .filter(|(_, w)| w.cg.is_none() && w.frame.is_some_and(|f| bounds_key(&f) == k))
            .map(|(i, _)| i)
            .collect();
        let c: Vec<&&CgWindow> = cands
            .iter()
            .filter(|w| bounds_key(&w.bounds) == k)
            .collect();
        if a_idx.len() == c.len() {
            // Both lists are front to back; AX lists minimized windows too,
            // and CG reports them off screen, so on-screen ones go first.
            let mut cs = c.clone();
            cs.sort_by_key(|w| (!w.on_screen, w.order));
            let mut ai = a_idx.clone();
            ai.sort_by_key(|i| ax[*i].minimized);
            for (i, w) in ai.into_iter().zip(cs) {
                ax[i].cg = Some(w.id);
            }
        } else if !c.is_empty() {
            // CG also lists windows on other Spaces (off screen), which AX
            // does not list at all. Windows on screen can only be the AX
            // windows that are not minimized; off-screen ones are the
            // minimized ones plus any on other Spaces. Pair what that
            // decides; whatever stays unequal is ambiguous.
            let mut on: Vec<&&CgWindow> = c.iter().copied().filter(|w| w.on_screen).collect();
            let mut off: Vec<&&CgWindow> = c.iter().copied().filter(|w| !w.on_screen).collect();
            on.sort_by_key(|w| w.order);
            off.sort_by_key(|w| w.order);
            let (min, shown): (Vec<usize>, Vec<usize>) =
                a_idx.iter().partition(|i| ax[**i].minimized);
            if !shown.is_empty() && shown.len() == on.len() {
                for (i, w) in shown.into_iter().zip(on) {
                    ax[i].cg = Some(w.id);
                }
                if min.len() == off.len() {
                    for (i, w) in min.into_iter().zip(off) {
                        ax[i].cg = Some(w.id);
                    }
                } else {
                    for i in min {
                        ax[i].id_ambiguous = true;
                    }
                }
            } else {
                for i in a_idx {
                    ax[i].id_ambiguous = true;
                }
            }
        }
    }
}

/// The selected sidebar item of a System Settings window: the first
/// selected row, named by itself or its first named descendant.
pub(crate) fn selected_sidebar_item<E: Clone>(root: &RawNode<E>) -> Option<String> {
    let mut found: Option<String> = None;
    root.visit(&mut |n, _| {
        if found.is_some() || n.selected != Some(true) {
            return;
        }
        if !matches!(
            n.ax_role.as_str(),
            "AXRow" | "AXCell" | "AXButton" | "AXRadioButton"
        ) {
            return;
        }
        let mut name = n.name();
        if name.is_empty() {
            n.visit(&mut |c, _| {
                if name.is_empty() {
                    name = c.name();
                }
            });
        }
        if !name.is_empty() {
            found = Some(name);
        }
    });
    found
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    /// Running apps, as the platform reports them.
    pub(crate) fn apps(&self) -> Vec<App> {
        self.platform
            .running_apps()
            .iter()
            .map(App::from_running)
            .collect()
    }

    pub(crate) fn app_by_pid(&self, pid: i32) -> Option<App> {
        self.apps().into_iter().find(|a| a.key.pid == pid)
    }

    /// True while the process is the same one (pid plus start time).
    pub(crate) fn alive(&self, key: &AppKey) -> bool {
        self.platform.process_start(key.pid) == Some(key.start)
    }

    /// An app by name, bundle id, `pid:N` or path, with normalization.
    pub(crate) fn resolve_app(&self, spec: &str) -> Result<App, ToolError> {
        let apps = self.apps();
        let s = spec.trim();
        let not_found = |what: String| {
            let mut names: Vec<String> = apps
                .iter()
                .filter(|a| a.policy == ActivationPolicy::Regular)
                .map(|a| a.name.clone())
                .collect();
            names.sort();
            names.dedup();
            names.truncate(12);
            ToolError::new(ErrorCode::AppNotFound, what)
                .with_details(format!("Running apps: {}", names.join(", ")))
        };
        let pick = |m: Vec<&App>, what: &str| -> Result<App, ToolError> {
            match m.len() {
                0 => Err(not_found(format!("no running app matches {what}."))),
                1 => Ok(m[0].clone()),
                n => Err(ambiguous(s, &m, n)),
            }
        };
        match AppSpec::parse(s) {
            AppSpec::Pid(p) => match apps.iter().find(|a| a.key.pid == p) {
                Some(a) => Ok(a.clone()),
                None => Err(not_found(format!("no running app has pid {p}."))),
            },
            AppSpec::BundleId(id) => {
                let m: Vec<&App> = apps
                    .iter()
                    .filter(|a| {
                        a.bundle_id
                            .as_deref()
                            .is_some_and(|b| b.eq_ignore_ascii_case(&id))
                    })
                    .collect();
                if m.is_empty() {
                    let by_name: Vec<&App> = apps
                        .iter()
                        .filter(|a| app_names_match(&a.name, &id))
                        .collect();
                    return pick(by_name, &format!("{id:?}"));
                }
                pick(m, &format!("{id:?}"))
            }
            AppSpec::Path(p) => {
                let home = std::env::var("HOME").unwrap_or_default();
                let full = match p.strip_prefix('~') {
                    Some(rest) => format!("{home}{rest}"),
                    None => p.clone(),
                };
                let full = full.trim_end_matches('/');
                let m: Vec<&App> = apps
                    .iter()
                    .filter(|a| a.path.as_deref().map(|x| x.trim_end_matches('/')) == Some(full))
                    .collect();
                pick(m, &format!("{p:?}"))
            }
            AppSpec::Name(n) => {
                let exact: Vec<&App> = apps
                    .iter()
                    .filter(|a| app_names_match(&a.name, &n))
                    .collect();
                if !exact.is_empty() {
                    return pick(exact, &format!("{n:?}"));
                }
                let want = normalize_app_name(&n);
                if want.is_empty() {
                    return Err(not_found("an empty app name matches nothing.".into()));
                }
                let partial: Vec<&App> = apps
                    .iter()
                    .filter(|a| normalize_app_name(&a.name).contains(&want))
                    .collect();
                pick(partial, &format!("{n:?}"))
            }
        }
    }

    /// The app's windows, matched to CG window ids. A Chromium or Electron
    /// app gets its tree switched on first (once per process).
    pub(crate) fn windows_of(&self, app: &App) -> Result<Vec<Win<B::El>>, ToolError> {
        self.windows_switched(app).map(|(w, _)| w)
    }

    /// The app's windows, and the kind of app while its tree is switched on
    /// but no window has had its time to fill (the caller then gives the
    /// target window that time).
    pub(crate) fn windows_switched(&self, app: &App) -> Result<Switched<B::El>, ToolError> {
        let switched = self.switch_tree_on(app);
        Ok((self.windows_plain(app)?, switched))
    }

    /// The app's windows, matched to CG window ids, never switching a tree
    /// on (for `mac_context`).
    pub(crate) fn windows_plain(&self, app: &App) -> Result<Vec<Win<B::El>>, ToolError> {
        let pid = app.key.pid;
        let ax = self
            .ax(&app.key, &app.name, move |b, _| read_windows(b, pid))?
            .map_err(|e| e.to_error(&app.name))?;
        let mut wins: Vec<Win<B::El>> = ax.into_iter().map(AxWin::into_win).collect();
        match_windows(&mut wins, &self.platform.windows(), pid);
        Ok(wins)
    }

    /// The first target after a tree was switched on gets up to 1 s to fill.
    fn settle(&self, t: &Target<B::El>, switched: Option<Kind>) -> Res<()> {
        match switched {
            Some(kind) => self
                .settle_switched(&t.app, kind, &t.win.el)
                .map_err(|e| Fail::from(e).with_target(Some(t.audit()))),
            None => Ok(()),
        }
    }

    /// What the refusal check sees of an app: its identity, the bundles it
    /// lies inside, and for System Settings the language it shows.
    pub(crate) fn identity_of(&self, app: &App) -> TargetIdentity {
        let mut id = app.identity();
        if let Some(p) = &app.path {
            id.containers = self.platform.container_bundle_ids(p);
        }
        if app.is_system_settings() {
            id.settings_language = self.platform.settings_language();
        }
        id
    }

    /// The refusal of an app as a whole (no window looked at).
    pub(crate) fn app_refusal(&self, app: &App) -> Option<RefusalReason> {
        self.refusals.check(&self.identity_of(app))
    }

    /// The selected pane of a System Settings window, read from its sidebar.
    pub(crate) fn settings_pane(&self, app: &App, win: &B::El) -> Option<String> {
        let w = win.clone();
        let lim = WalkLimits {
            max_raw: 800,
            budget: Duration::from_secs(1),
            prune_outside: None,
        };
        let tree = self
            .ax(&app.key, &app.name, move |b, c| walk(b, c, &w, lim))
            .ok()?
            .ok()?;
        selected_sidebar_item(&tree.root)
    }

    /// The refusal of an app with one of its windows (System Settings panes
    /// are judged by the sidebar selection and the window title).
    pub(crate) fn window_refusal(&self, app: &App, win: &Win<B::El>) -> Option<RefusalReason> {
        if let Some(why) = crate::browser::prompt_refusal(app, &win.title) {
            return Some(why);
        }
        let mut id = self.identity_of(app);
        id.window_title = Some(win.title.clone()).filter(|t| !t.is_empty());
        if app.is_system_settings() {
            id.settings_pane = self.settings_pane(app, &win.el);
        }
        self.refusals.check(&id)
    }

    /// The refusal of `win` as a read of it found it: its title and, for
    /// System Settings, the sidebar selection in that same read (else read
    /// again), so what the read shows is judged, not an earlier state.
    pub(crate) fn read_refusal(
        &self,
        app: &App,
        win: &Win<B::El>,
        root: &RawNode<B::El>,
    ) -> Option<RefusalReason> {
        let mut id = self.identity_of(app);
        id.window_title = root
            .title
            .clone()
            .filter(|t| !t.is_empty())
            .or_else(|| Some(win.title.clone()).filter(|t| !t.is_empty()));
        if app.is_system_settings() {
            id.settings_pane =
                selected_sidebar_item(root).or_else(|| self.settings_pane(app, &win.el));
        }
        self.refusals.check(&id)
    }

    /// `refused_app` with the reason in the audit.
    pub(crate) fn refused(&self, why: RefusalReason, target: Option<AuditTarget>) -> Fail {
        Fail::new(
            why.to_error(),
            AuditFacts {
                refused: Some(why),
                target,
                ..AuditFacts::default()
            },
        )
    }

    /// Refuses the target when the app or its current pane is refused.
    pub(crate) fn check_target(&self, t: &Target<B::El>) -> Res<()> {
        match self.window_refusal(&t.app, &t.win) {
            Some(why) => Err(self.refused(why, Some(t.audit()))),
            None => Ok(()),
        }
    }

    /// Refuses an element whose process differs from its window's (a view
    /// hosted by another app): that process is checked too.
    pub(crate) fn check_owner(&self, t: &Target<B::El>, el: &B::El) -> Res<()> {
        let e = el.clone();
        let owner = self.ax(&t.app.key, &t.app.name, move |b, _| b.pid_of(&e))?;
        if let Ok(pid) = owner
            && pid != t.app.key.pid
        {
            let id = match self.app_by_pid(pid) {
                Some(a) => self.identity_of(&a),
                None => TargetIdentity {
                    pid,
                    name: format!("pid {pid}"),
                    ..TargetIdentity::default()
                },
            };
            if let Some(why) = self.refusals.check(&id) {
                return Err(self.refused(why, Some(t.audit())));
            }
        }
        Ok(())
    }

    /// Remembers the session's last window.
    pub(crate) fn remember(&self, ctx: &CallContext, t: &Target<B::El>) {
        let key = t.app.key;
        let el = t.win.el.clone();
        let cg = t.win.cg;
        self.with_session(&ctx.session, |s| {
            s.last = Some((key, el));
            s.last_cg = cg;
        });
    }

    /// The window an app's tools act on: focused, else main, else the first
    /// one on screen, else any.
    fn pick_window(wins: Vec<Win<B::El>>) -> Option<Win<B::El>> {
        let i = wins
            .iter()
            .position(|w| w.focused)
            .or_else(|| wins.iter().position(|w| w.main))
            .or_else(|| wins.iter().position(|w| !w.minimized))
            .or(if wins.is_empty() { None } else { Some(0) })?;
        wins.into_iter().nth(i)
    }

    /// The target of a window tool: `window`, else `app`, else the default.
    pub(crate) fn target_window(
        &self,
        ctx: &CallContext,
        window: Option<&str>,
        app: Option<&str>,
    ) -> Res<Target<B::El>> {
        self.need_trust()?;
        let t = if let Some(w) = window {
            self.window_by_ref(w)?
        } else if let Some(a) = app {
            let app = self.resolve_app(a)?;
            if let Some(why) = self.app_refusal(&app) {
                return Err(self.refused(why, Some(app_audit(&app))));
            }
            let (wins, switched) = self.windows_switched(&app)?;
            match Self::pick_window(wins) {
                Some(win) => {
                    let t = Target { app, win };
                    self.settle(&t, switched)?;
                    t
                }
                None => {
                    return Err(err(
                        ErrorCode::WindowNotFound,
                        format!("{} has no open windows.", app.name),
                    ));
                }
            }
        } else {
            return self.default_target(ctx);
        };
        self.check_target(&t)?;
        self.remember(ctx, &t);
        Ok(t)
    }

    /// A window by its `w<id>`.
    pub(crate) fn window_by_ref(&self, w: &str) -> Res<Target<B::El>> {
        if is_browser_ref(w) {
            return Err(browser_ref_error(w).into());
        }
        let id: WindowRef = w.parse().map_err(Fail::from)?;
        let Some(cg) = self.platform.windows().into_iter().find(|c| c.id == id.0) else {
            return Err(err(
                ErrorCode::WindowNotFound,
                format!("{id} is not an open window."),
            ));
        };
        let Some(app) = self.app_by_pid(cg.pid) else {
            return Err(err(
                ErrorCode::WindowNotFound,
                format!("{id} belongs to a process that is not a running app."),
            ));
        };
        if let Some(why) = self.app_refusal(&app) {
            return Err(self.refused(why, Some(app_audit(&app))));
        }
        let (wins, switched) = self.windows_switched(&app)?;
        match wins.into_iter().find(|x| x.cg == Some(id.0)) {
            Some(win) => {
                let t = Target { app, win };
                // Familiar's own prompt is refused before its tree is waited for.
                if let Some(why) = crate::browser::prompt_refusal(&t.app, &t.win.title) {
                    return Err(self.refused(why, Some(t.audit())));
                }
                self.settle(&t, switched)?;
                Ok(t)
            }
            None => Err(err(
                ErrorCode::WindowNotFound,
                format!(
                    "{id} of {} could not be matched to an accessibility window.",
                    app.name
                ),
            )),
        }
    }

    /// The session's last window, else the user's frontmost non-refused
    /// window. A call an ask mode approved for one app (`run_approved`)
    /// only lands on a window of that app.
    pub(crate) fn default_target(&self, ctx: &CallContext) -> Res<Target<B::El>> {
        let approved = crate::aim::approved_key();
        let allowed = |app: &App| {
            approved
                .as_ref()
                .is_none_or(|(k, _)| crate::aim::key_of(app) == *k)
        };
        let last = self.with_session(&ctx.session, |s| s.last.clone());
        if let Some((key, el)) = last
            && self.alive(&key)
            && let Some(app) = self.apps().into_iter().find(|a| a.key == key)
            && allowed(&app)
            && let Ok(wins) = self.windows_of(&app)
            && let Some(win) = wins.into_iter().find(|w| w.el == el)
        {
            let t = Target { app, win };
            self.check_target(&t)?;
            return Ok(t);
        }
        let mut cgs: Vec<CgWindow> = self
            .platform
            .windows()
            .into_iter()
            .filter(|w| w.layer == 0 && w.on_screen)
            .collect();
        cgs.sort_by_key(|w| w.order);
        let mut order: Vec<(i32, Option<u32>)> = cgs.iter().map(|w| (w.pid, Some(w.id))).collect();
        if let Some(f) = self.platform.frontmost_pid()
            && !order.iter().any(|(p, _)| *p == f)
        {
            order.push((f, None));
        }
        let mut tried: Vec<i32> = Vec::new();
        for (pid, cg) in order {
            let Some(app) = self.app_by_pid(pid) else {
                continue;
            };
            if self.app_refusal(&app).is_some() || !allowed(&app) {
                continue;
            }
            let (wins, switched) = match self.windows_switched(&app) {
                Ok(w) => w,
                // The app listed itself as its window: the screen is locked,
                // and every other app answers the same way.
                Err(e) if e.code == ErrorCode::ScreenLocked => return Err(e.into()),
                Err(_) => continue,
            };
            let win = match cg.and_then(|id| wins.iter().position(|w| w.cg == Some(id))) {
                Some(i) => wins.into_iter().nth(i),
                None if !tried.contains(&pid) => Self::pick_window(wins),
                None => None,
            };
            tried.push(pid);
            let Some(win) = win else { continue };
            let t = Target { app, win };
            if self.window_refusal(&t.app, &t.win).is_some() {
                continue;
            }
            self.settle(&t, switched)?;
            self.remember(ctx, &t);
            return Ok(t);
        }
        if let Some((_, name)) = approved {
            return Err(err(
                ErrorCode::WindowNotFound,
                format!(
                    "{name}, the app this call was allowed for, has no open window to work on, so nothing was done in another app."
                ),
            ));
        }
        Err(err(
            ErrorCode::WindowNotFound,
            "there is no window to work on: name an app or a window.",
        ))
    }
}

/// The audit target of an app alone.
pub(crate) fn app_audit(app: &App) -> AuditTarget {
    AuditTarget {
        bundle_id: app.bundle_id.clone(),
        pid: app.key.pid,
        ..AuditTarget::default()
    }
}

fn ambiguous(spec: &str, m: &[&App], n: usize) -> ToolError {
    let list: Vec<String> = m
        .iter()
        .take(5)
        .map(|a| format!("- {}", a.label()))
        .collect();
    ToolError::new(
        ErrorCode::AmbiguousApp,
        format!("{spec:?} matches {n} running apps."),
    )
    .with_details(format!("Matches:\n{}", list.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(frame: Rect, minimized: bool) -> Win<u32> {
        Win {
            el: 0,
            title: String::new(),
            frame: Some(frame),
            cg: None,
            id_ambiguous: false,
            minimized,
            focused: false,
            main: false,
            subrole: None,
            sheet: None,
        }
    }

    fn cg(id: u32, b: Rect, order: u32, on: bool) -> CgWindow {
        CgWindow {
            id,
            pid: 7,
            bounds: b,
            layer: 0,
            on_screen: on,
            order,
        }
    }

    #[test]
    fn windows_match_by_bounds_then_order() {
        let a = Rect::new(0.0, 0.0, 100.0, 100.0);
        let b = Rect::new(50.0, 50.0, 300.0, 200.0);
        let mut ax = vec![win(a, false), win(b, false), win(b, false)];
        let cgs = vec![
            cg(11, a, 2, true),
            cg(21, b, 0, true),
            cg(22, b, 1, true),
            // Another pid and another layer never match.
            CgWindow {
                pid: 8,
                ..cg(99, a, 0, true)
            },
            CgWindow {
                layer: 25,
                ..cg(98, a, 0, true)
            },
        ];
        match_windows(&mut ax, &cgs, 7);
        assert_eq!(
            ax.iter().map(|w| w.cg).collect::<Vec<_>>(),
            vec![Some(11), Some(21), Some(22)]
        );
        // Unequal groups are reported, not guessed.
        let mut ax = vec![win(b, false), win(b, false)];
        match_windows(&mut ax, &[cg(21, b, 0, true)], 7);
        assert!(ax.iter().all(|w| w.cg.is_none() && w.id_ambiguous));
        // A minimized window pairs with the off-screen CG window.
        let mut ax = vec![win(b, true), win(b, false)];
        match_windows(&mut ax, &[cg(31, b, 0, false), cg(32, b, 1, true)], 7);
        assert_eq!(ax[0].cg, Some(31));
        assert_eq!(ax[1].cg, Some(32));
    }

    #[test]
    fn a_same_bounds_window_on_another_space_leaves_the_visible_one_its_id() {
        let b = Rect::new(0.0, 25.0, 1440.0, 875.0);
        // AX lists only the window on this Space; CG also lists the one on
        // another Space, off screen.
        let mut ax = vec![win(b, false)];
        match_windows(&mut ax, &[cg(40, b, 3, false), cg(41, b, 0, true)], 7);
        assert_eq!(ax[0].cg, Some(41));
        assert!(!ax[0].id_ambiguous);
        // Plus a minimized one: it pairs with the off-screen window only
        // when that count is exact.
        let mut ax = vec![win(b, false), win(b, true)];
        match_windows(
            &mut ax,
            &[cg(40, b, 3, false), cg(41, b, 0, true), cg(42, b, 4, false)],
            7,
        );
        assert_eq!(ax[0].cg, Some(41));
        assert_eq!(ax[1].cg, None);
        assert!(ax[1].id_ambiguous && !ax[0].id_ambiguous);
        // Two visible windows with one on-screen candidate: still ambiguous.
        let mut ax = vec![win(b, false), win(b, false)];
        match_windows(
            &mut ax,
            &[cg(41, b, 0, true), cg(43, b, 2, false), cg(44, b, 5, false)],
            7,
        );
        assert!(ax.iter().all(|w| w.cg.is_none() && w.id_ambiguous));
    }

    #[test]
    fn ids_from_the_backend_are_kept_and_not_matched_again() {
        // Wayland: both windows report origin (0, 0) and the same size, so
        // bounds alone would be ambiguous; the backend's ids decide.
        let b = Rect::new(0.0, 0.0, 300.0, 200.0);
        let mut ax = vec![win(b, false), win(b, false)];
        ax[0].cg = Some(42);
        ax[1].cg = Some(41);
        match_windows(&mut ax, &[cg(41, b, 0, true), cg(42, b, 1, true)], 7);
        assert_eq!(ax[0].cg, Some(42));
        assert_eq!(ax[1].cg, Some(41));
        assert!(ax.iter().all(|w| !w.id_ambiguous));
        // One window with an id, one without: the other CG window is the
        // only candidate left for the second, so it matches.
        let mut ax = vec![win(b, false), win(b, false)];
        ax[0].cg = Some(41);
        match_windows(&mut ax, &[cg(41, b, 0, true), cg(42, b, 1, true)], 7);
        assert_eq!(ax[0].cg, Some(41));
        assert_eq!(ax[1].cg, Some(42));
        assert!(!ax[1].id_ambiguous);
    }
}
