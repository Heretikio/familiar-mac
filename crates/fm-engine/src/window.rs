//! `mac_window` (DESIGN 6.2, 8.1): raise within the app (AXRaise, the app is
//! not activated), minimize and restore (AXMinimized, AXFullScreen), close
//! (the close button, so the app can ask to save), zoom, fullscreen, move and
//! resize (AXPosition, AXSize in points), all in the background. `focus`
//! activates the app, a take-over: `needs_takeover` (with the retry while
//! take-over is on), and with `takeover: true` it is done under the lease.
//!
//! The result reads the window back (frame, minimized, full screen, front
//! within the app, and the CGWindowList entry) and gives a verdict: a write
//! that reads back is Verified, a write the window ignores is Unverifiable,
//! a button press that changed nothing within the verify window is No change.
//!
//! `close` on a window of a refused app (DECISIONS 28) takes a narrow path
//! of its own: the window is found by its id with only its frame read, its
//! close button by role and subrole on the window element, and that button
//! is pressed; nothing else in the window is read or pressed, and the
//! result is judged from CGWindowList alone.

use fm_ax_api::names::{action, attr, role, subrole};
use fm_ax_api::{AxBackend, AxErr, AxValue, CgWindow, Clock, Platform, Rect};
use fm_proto::audit::{AuditElement, AuditTarget};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{AuditFacts, CallContext};
use fm_proto::ids::WindowRef;
use fm_proto::os::{PRODUCT, TOOL_PREFIX, localize};
use fm_proto::policy::RefusalReason;
use fm_proto::results::{ActionReport, Verdict};
use fm_proto::text::titles_match;
use fm_proto::tools::{ReturnMode, WindowAction, WindowArgs};

use crate::act::{Effect, takeover_needed};
use crate::diff::{Change, Snap, render_change};
use crate::read::View;
use crate::roles::quoted;
use crate::shape::SNode;
use crate::target::{Target, Win, match_windows, window_list};
use crate::walk::fmt_num;
use crate::{Done, Engine, Fail, Res, ax_error, err};

/// Frames closer than this (points) are the same frame.
const SAME: f64 = 0.5;

/// A window's state as read on the app's worker.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WinState {
    pub frame: Option<Rect>,
    pub minimized: Option<bool>,
    pub fullscreen: Option<bool>,
    pub main: Option<bool>,
    /// First in the app's AXWindows list: in front within its app.
    pub front: bool,
}

impl WinState {
    fn in_front(&self) -> bool {
        self.front || self.main == Some(true)
    }
}

/// One read-back of the window.
enum Read {
    Now(WinState),
    Gone,
    Failed,
}

fn bool_at<E: Clone>(v: &[Option<AxValue<E>>], i: usize) -> Option<bool> {
    v.get(i).cloned().flatten().and_then(|x| x.as_bool())
}

/// The frame from AXFrame, else AXPosition plus AXSize (as target.rs reads it).
pub(crate) fn frame_of<E: Clone>(v: &[Option<AxValue<E>>]) -> Option<Rect> {
    match (
        v.first().cloned().flatten(),
        v.get(1).cloned().flatten(),
        v.get(2).cloned().flatten(),
    ) {
        (Some(AxValue::Rect(r)), _, _) => Some(r),
        (_, Some(AxValue::Point(x, y)), Some(AxValue::Size(w, h))) => Some(Rect::new(x, y, w, h)),
        _ => None,
    }
}

/// Reads one window's state. `None` when the window no longer exists.
fn win_state<B: AxBackend>(b: &B, pid: i32, el: &B::El) -> Result<Option<WinState>, AxErr> {
    let v = match b.attrs(
        el,
        &[
            attr::AXFrame,
            attr::AXPosition,
            attr::AXSize,
            attr::AXMinimized,
            attr::AXFullScreen,
            attr::AXMain,
        ],
    ) {
        Ok(v) => v,
        Err(AxErr::InvalidElement) => return Ok(None),
        Err(e) => return Err(e),
    };
    let app = b.app_element(pid);
    let front = match b.attr(&app, attr::AXWindows) {
        Ok(Some(AxValue::List(l))) => l.first().and_then(|x| x.as_el()) == Some(el),
        _ => false,
    };
    Ok(Some(WinState {
        frame: frame_of(&v),
        minimized: bool_at(&v, 3),
        fullscreen: bool_at(&v, 4),
        main: bool_at(&v, 5),
        front,
    }))
}

/// A title bar button: the window's own attribute, else a child button
/// with that subrole.
fn title_button<B: AxBackend>(b: &B, win: &B::El, name: &'static str) -> Option<B::El> {
    if let Ok(Some(AxValue::El(e))) = b.attr(win, name) {
        return Some(e);
    }
    let Ok(Some(AxValue::List(kids))) = b.attr(win, attr::AXChildren) else {
        return None;
    };
    kids.iter().filter_map(|k| k.as_el()).find_map(|k| {
        let v = b.attrs(k, &[attr::AXRole, attr::AXSubrole]).ok()?;
        let s = |i: usize| {
            v.get(i)
                .cloned()
                .flatten()
                .and_then(|x| x.as_str().map(String::from))
        };
        (s(0).as_deref() == Some(role::AXButton) && s(1).as_deref() == Some(name))
            .then(|| k.clone())
    })
}

/// What the narrow close of a refused app's window found.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Narrow {
    Pressed,
    /// No accessibility window of the app matched the id: what was seen
    /// (frames and ids only, never titles).
    NotMatched(String),
    NoButton,
    /// The close button reads disabled (a sheet or dialog may be open).
    Disabled,
}

/// The window's own close button, found by role and subrole: its
/// AXCloseButton when that element is a button with the close button
/// subrole, else the child that is. Returns it with its enabled state.
/// Nothing else in the window is read.
pub(crate) fn close_button<B: AxBackend>(
    b: &B,
    win: &B::El,
) -> Result<Option<(B::El, bool)>, AxErr> {
    let check = |el: &B::El| -> Option<bool> {
        let v = b
            .attrs(el, &[attr::AXRole, attr::AXSubrole, attr::AXEnabled])
            .ok()?;
        let s = |i: usize| {
            v.get(i)
                .cloned()
                .flatten()
                .and_then(|x| x.as_str().map(String::from))
        };
        (s(0).as_deref() == Some(role::AXButton) && s(1).as_deref() == Some(subrole::AXCloseButton))
            .then(|| bool_at(&v, 2).unwrap_or(true))
    };
    match b.attr(win, attr::AXCloseButton) {
        Ok(Some(AxValue::El(e))) => {
            if let Some(on) = check(&e) {
                return Ok(Some((e, on)));
            }
        }
        Err(AxErr::InvalidElement) => return Err(AxErr::InvalidElement),
        _ => {}
    }
    let kids = match b.attr(win, attr::AXChildren) {
        Ok(Some(AxValue::List(k))) => k,
        Ok(_) | Err(AxErr::AttributeUnsupported | AxErr::NoValue) => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(kids
        .iter()
        .filter_map(|k| k.as_el())
        .find_map(|k| check(k).map(|on| (k.clone(), on))))
}

/// The narrow close (DECISIONS 28): finds window `id` of app `pid` by
/// reading only each window's frame and minimized state (to match the
/// CGWindowList id), finds its close button, and presses that button if it
/// is enabled. Never reads titles or any other part of a window.
fn close_refused_window<B: AxBackend>(
    b: &B,
    pid: i32,
    id: u32,
    cg: &[CgWindow],
) -> Result<Narrow, AxErr> {
    let app = b.app_element(pid);
    let (list, _, _) = window_list(b, &app)?;
    let mut wins: Vec<Win<B::El>> = Vec::new();
    for w in list {
        let v = match b.attrs(
            &w,
            &[
                attr::AXFrame,
                attr::AXPosition,
                attr::AXSize,
                attr::AXMinimized,
            ],
        ) {
            Ok(v) => v,
            Err(AxErr::InvalidElement) => continue,
            Err(e) => return Err(e),
        };
        let cg_id = b.window_id(&w).ok().flatten();
        wins.push(Win {
            el: w,
            title: String::new(),
            frame: frame_of(&v),
            cg: cg_id,
            id_ambiguous: false,
            minimized: bool_at(&v, 3).unwrap_or(false),
            focused: false,
            main: false,
            subrole: None,
            sheet: None,
        });
    }
    match_windows(&mut wins, cg, pid);
    let seen = || {
        let ax: Vec<String> = wins
            .iter()
            .map(|w| {
                let f = w
                    .frame
                    .map(|f| format!("({:.0}, {:.0}) {:.0}x{:.0}", f.x, f.y, f.w, f.h))
                    .unwrap_or_else(|| "no frame".into());
                match w.cg {
                    Some(c) => format!("{f} w{c}"),
                    None => format!("{f} unmatched"),
                }
            })
            .collect();
        let want = cg
            .iter()
            .find(|c| c.id == id)
            .map(|c| {
                format!(
                    "({:.0}, {:.0}) {:.0}x{:.0} layer {}",
                    c.bounds.x, c.bounds.y, c.bounds.w, c.bounds.h, c.layer
                )
            })
            .unwrap_or_else(|| "not listed".into());
        format!(
            "accessibility lists {} window(s): {}; the window server has w{id} at {want}",
            ax.len(),
            if ax.is_empty() {
                "none".into()
            } else {
                ax.join(", ")
            }
        )
    };
    let Some(w) = wins.iter().find(|w| w.cg == Some(id)).cloned() else {
        return Ok(Narrow::NotMatched(seen()));
    };
    match close_button(b, &w.el)? {
        None => Ok(Narrow::NoButton),
        Some((_, false)) => Ok(Narrow::Disabled),
        Some((btn, true)) => {
            b.perform(&btn, action::AXPress)?;
            Ok(Narrow::Pressed)
        }
    }
}

/// How the window was changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    /// An attribute was set (its name).
    Set(&'static str),
    /// A title bar button was pressed (its attribute name).
    Button(&'static str),
    /// An action was performed on the window.
    Perform(&'static str),
}

impl Route {
    fn words(self) -> &'static str {
        match self {
            Route::Set(attr::AXMinimized) => "AX minimized",
            Route::Set(attr::AXFullScreen) => "AX full screen",
            Route::Set(attr::AXPosition) => "AX position",
            Route::Set(attr::AXSize) => "AX size",
            Route::Set(attr::AXMain) => "AX main",
            Route::Set(_) => "AX attribute",
            Route::Button(_) | Route::Perform(action::AXPress) => "AX press",
            Route::Perform(action::AXRaise) => "AX raise",
            Route::Perform(_) => "AX action",
        }
    }

    fn audit(self) -> &'static str {
        match self {
            Route::Set(attr::AXMinimized) => "ax-minimized",
            Route::Set(attr::AXFullScreen) => "ax-full-screen",
            Route::Set(attr::AXPosition) => "ax-position",
            Route::Set(attr::AXSize) => "ax-size",
            Route::Set(_) => "ax-set",
            Route::Button(_) => "ax-press",
            Route::Perform(_) => "ax-raise",
        }
    }

    fn button_name(self) -> &'static str {
        match self {
            Route::Button(attr::AXCloseButton) => "close button",
            Route::Button(attr::AXZoomButton) => "zoom button",
            Route::Button(attr::AXMinimizeButton) => "minimize button",
            Route::Button(attr::AXFullScreenButton) => "full screen button",
            _ => "button",
        }
    }
}

/// The first line of the report, from the route taken.
type DoneText = Box<dyn Fn(Route) -> String>;

/// One step on the worker: set an attribute, falling back to a title bar
/// button or a window action when the attribute cannot be set.
#[derive(Clone)]
struct Plan<E> {
    set: Option<(&'static str, AxValue<E>)>,
    button: Option<&'static str>,
    perform: Option<&'static str>,
}

fn run_plan<B: AxBackend>(b: &B, win: &B::El, p: Plan<B::El>) -> Result<Route, AxErr> {
    if let Some((name, v)) = p.set {
        // Only "no such attribute" means not settable: a busy app or a
        // window that went away is reported as such, not as not_settable.
        let can = match b.settable(win, name) {
            Ok(c) => c,
            Err(AxErr::AttributeUnsupported | AxErr::NoValue) => false,
            Err(e) => return Err(e),
        };
        if can {
            match b.set_attr(win, name, v) {
                Ok(()) => return Ok(Route::Set(name)),
                Err(AxErr::AttributeUnsupported | AxErr::IllegalArgument)
                    if p.button.is_some() || p.perform.is_some() => {}
                Err(e) => return Err(e),
            }
        }
    }
    if let Some(a) = p.perform {
        let acts = b.action_names(win)?;
        if acts.iter().any(|x| x == a) {
            b.perform(win, a)?;
            return Ok(Route::Perform(a));
        }
    }
    if let Some(name) = p.button
        && let Some(btn) = title_button(b, win, name)
    {
        b.perform(&btn, action::AXPress)?;
        return Ok(Route::Button(name));
    }
    Err(AxErr::AttributeUnsupported)
}

/// `(100, 80) 900x700`.
fn fmt_rect(r: &Rect) -> String {
    format!(
        "({}, {}) {}x{}",
        fmt_num(r.x.round()),
        fmt_num(r.y.round()),
        fmt_num(r.w.round()),
        fmt_num(r.h.round())
    )
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() <= SAME
}

fn same_frame(a: Option<Rect>, b: Option<Rect>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => near(a.x, b.x) && near(a.y, b.y) && near(a.w, b.w) && near(a.h, b.h),
        (None, None) => true,
        _ => false,
    }
}

/// The example for a missing or wrong pair of numbers.
fn example(a: WindowAction) -> &'static str {
    match a {
        WindowAction::Move => r#"{"window":"w4821","action":"move","x":100,"y":80}"#,
        _ => r#"{"window":"w4821","action":"resize","width":900,"height":700}"#,
    }
}

fn bad_args(a: WindowAction, msg: &str) -> Fail {
    let shape = fm_proto::tools::find("mac_window")
        .map(fm_proto::tools::shape)
        .unwrap_or_default();
    Fail::from(
        ToolError::new(ErrorCode::InvalidArgs, msg)
            .with_details(format!("Expected: {shape}\nExample: {}", example(a))),
    )
}

/// Checks the numbers that go with the action.
fn check_args(a: &WindowArgs) -> Res<()> {
    let pos = [a.x, a.y];
    let size = [a.width, a.height];
    match a.action {
        WindowAction::Move => {
            if pos.iter().any(Option::is_none) {
                return Err(bad_args(
                    a.action,
                    "move needs x and y: the new top-left corner in global display points.",
                ));
            }
            if size.iter().any(Option::is_some) {
                return Err(bad_args(
                    a.action,
                    "move takes only x and y; to change the size, call resize with width and height.",
                ));
            }
        }
        WindowAction::Resize => {
            let (Some(w), Some(h)) = (a.width, a.height) else {
                return Err(bad_args(
                    a.action,
                    "resize needs width and height in points.",
                ));
            };
            if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
                return Err(bad_args(
                    a.action,
                    "resize needs a positive width and height in points.",
                ));
            }
            if pos.iter().any(Option::is_some) {
                return Err(bad_args(
                    a.action,
                    "resize takes only width and height; to change the position, call move with x and y.",
                ));
            }
        }
        _ => {
            if pos.iter().chain(size.iter()).any(Option::is_some) {
                return Err(bad_args(
                    a.action,
                    "x, y, width and height go only with move or resize.",
                ));
            }
        }
    }
    Ok(())
}

fn action_word(a: WindowAction) -> &'static str {
    match a {
        WindowAction::Raise => "raise",
        WindowAction::Minimize => "minimize",
        WindowAction::Restore => "restore",
        WindowAction::Close => "close",
        WindowAction::Zoom => "zoom",
        WindowAction::Fullscreen => "fullscreen",
        WindowAction::Move => "move",
        WindowAction::Resize => "resize",
        WindowAction::Focus => "focus",
    }
}

/// What was asked, as the verdict checks it.
#[derive(Debug, Clone, Copy)]
enum Want {
    Front,
    Minimized(bool),
    Restored,
    FullScreen,
    Origin(f64, f64),
    Size(f64, f64),
    /// Any frame change (zoom).
    FrameChange,
    /// Closed or a sheet: judged from the tree (close).
    Tree,
}

impl Want {
    fn holds(self, before: &WinState, s: &WinState) -> bool {
        match self {
            Want::Front => s.in_front(),
            Want::Minimized(m) => s.minimized == Some(m),
            Want::Restored => s.minimized == Some(false) && s.fullscreen != Some(true),
            Want::FullScreen => s.fullscreen == Some(true),
            Want::Origin(x, y) => s.frame.is_some_and(|f| near(f.x, x) && near(f.y, y)),
            Want::Size(w, h) => s.frame.is_some_and(|f| near(f.w, w) && near(f.h, h)),
            Want::FrameChange => s.frame.is_some() && !same_frame(s.frame, before.frame),
            Want::Tree => false,
        }
    }
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    pub(crate) fn mac_window(&self, ctx: &CallContext, a: &WindowArgs) -> Res<Done> {
        check_args(a)?;
        let t = match self.target_window(ctx, Some(&a.window), None) {
            Ok(t) => t,
            // A refused app's window may still be closed, through its own
            // close button and nothing else (DECISIONS 28).
            Err(f)
                if a.action == WindowAction::Close
                    && f.audit
                        .refused
                        .as_ref()
                        .is_some_and(RefusalReason::allows_close_and_quit) =>
            {
                let why = f.audit.refused.clone().expect("checked above");
                return self.close_refused(a, why);
            }
            Err(f) => return Err(self.other_space(&a.window, f)),
        };
        let audit_t = t.audit();
        let with_audit = |f: Fail| f.with_target(Some(audit_t.clone()));
        if a.action == WindowAction::Focus {
            // Activating an app moves the user's frontmost app: a take-over
            // (DESIGN 8.2). The window is resolved first so a refused app, a
            // closed window or a bad ref answer as such (DESIGN 11.6).
            if a.takeover == Some(true) {
                return self.focus_takeover(ctx, &t);
            }
            return Err(with_audit(
                takeover_needed(format!(
                    "focus activates {} and brings {} in front of the user's work, which is a take-over. Use action raise to bring the window forward within its app in the background.",
                    t.app.name,
                    t.win.label()
                ))
                .routable(),
            ));
        }
        let before = match self.read_state(&t).map_err(|e| with_audit(e.into()))? {
            Some(s) => s,
            None => {
                return Err(with_audit(err(
                    ErrorCode::WindowNotFound,
                    format!("{} closed.", t.win.label()),
                )));
            }
        };
        let label = t.win.label();
        let app = t.app.name.clone();
        let front_app = self.platform.frontmost_pid();

        // What to do, or a report that nothing needs doing.
        let mut snap_before: Option<Snap<B::El>> = None;
        let (plan, want, done): (Plan<B::El>, Want, DoneText) = match a.action {
            WindowAction::Raise => (
                Plan {
                    set: None,
                    button: None,
                    perform: Some(action::AXRaise),
                },
                Want::Front,
                Box::new({
                    let (l, ap) = (label.clone(), app.clone());
                    move |r| {
                        format!(
                            "Raised {l} within {ap} by {}, without activating {ap}",
                            r.words()
                        )
                    }
                }),
            ),
            WindowAction::Minimize => {
                if before.minimized == Some(true) {
                    return self.already(ctx, &t, &before, a, "minimized");
                }
                (
                    Plan {
                        set: Some((attr::AXMinimized, AxValue::Bool(true))),
                        button: Some(attr::AXMinimizeButton),
                        perform: None,
                    },
                    Want::Minimized(true),
                    Box::new({
                        let (l, ap) = (label.clone(), app.clone());
                        move |r| match r {
                            Route::Button(_) => format!(
                                "Pressed the {} of {l} in {ap} by AX press",
                                r.button_name()
                            ),
                            _ => format!("Minimized {l} of {ap} by {}", r.words()),
                        }
                    }),
                )
            }
            WindowAction::Restore => {
                let plan = if before.fullscreen == Some(true) {
                    Plan {
                        set: Some((attr::AXFullScreen, AxValue::Bool(false))),
                        button: Some(attr::AXFullScreenButton),
                        perform: None,
                    }
                } else if before.minimized == Some(false) {
                    // Only what was read is claimed.
                    let what = if before.fullscreen == Some(false) {
                        "restored (not minimized and not full screen)"
                    } else {
                        "restored (not minimized; it does not report full screen)"
                    };
                    return self.already(ctx, &t, &before, a, what);
                } else {
                    // Minimized, or the window does not say: write it; the
                    // verdict says what reads back.
                    Plan {
                        set: Some((attr::AXMinimized, AxValue::Bool(false))),
                        button: None,
                        perform: None,
                    }
                };
                (
                    plan,
                    Want::Restored,
                    Box::new({
                        let (l, ap) = (label.clone(), app.clone());
                        move |r| match r {
                            Route::Button(_) => format!(
                                "Pressed the {} of {l} in {ap} by AX press to leave full screen",
                                r.button_name()
                            ),
                            Route::Set(attr::AXFullScreen) => {
                                format!("Took {l} of {ap} out of full screen by {}", r.words())
                            }
                            _ => format!("Restored {l} of {ap} by {}", r.words()),
                        }
                    }),
                )
            }
            WindowAction::Close => {
                let snap = self.before(&t, &audit_t)?;
                self.check_sheet(ctx, &t, &snap)?;
                snap_before = Some(snap);
                (
                    Plan {
                        set: None,
                        button: Some(attr::AXCloseButton),
                        perform: None,
                    },
                    Want::Tree,
                    Box::new({
                        let (l, ap) = (label.clone(), app.clone());
                        move |r| {
                            format!("Pressed the {} of {l} in {ap} by AX press", r.button_name())
                        }
                    }),
                )
            }
            WindowAction::Zoom => (
                Plan {
                    set: None,
                    button: Some(attr::AXZoomButton),
                    perform: None,
                },
                Want::FrameChange,
                Box::new({
                    let (l, ap) = (label.clone(), app.clone());
                    move |r| format!("Pressed the {} of {l} in {ap} by AX press", r.button_name())
                }),
            ),
            WindowAction::Fullscreen => {
                if before.fullscreen == Some(true) {
                    return self.already(ctx, &t, &before, a, "full screen");
                }
                (
                    Plan {
                        set: Some((attr::AXFullScreen, AxValue::Bool(true))),
                        button: Some(attr::AXFullScreenButton),
                        perform: None,
                    },
                    Want::FullScreen,
                    Box::new({
                        let (l, ap) = (label.clone(), app.clone());
                        move |r| match r {
                            Route::Button(_) => format!(
                                "Pressed the {} of {l} in {ap} by AX press",
                                r.button_name()
                            ),
                            _ => format!("Set {l} of {ap} to full screen by {}", r.words()),
                        }
                    }),
                )
            }
            WindowAction::Move => {
                let (x, y) = (a.x.unwrap_or_default(), a.y.unwrap_or_default());
                (
                    Plan {
                        set: Some((attr::AXPosition, AxValue::Point(x, y))),
                        button: None,
                        perform: None,
                    },
                    Want::Origin(x, y),
                    Box::new({
                        let (l, ap) = (label.clone(), app.clone());
                        move |r| {
                            format!(
                                "Moved {l} of {ap} to ({}, {}) by {}",
                                fmt_num(x),
                                fmt_num(y),
                                r.words()
                            )
                        }
                    }),
                )
            }
            WindowAction::Resize => {
                let (w, h) = (a.width.unwrap_or_default(), a.height.unwrap_or_default());
                (
                    Plan {
                        set: Some((attr::AXSize, AxValue::Size(w, h))),
                        button: None,
                        perform: None,
                    },
                    Want::Size(w, h),
                    Box::new({
                        let (l, ap) = (label.clone(), app.clone());
                        move |r| {
                            format!(
                                "Resized {l} of {ap} to {}x{} by {}",
                                fmt_num(w),
                                fmt_num(h),
                                r.words()
                            )
                        }
                    }),
                )
            }
            WindowAction::Focus => unreachable!("focus returned above"),
        };

        let win = t.win.el.clone();
        let p = plan.clone();
        let outcome = self
            .ax(&t.app.key, &t.app.name, move |b, _| run_plan(b, &win, p))
            .map_err(|e| with_audit(e.into()))?;
        let route = match outcome {
            Ok(r) => r,
            Err(AxErr::AttributeUnsupported | AxErr::ActionUnsupported) => {
                let how = match a.action {
                    WindowAction::Close => {
                        localize("it has no close button; try mac_menu with File > Close")
                    }
                    WindowAction::Zoom => "it has no zoom button".into(),
                    WindowAction::Raise => "it offers no raise action".into(),
                    WindowAction::Restore if before.minimized.is_none() => {
                        "it does not report whether it is minimized and does not take AXMinimized"
                            .into()
                    }
                    _ => "it does not take that change through accessibility".into(),
                };
                return Err(with_audit(err(
                    ErrorCode::NotSettable,
                    format!(
                        "{label} of {app} cannot {} in the background: {how}.",
                        action_word(a.action)
                    ),
                )));
            }
            Err(e) => return Err(with_audit(ax_error(e, &app).into())),
        };

        // Read back.
        let mut tree: Vec<Change<B::El>> = Vec::new();
        let mut sheet_note = None;
        let (after, verdict) = if let Some(snap) = &snap_before {
            let effect: Effect<B::El> = self.effect(&t, snap);
            let gone = effect
                .changes
                .iter()
                .any(|c| matches!(c, Change::WindowClosed(_)));
            if let Some(Change::DialogOpened(n)) = effect
                .changes
                .iter()
                .find(|c| matches!(c, Change::DialogOpened(_)))
            {
                sheet_note = self.sheet_buttons(ctx, &t, &n.el, None);
            }
            let verdict = Self::verdict_of(
                &effect,
                &localize(
                    "The window is still open with no sheet. Call mac_read on it: the app may need its own Close menu item (mac_menu File > Close)",
                ),
            );
            tree = effect.changes;
            let after = if gone {
                Read::Gone
            } else {
                match self.read_state(&t) {
                    Ok(Some(s)) => Read::Now(s),
                    Ok(None) => Read::Gone,
                    Err(_) => Read::Failed,
                }
            };
            (after, verdict)
        } else {
            let after = self.poll_state(&t, &|s| want.holds(&before, s));
            let verdict = self.window_verdict(a.action, want, route, &before, &after);
            (after, verdict)
        };

        // Changes: the window's own state, then the tree.
        let mut lines: Vec<String> = Vec::new();
        if let Read::Now(s) = &after {
            lines.extend(state_changes(&before, s, &app));
        }
        const MAX: usize = 8;
        let mut label_of = |n: &SNode<B::El>| self.label_for(ctx, &t, n);
        let tree_lines: Vec<String> = tree
            .iter()
            .map(|c| render_change(c, None, &mut label_of))
            .collect();
        lines.extend(tree_lines);
        if lines.len() > MAX {
            let more = lines.len() - MAX;
            lines.truncate(MAX);
            lines.push(format!("and {more} more"));
        }

        let mut notes = Vec::new();
        if let Some(n) = sheet_note {
            notes.push(n);
        }
        notes.push(self.state_line(&t, &after));
        if a.action == WindowAction::Raise
            && matches!(verdict, Verdict::Verified { .. })
            && self.platform.frontmost_pid() == front_app
        {
            let name = front_app
                .and_then(|p| self.app_by_pid(p))
                .map(|x| x.name)
                .unwrap_or_else(|| "no app".into());
            notes.push(format!(
                "Note: the frontmost app is unchanged ({name}); the window was raised only within {app}."
            ));
        }
        let space_move = a.action == WindowAction::Fullscreen
            || (a.action == WindowAction::Restore && before.fullscreen == Some(true));
        if space_move {
            notes.push(format!(
                "Note: full screen gives the window its own Space; macOS may switch the user's display to or from that Space and bring {app} forward, so the user's view can change."
            ));
        }
        let (more, activated) = self.notes(ctx, &t.app, front_app);
        notes.extend(more);

        let ret = a.return_mode.unwrap_or_default();
        let mut t2 = t.clone();
        if let Read::Now(s) = &after {
            t2.win.frame = s.frame.or(t2.win.frame);
        }
        let text = self.window_report(
            ctx,
            &t2,
            done(route),
            lines.clone(),
            verdict.clone(),
            notes,
            ret,
            matches!(after, Read::Now(_)),
        );
        Ok(Done {
            text,
            audit: AuditFacts {
                target: Some(audit_t),
                route: Some(route.audit().into()),
                verdict: Some(verdict.code()),
                changes: lines,
                activation: activated,
                ..AuditFacts::default()
            },
        })
    }

    /// `close` on a window of a refused app (DECISIONS 28): its close
    /// button is pressed and nothing else is read or pressed; the verdict
    /// comes from CGWindowList. If the window stays, the app may be asking
    /// the user (a save sheet): the result says so without looking, and the
    /// user answers it.
    fn close_refused(&self, a: &WindowArgs, why: RefusalReason) -> Res<Done> {
        let id: WindowRef = a.window.parse().map_err(Fail::from)?;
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
        // The app as a whole is checked again: a fixed entry never gets
        // here, whatever the window said.
        if let Some(w) = self.app_refusal(&app)
            && !w.allows_close_and_quit()
        {
            return Err(self.refused(w, Some(crate::target::app_audit(&app))));
        }
        let audit_t = AuditTarget {
            bundle_id: app.bundle_id.clone(),
            pid: app.key.pid,
            window: Some(id.to_string()),
            title: None,
            element: Some(AuditElement {
                element_ref: String::new(),
                role: "close button".into(),
                name: String::new(),
            }),
        };
        const ROUTE: &str = "close-button-refused-app";
        let fail = |e: ToolError| {
            Fail::new(
                e,
                AuditFacts {
                    target: Some(audit_t.clone()),
                    route: Some(ROUTE.into()),
                    ..AuditFacts::default()
                },
            )
        };
        let name = app.name.clone();
        let refused = why.message();
        let untouched = format!("{PRODUCT} reads and presses nothing else in {name} ({refused})");
        let pid = app.key.pid;
        let cgs = self.platform.windows();
        let found = self
            .ax(&app.key, &app.name, move |b, _| {
                close_refused_window(b, pid, id.0, &cgs)
            })
            .map_err(fail)?
            .map_err(|e| fail(ax_error(e, &name)))?;
        match found {
            Narrow::Pressed => {}
            Narrow::NotMatched(seen) => {
                return Err(fail(ToolError::new(
                    ErrorCode::WindowNotFound,
                    format!(
                        "{id} of {name} is not one of the windows {name} shows to accessibility ({seen}). It is often a dialog the system shows for the app (a password or permission prompt), which only the user can answer: ask the user to answer or close it, or quit {name} with {TOOL_PREFIX}quit."
                    ),
                )));
            }
            Narrow::NoButton => {
                return Err(fail(ToolError::new(
                    ErrorCode::NotSettable,
                    format!(
                        "window {id} of {name} has no close button; {untouched}, so ask the user to close it, or quit {name} with {TOOL_PREFIX}quit."
                    ),
                )));
            }
            Narrow::Disabled => {
                return Err(fail(ToolError::new(
                    ErrorCode::NotSettable,
                    format!(
                        "the close button of window {id} in {name} is disabled: {name} may be asking the user something in that window (a sheet or dialog). {untouched}, so ask the user to answer it or close the window."
                    ),
                )));
            }
        }
        // Judged from CGWindowList alone: the window id goes away.
        let start = self.clock.now();
        let gone = loop {
            if !self.platform.windows().iter().any(|w| w.id == id.0) {
                break true;
            }
            if self.clock.now().saturating_duration_since(start) >= self.cfg.verify_window {
                break false;
            }
            self.clock.sleep(self.cfg.poll);
        };
        let done = format!("Pressed the close button of window {id} in {name} by AX press");
        let mut changes = Vec::new();
        let verdict = if gone {
            changes.push(format!("window {id} closed"));
            Verdict::Verified {
                evidence: "the window closed".into(),
            }
        } else {
            Verdict::Unverifiable {
                why: format!(
                    "window {id} is still open after {}, and {PRODUCT} does not read a refused app's windows, so it cannot tell whether {name} is asking the user something (for example whether to save changes)",
                    fm_proto::results::seconds(self.cfg.verify_window)
                ),
            }
        };
        let mut notes = vec![format!(
            "Note: {}. Only that window's close button was pressed; nothing in it was read.",
            upper_first(refused.trim_end_matches('.'))
        )];
        if !gone {
            notes.push(format!(
                "Note: if {name} is asking, ask the user to answer it; {PRODUCT} never touches it."
            ));
        }
        let rep = ActionReport {
            done,
            changes: changes.clone(),
            verdict: verdict.clone(),
            notes,
        };
        Ok(Done {
            text: rep.render(),
            audit: AuditFacts {
                target: Some(audit_t),
                route: Some(ROUTE.into()),
                verdict: Some(verdict.code()),
                changes,
                ..AuditFacts::default()
            },
        })
    }

    /// A `window_not_found` for a window CGWindowList still lists off screen
    /// for a running app that does not list it through accessibility: AX
    /// lists only the current Space, so the window is most likely on another
    /// Space (a full-screen window has its own). Other failures pass through.
    fn other_space(&self, w: &str, f: Fail) -> Fail {
        if f.err.code != ErrorCode::WindowNotFound {
            return f;
        }
        let Ok(id) = w.parse::<fm_proto::ids::WindowRef>() else {
            return f;
        };
        let Some(cg) = self
            .platform
            .windows()
            .into_iter()
            .find(|c| c.id == id.0 && !c.on_screen)
        else {
            return f;
        };
        let Some(app) = self.app_by_pid(cg.pid) else {
            return f;
        };
        Fail::from(
            ToolError::new(
                ErrorCode::WindowNotFound,
                format!(
                    "{id} of {} is listed off screen and {} does not list it through accessibility: it is probably on another Space, for example full screen in its own Space.",
                    app.name, app.name
                ),
            )
            .with_details(
                localize("Accessibility reaches only windows on the current Space. Ask the user to switch to that Space (or leave full screen there), then call mac_context."),
            ),
        )
        .with_target(Some(crate::target::app_audit(&app)))
    }

    /// The window's state now; `None` when it is gone.
    fn read_state(&self, t: &Target<B::El>) -> Result<Option<WinState>, ToolError> {
        let pid = t.app.key.pid;
        let el = t.win.el.clone();
        self.ax(&t.app.key, &t.app.name, move |b, _| win_state(b, pid, &el))?
            .map_err(|e| ax_error(e, &t.app.name))
    }

    /// Reads the window until `ok` holds, it is gone, or the verify window
    /// passes (on the Clock).
    fn poll_state(&self, t: &Target<B::El>, ok: &dyn Fn(&WinState) -> bool) -> Read {
        let start = self.clock.now();
        loop {
            let r = match self.read_state(t) {
                Ok(Some(s)) => Read::Now(s),
                Ok(None) => Read::Gone,
                Err(_) => Read::Failed,
            };
            let done = match &r {
                Read::Now(s) => ok(s),
                Read::Gone => true,
                Read::Failed => false,
            };
            if done || self.clock.now().saturating_duration_since(start) >= self.cfg.verify_window {
                return r;
            }
            self.clock.sleep(self.cfg.poll);
        }
    }

    /// The verdict of a state action from what the window reads now.
    fn window_verdict(
        &self,
        act: WindowAction,
        want: Want,
        route: Route,
        before: &WinState,
        after: &Read,
    ) -> Verdict {
        let no_change = |next: &str| Verdict::NoChange {
            within: self.cfg.verify_window,
            next_step: next.into(),
        };
        let s = match after {
            Read::Now(s) => s,
            Read::Gone => {
                return Verdict::Unverifiable {
                    why: "the window closed after the action, so its state cannot be read".into(),
                };
            }
            Read::Failed => {
                return Verdict::Unverifiable {
                    why: "the window could not be read again after the action".into(),
                };
            }
        };
        if want.holds(before, s) {
            let evidence = match want {
                Want::Front => "the window is now the front window of its app".to_string(),
                Want::Minimized(true) => "the window reads minimized".into(),
                Want::Minimized(false) | Want::Restored => {
                    if s.fullscreen == Some(false) {
                        "the window reads not minimized and not full screen".into()
                    } else {
                        "the window reads not minimized (it does not report full screen)".into()
                    }
                }
                Want::FullScreen => "the window reads full screen".into(),
                Want::Origin(..) | Want::Size(..) | Want::FrameChange => format!(
                    "the window frame reads {}",
                    s.frame.as_ref().map(fmt_rect).unwrap_or_default()
                ),
                Want::Tree => String::new(),
            };
            return Verdict::Verified { evidence };
        }
        let set = matches!(route, Route::Set(_));
        // A minimized or full-screen window does not raise, move, resize or
        // zoom: say so, and that restore comes first.
        let held = if s.minimized == Some(true) {
            Some("minimized")
        } else if s.fullscreen == Some(true) {
            Some("full screen")
        } else {
            None
        };
        if let Some(h) = held
            && matches!(
                act,
                WindowAction::Raise
                    | WindowAction::Move
                    | WindowAction::Resize
                    | WindowAction::Zoom
            )
        {
            let next = format!(
                "The window is {h}: call {TOOL_PREFIX}window with action restore first, then {} again",
                action_word(act)
            );
            return if set {
                Verdict::Unverifiable {
                    why: format!(
                        "the window is {h}, so the change does not show; call {TOOL_PREFIX}window with action restore first, then {} again",
                        action_word(act)
                    ),
                }
            } else {
                no_change(&next)
            };
        }
        let frame_now = s.frame.as_ref().map(fmt_rect);
        match want {
            Want::Origin(..) | Want::Size(..) => match frame_now {
                None => Verdict::Unverifiable {
                    why: "the window does not report its frame, so the change cannot be read back"
                        .into(),
                },
                Some(f) if same_frame(s.frame, before.frame) => Verdict::Unverifiable {
                    why: format!(
                        "the window still reads {f}, so it may ignore accessibility writes or not allow that {}; check with {TOOL_PREFIX}context",
                        if matches!(want, Want::Size(..)) {
                            "size"
                        } else {
                            "position"
                        }
                    ),
                },
                Some(f) => Verdict::Unverifiable {
                    why: format!(
                        "the window now reads {f}, not what was asked: the app or the display limits it"
                    ),
                },
            },
            Want::FullScreen if s.fullscreen.is_none() => {
                if !same_frame(s.frame, before.frame) {
                    Verdict::Verified {
                        evidence: format!(
                            "the window frame changed to {} (it does not report full screen itself)",
                            frame_now.unwrap_or_default()
                        ),
                    }
                } else {
                    Verdict::Unverifiable {
                        why: "the window does not report whether it is full screen".into(),
                    }
                }
            }
            Want::Minimized(_) | Want::Restored if s.minimized.is_none() => Verdict::Unverifiable {
                why: "the window does not report whether it is minimized".into(),
            },
            _ if set => Verdict::Unverifiable {
                why: format!(
                    "the window still reads {}, so it may ignore accessibility writes; check with {TOOL_PREFIX}context",
                    short_state(s)
                ),
            },
            Want::Front => no_change(&localize(
                "Call mac_context to see the window order; the app may raise windows only when it is active",
            )),
            _ => no_change(&format!(
                "Call {TOOL_PREFIX}context to check the window before trying {} again",
                action_word(act)
            )),
        }
    }

    /// The report when the window is already in the asked state.
    fn already(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
        s: &WinState,
        a: &WindowArgs,
        what: &str,
    ) -> Res<Done> {
        let done = format!(
            "{} of {} was already {what}; nothing was changed",
            t.win.label(),
            t.app.name
        );
        let verdict = Verdict::Verified {
            evidence: format!("the window reads {what}"),
        };
        let mut notes = vec![self.state_line(t, &Read::Now(s.clone()))];
        notes.extend(self.notes(ctx, &t.app, self.platform.frontmost_pid()).0);
        let text = self.window_report(
            ctx,
            t,
            done,
            Vec::new(),
            verdict.clone(),
            notes,
            a.return_mode.unwrap_or_default(),
            true,
        );
        Ok(Done {
            text,
            audit: AuditFacts {
                target: Some(t.audit()),
                route: Some("none".into()),
                verdict: Some(verdict.code()),
                ..AuditFacts::default()
            },
        })
    }

    /// `Window now: ...` with the AX state and the CGWindowList entry.
    fn state_line(&self, t: &Target<B::El>, r: &Read) -> String {
        let s = match r {
            Read::Now(s) => s,
            Read::Gone => return "Window now: closed.".into(),
            Read::Failed => return "Window now: it could not be read.".into(),
        };
        let mut parts: Vec<String> = Vec::new();
        parts.push(match &s.frame {
            Some(f) => format!("frame {} points", fmt_rect(f)),
            None => "frame not reported".into(),
        });
        parts.push(match s.minimized {
            Some(true) => "minimized".into(),
            Some(false) => "not minimized".into(),
            None => "minimized unknown".into(),
        });
        parts.push(match s.fullscreen {
            Some(true) => "full screen".into(),
            Some(false) => "not full screen".into(),
            None => "full screen unknown".into(),
        });
        if s.in_front() {
            parts.push(format!("front window of {}", t.app.name));
        }
        let cg = t
            .win
            .cg
            .and_then(|id| self.platform.windows().into_iter().find(|w| w.id == id));
        let cg = match cg {
            Some(w) => format!(
                "CGWindowList: {}, bounds {}",
                if w.on_screen {
                    "on screen"
                } else {
                    "off screen"
                },
                fmt_rect(&w.bounds)
            ),
            None => "CGWindowList: not listed".into(),
        };
        format!("Window now: {}; {cg}.", parts.join(", "))
    }

    /// The buttons of a sheet in the latest tree, with refs:
    /// `Sheet "Save changes?" [m5] buttons: "Don't Save" [m6], ...`.
    fn sheet_buttons(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
        sheet: &B::El,
        snap: Option<&Snap<B::El>>,
    ) -> Option<String> {
        let fresh;
        let snap = match snap {
            Some(s) => s,
            None => {
                fresh = self.snap(t).ok()?;
                &fresh
            }
        };
        let root = snap.root.as_ref()?;
        let mut node: Option<&SNode<B::El>> = None;
        root.visit(&mut |n, _| {
            if node.is_none() && &n.el == sheet {
                node = Some(n);
            }
        });
        let s = node?;
        let mut buttons: Vec<&SNode<B::El>> = Vec::new();
        s.visit(&mut |n, _| {
            if n.ax_role == role::AXButton && !n.name.is_empty() {
                buttons.push(n);
            }
        });
        let list: Vec<String> = buttons
            .iter()
            .take(6)
            .map(|n| {
                let mark = if n.default {
                    " (default)"
                } else if n.cancel || titles_match(&n.name, "Cancel") {
                    " (cancel)"
                } else {
                    ""
                };
                format!(
                    "{} [{}]{mark}",
                    quoted(&n.name, 40),
                    self.label_for(ctx, t, n)
                )
            })
            .collect();
        let mut name = s.label();
        if let Some(c) = name.get(..1) {
            name = format!("{}{}", c.to_uppercase(), &name[1..]);
        }
        Some(format!(
            "{name} [{}] buttons: {}. Answer it with {TOOL_PREFIX}press.",
            self.label_for(ctx, t, s),
            if list.is_empty() {
                "(none named)".to_string()
            } else {
                list.join(", ")
            }
        ))
    }

    /// `blocked_by_dialog` when a sheet is already open: the close button
    /// does nothing until the sheet is answered.
    fn check_sheet(&self, ctx: &CallContext, t: &Target<B::El>, snap: &Snap<B::El>) -> Res<()> {
        let Some(root) = &snap.root else {
            return Ok(());
        };
        let mut sheet: Option<&SNode<B::El>> = None;
        root.visit(&mut |n, _| {
            if sheet.is_none() && n.ax_role == role::AXSheet {
                sheet = Some(n);
            }
        });
        let Some(s) = sheet else {
            return Ok(());
        };
        let buttons = self
            .sheet_buttons(ctx, t, &s.el, Some(snap))
            .unwrap_or_default();
        Err(Fail::from(
            ToolError::new(
                ErrorCode::BlockedByDialog,
                format!(
                    "{} is open on {} of {}, so the window cannot close until it is answered.",
                    s.label(),
                    t.win.label(),
                    t.app.name
                ),
            )
            .with_details(buttons),
        )
        .with_target(Some(t.audit())))
    }

    /// Renders the report, as act.rs does, with the window's own changes.
    #[allow(clippy::too_many_arguments)]
    fn window_report(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
        done: String,
        changes: Vec<String>,
        verdict: Verdict,
        notes: Vec<String>,
        ret: ReturnMode,
        alive: bool,
    ) -> String {
        let rep = ActionReport {
            done,
            changes,
            verdict,
            notes,
        };
        match ret {
            ReturnMode::Nothing => rep
                .render()
                .lines()
                .filter(|l| !l.starts_with("Changes: "))
                .collect::<Vec<_>>()
                .join("\n"),
            ReturnMode::Changes => rep.render(),
            ReturnMode::Tree => {
                let mut s = rep.render();
                if alive && let Ok((raw, f)) = self.read_raw(t, None, true) {
                    s.push('\n');
                    s.push_str(&self.render_tree(ctx, t, &raw, f, &View::default(), None));
                }
                s
            }
        }
    }
}

/// The text with its first letter in upper case.
fn upper_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// `not minimized, not full screen` for an ignored write.
fn short_state(s: &WinState) -> String {
    let m = match s.minimized {
        Some(true) => "minimized",
        Some(false) => "not minimized",
        None => "minimized unknown",
    };
    let f = match s.fullscreen {
        Some(true) => "full screen",
        Some(false) => "not full screen",
        None => "full screen unknown",
    };
    format!("{m}, {f}")
}

/// The window's own changes between two reads.
fn state_changes(before: &WinState, after: &WinState, app: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(f) = &after.frame
        && !same_frame(before.frame, after.frame)
    {
        out.push(format!("frame now {}", fmt_rect(f)));
    }
    if after.minimized != before.minimized
        && let Some(m) = after.minimized
    {
        out.push(
            if m {
                "now minimized"
            } else {
                "no longer minimized"
            }
            .into(),
        );
    }
    if after.fullscreen != before.fullscreen
        && let Some(f) = after.fullscreen
    {
        out.push(
            if f {
                "now full screen"
            } else {
                "no longer full screen"
            }
            .into(),
        );
    }
    if after.in_front() && !before.in_front() {
        out.push(format!("now the front window of {app}"));
    }
    out
}
