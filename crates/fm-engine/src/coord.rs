//! Coordinate actions through the delivery ladder (DESIGN 8.1, 9.2):
//!
//! 1. The coordinate is in the frame of a screenshot: `screenshot_id`, else
//!    the session's latest screenshot of the window or display named, else
//!    its latest screenshot of anything; with none, window points of the
//!    target window. A window frame re-reads the window's origin, so a
//!    window that moved since is still hit at the right spot; a window that
//!    changed size is `stale_frame`.
//! 2. A click hit-tests with `element_at_in`. A hit in a refused process
//!    (or, on a display, a refused app's window on top) is `refused_app`
//!    with nothing sent. A hit in the target window on an element with an
//!    accessibility action is pressed exactly as `mac_press` would.
//! 3. Otherwise mouse events are posted to the target pid alone, with the
//!    window-under-pointer field set (the real cursor does not move), and
//!    the window is compared before and after.
//! 4. Nothing changed: `needs_takeover`, with the exact retry line while
//!    take-over is on (else saying it is off in settings, with no retry
//!    line), and the app reads `background=unreliable` in `mac_context` for
//!    this session. A scroll that moved nothing is the No change verdict
//!    instead (the view may be at its end), and a double or triple click
//!    that only selected text is verified by the focused element's
//!    selection. With `takeover: true` the step goes to
//!    [`Engine::coordinate_takeover`] instead: the same events through the
//!    real mouse, under the lease.

use fm_ax_api::global::GlobalEvent;
use fm_ax_api::input::Modifiers;
use fm_ax_api::mouse::{MouseButton, MouseEvent, MouseKind};
use fm_ax_api::names::{action, attr, role};
use fm_ax_api::{AxBackend, AxValue, CgWindow, Clock, Platform};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{AuditFacts, CallContext};
use fm_proto::ids::{ShotRef, WindowRef};
use fm_proto::os::{PRODUCT, TOOL_PREFIX, localize};
use fm_proto::results::Verdict;
use fm_proto::tools::{ComputerAction, ComputerArgs, PressAction};

use crate::computer::{
    DEFAULT_SCROLL, Shown, click_events, drag_events, hover_events, parse_modifiers, scroll_events,
};
use crate::frames::{Frame, FrameTarget};
use crate::geometry::{Point, global_to_window, window_to_global};
use crate::target::{Target, app_audit};
use crate::{Done, Engine, Fail, Res, ax_error, err};

/// Where a pointer action lands.
pub(crate) struct Aim<E> {
    pub t: Target<E>,
    /// Global top-left points.
    pub global: Point,
    /// The same point in the target window's points, now.
    pub local: Point,
    /// The coordinate as sent, and the frame it was read in, for messages:
    /// `(412, 230) in s3`.
    pub shown: String,
    /// The screenshot the coordinate refers to.
    pub frame: Option<u64>,
    /// The window under the pointer (`CgWindow::id`).
    pub window: Option<u32>,
}

fn fmt_pt(p: [f64; 2]) -> String {
    format!(
        "({}, {})",
        crate::walk::fmt_num(p[0]),
        crate::walk::fmt_num(p[1])
    )
}

/// Window levels of app windows: normal windows (0), floating panels and
/// utility windows (3), modal panels (8) and the like, below the Dock (20,
/// `kCGDockWindowLevel`), the menu bar and system overlays.
const APP_LAYERS: std::ops::Range<i32> = 0..20;

/// After a take-over raises its window: how often, and how long apart, the
/// covering check is tried again (raising again) while the window server
/// reorders: up to 1 s.
const RAISE_TRIES: u32 = 10;
const RAISE_SETTLE: std::time::Duration = std::time::Duration::from_millis(100);

/// A result's verb as a prompt says what will happen: `Clicked` is
/// `click at`.
fn present(verb: &str) -> String {
    match verb {
        "Clicked" => "click at".into(),
        "Right-clicked" => "right-click at".into(),
        "Double-clicked" => "double-click at".into(),
        "Triple-clicked" => "triple-click at".into(),
        "Moved the pointer to" => "move the pointer to".into(),
        "Dragged to" => "drag to".into(),
        "Scrolled" => "scroll at".into(),
        v => v.to_lowercase(),
    }
}

/// The topmost on-screen app window at a global point, of any app: what a
/// display screenshot shows on top there, floating panels included.
pub(crate) fn window_at(cg: &[CgWindow], p: Point) -> Option<CgWindow> {
    cg.iter()
        .filter(|w| APP_LAYERS.contains(&w.layer) && w.on_screen && w.bounds.contains(p.0, p.1))
        .min_by_key(|w| w.order)
        .copied()
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    /// The frame a coordinate refers to (step 1).
    fn frame_for(&self, ctx: &CallContext, a: &ComputerArgs) -> Res<Option<Frame>> {
        if let Some(s) = &a.screenshot_id {
            let id: ShotRef = s.parse().map_err(Fail::from)?;
            let (got, issued) = self.with_session(&ctx.session, |ss| {
                (ss.frames.get(id.0).cloned(), ss.frames.issued(id.0))
            });
            return match got {
                Some(f) => Ok(Some(f)),
                None if issued => Err(err(
                    ErrorCode::StaleFrame,
                    format!(
                        "{id} is too old: this session keeps its last {} screenshots.",
                        crate::frames::KEEP
                    ),
                )),
                None => Err(err(
                    ErrorCode::InvalidArgs,
                    format!(
                        "{id} is not a screenshot of this session; take one with {TOOL_PREFIX}computer action screenshot."
                    ),
                )),
            };
        }
        if let Some(w) = &a.window {
            let id: WindowRef = w.parse().map_err(Fail::from)?;
            return Ok(
                self.with_session(&ctx.session, |s| s.frames.latest_of_window(id.0).cloned())
            );
        }
        if let Some(d) = &a.display {
            let displays = self.platform.displays();
            let d = crate::geometry::parse_display(&displays, d).map_err(|m| {
                err(
                    ErrorCode::InvalidArgs,
                    format!("{d:?} is not a display: {m}."),
                )
            })?;
            let t = FrameTarget::Display { id: d.id };
            let f = self.with_session(&ctx.session, |s| s.frames.latest_of(&t).cloned());
            return Ok(Some(f.unwrap_or(Frame {
                id: 0,
                target: t,
                origin: (d.frame.x, d.frame.y),
                size: (d.frame.w, d.frame.h),
                display: Some(d.id),
                factor: 1.0,
            })));
        }
        Ok(self.with_session(&ctx.session, |s| s.frames.latest().cloned()))
    }

    /// Where coordinate `p` lands (step 1, and the refusals of step 2 that
    /// need no hit-test).
    pub(crate) fn aim(&self, ctx: &CallContext, a: &ComputerArgs, p: [f64; 2]) -> Res<Aim<B::El>> {
        if p.iter().any(|v| !v.is_finite()) {
            return Err(err(
                ErrorCode::InvalidArgs,
                "coordinate must be two numbers [x, y].",
            ));
        }
        let frame = self.frame_for(ctx, a)?;
        let inside = |size: Point, what: &str| -> Res<()> {
            if p[0] < 0.0 || p[1] < 0.0 || p[0] >= size.0 || p[1] >= size.1 {
                return Err(err(
                    ErrorCode::InvalidArgs,
                    format!(
                        "{} is outside {what}, which is {}x{} points; send coordinates in its points, not image pixels.",
                        fmt_pt(p),
                        size.0.round() as i64,
                        size.1.round() as i64
                    ),
                ));
            }
            Ok(())
        };
        match frame {
            Some(
                f @ Frame {
                    target: FrameTarget::Window { window, .. },
                    ..
                },
            ) => {
                let t = self.window_by_ref(&WindowRef(window).to_string())?;
                self.check_target(&t)?;
                let now = t.win.frame.ok_or_else(|| {
                    err(
                        ErrorCode::WindowNotFound,
                        format!("{} has no frame now.", t.win.label()),
                    )
                })?;
                // Clicks re-read the window's origin; a new size means the
                // screenshot no longer shows what is there.
                if (now.w - f.size.0).abs() > 1.0 || (now.h - f.size.1).abs() > 1.0 {
                    return Err(Fail::from(ToolError::new(
                        ErrorCode::StaleFrame,
                        format!(
                            "{} changed size since s{} ({}x{} then, {}x{} now), so its coordinates no longer match.",
                            t.win.label(),
                            f.id,
                            f.size.0.round() as i64,
                            f.size.1.round() as i64,
                            now.w.round() as i64,
                            now.h.round() as i64
                        ),
                    ))
                    .with_target(Some(t.audit())));
                }
                inside(f.size, &format!("s{}", f.id))?;
                self.remember(ctx, &t);
                let global = window_to_global((now.x, now.y), (p[0], p[1]));
                Ok(Aim {
                    window: t.win.cg,
                    shown: format!("{} in s{}", fmt_pt(p), f.id),
                    local: (p[0], p[1]),
                    global,
                    frame: Some(f.id),
                    t,
                })
            }
            Some(
                f @ Frame {
                    target: FrameTarget::Display { id },
                    ..
                },
            ) => {
                // The display must still be where the screenshot saw it: a
                // new resolution or arrangement moves every point on it.
                let now = self.platform.displays().into_iter().find(|d| d.id == id);
                let moved = match &now {
                    Some(d) => {
                        (d.frame.x - f.origin.0).abs() > 1.0
                            || (d.frame.y - f.origin.1).abs() > 1.0
                            || (d.frame.w - f.size.0).abs() > 1.0
                            || (d.frame.h - f.size.1).abs() > 1.0
                    }
                    None => true,
                };
                if moved {
                    let what = if f.id > 0 {
                        format!("since s{}", f.id)
                    } else {
                        "since it was read".to_string()
                    };
                    let why = match &now {
                        Some(d) => format!(
                            "display:{id} moved or changed size {what} ({}x{} at ({}, {}) then, {}x{} at ({}, {}) now)",
                            f.size.0.round() as i64,
                            f.size.1.round() as i64,
                            f.origin.0.round() as i64,
                            f.origin.1.round() as i64,
                            d.frame.w.round() as i64,
                            d.frame.h.round() as i64,
                            d.frame.x.round() as i64,
                            d.frame.y.round() as i64,
                        ),
                        None => format!("display:{id} is no longer connected"),
                    };
                    return Err(err(
                        ErrorCode::StaleFrame,
                        format!(
                            "{why}, so coordinates from that screenshot no longer match; take a new screenshot."
                        ),
                    ));
                }
                inside(f.size, &format!("display:{id}"))?;
                let global = window_to_global(f.origin, (p[0], p[1]));
                let cg = self.platform.windows();
                let label = if f.id > 0 {
                    format!("{} in s{}", fmt_pt(p), f.id)
                } else {
                    format!("{} on display:{id}", fmt_pt(p))
                };
                let Some(top) = window_at(&cg, global) else {
                    return Err(err(
                        ErrorCode::WindowNotFound,
                        format!("no window is at {label}: only the desktop is there."),
                    ));
                };
                let Some(app) = self.app_by_pid(top.pid) else {
                    return Err(err(
                        ErrorCode::WindowNotFound,
                        format!("the window at {label} belongs to no running app."),
                    ));
                };
                // A refused window on top: never acted on, never posted to.
                if let Some(why) = self.app_refusal(&app) {
                    return Err(self.refused(why, Some(app_audit(&app))));
                }
                let t = match self.window_by_ref(&WindowRef(top.id).to_string()) {
                    Ok(t) => t,
                    // A floating panel or utility window that accessibility
                    // does not list as a window: never fall through to the
                    // window beneath it.
                    Err(_) if top.layer != 0 => {
                        return Err(err(
                            ErrorCode::WindowNotFound,
                            format!(
                                "{label} is on a floating panel of {} (window level {}), which cannot be targeted by coordinates; use its elements by ref after {TOOL_PREFIX}read {{\"app\":{}}}.",
                                app.name,
                                top.layer,
                                serde_json::to_string(&app.name).unwrap_or_default()
                            ),
                        ));
                    }
                    Err(e) => return Err(e),
                };
                self.check_target(&t)?;
                self.remember(ctx, &t);
                let origin = t
                    .win
                    .frame
                    .map(|r| (r.x, r.y))
                    .unwrap_or((top.bounds.x, top.bounds.y));
                Ok(Aim {
                    local: global_to_window(origin, global),
                    window: Some(top.id),
                    shown: label,
                    frame: (f.id > 0).then_some(f.id),
                    global,
                    t,
                })
            }
            None => {
                // No screenshot yet: window points of the target window.
                let t = self.target_window(ctx, a.window.as_deref(), None)?;
                let now = t.win.frame.ok_or_else(|| {
                    err(
                        ErrorCode::WindowNotFound,
                        format!("{} has no frame.", t.win.label()),
                    )
                })?;
                inside((now.w, now.h), &t.win.label())?;
                Ok(Aim {
                    global: window_to_global((now.x, now.y), (p[0], p[1])),
                    local: (p[0], p[1]),
                    shown: format!("{} in {}", fmt_pt(p), t.win.label()),
                    frame: None,
                    window: t.win.cg,
                    t,
                })
            }
        }
    }

    /// The center of a ref's element, for pointer actions other than a
    /// click (a click with a ref is a press).
    fn aim_ref(&self, ctx: &CallContext, r: &str) -> Res<Aim<B::El>> {
        let res = self.prepare(ctx, r)?;
        let t = res.target.clone();
        let el = res.el.clone();
        let f = self
            .ax(&t.app.key, &t.app.name, move |b, _| {
                b.attr(&el, attr::AXFrame)
            })?
            .map_err(|e| Fail::from(ax_error(e, &t.app.name)))?;
        let Some(AxValue::Rect(f)) = f else {
            return Err(err(
                ErrorCode::NotSettable,
                format!("{} has no frame to point at.", res.label()),
            ));
        };
        let global = (f.x + f.w / 2.0, f.y + f.h / 2.0);
        let origin = t.win.frame.map(|w| (w.x, w.y)).unwrap_or((0.0, 0.0));
        Ok(Aim {
            local: global_to_window(origin, global),
            shown: res.label(),
            frame: None,
            window: t.win.cg,
            global,
            t,
        })
    }

    /// Steps 2 to 4 for every pointer action.
    pub(crate) fn pointer_action(&self, ctx: &CallContext, a: &ComputerArgs) -> Res<Shown> {
        use ComputerAction as A;
        let mods = match &a.modifiers {
            Some(m) => parse_modifiers(m).map_err(|e| err(ErrorCode::InvalidArgs, e))?,
            None => Modifiers::default(),
        };
        let aim = match (&a.element, a.coordinate) {
            (Some(r), None) => self.aim_ref(ctx, r)?,
            (None, Some(c)) => self.aim(ctx, a, c)?,
            _ => {
                return Err(err(
                    ErrorCode::InvalidArgs,
                    "this action needs coordinate [x, y] (in the screenshot's frame) or ref.",
                ));
            }
        };
        let start = if a.action == A::LeftClickDrag {
            let Some(s) = a.start_coordinate else {
                return Err(err(
                    ErrorCode::InvalidArgs,
                    "left_click_drag needs start_coordinate [x, y] where it presses, and coordinate where it lets go.",
                ));
            };
            let from = self.aim(ctx, a, s)?;
            if from.t.app.key != aim.t.app.key || from.window != aim.window {
                return Err(err(
                    ErrorCode::InvalidArgs,
                    "a drag starts and ends in the same window.",
                ));
            }
            // Where the drag presses is hit-tested like its end.
            self.hit_chain(&from)?;
            Some(from.global)
        } else {
            None
        };
        // A click with modifiers (cmd to add to a selection, shift to
        // extend it) needs mouse events: an accessibility press has no
        // modifiers and would replace the selection instead.
        if matches!(a.action, A::LeftClick | A::RightClick) && mods == Modifiers::default() {
            if let Some(done) = self.click_through_ax(ctx, a, &aim)? {
                return Ok(done.into());
            }
        } else {
            // Every pointer action is hit-tested: a view hosted in the
            // window by a refused process gets nothing (DESIGN 11.3).
            self.hit_chain(&aim)?;
        }
        let (events, verb) = match a.action {
            A::LeftClick => (
                click_events(aim.global, MouseButton::Left, 1, mods, aim.window),
                "Clicked",
            ),
            A::RightClick => (
                click_events(aim.global, MouseButton::Right, 1, mods, aim.window),
                "Right-clicked",
            ),
            A::DoubleClick => (
                click_events(aim.global, MouseButton::Left, 2, mods, aim.window),
                "Double-clicked",
            ),
            A::TripleClick => (
                click_events(aim.global, MouseButton::Left, 3, mods, aim.window),
                "Triple-clicked",
            ),
            A::Hover => (
                hover_events(aim.global, mods, aim.window),
                "Moved the pointer to",
            ),
            A::LeftClickDrag => (
                drag_events(start.unwrap_or(aim.global), aim.global, mods, aim.window),
                "Dragged to",
            ),
            A::Scroll => {
                let Some(dir) = a.scroll_direction else {
                    return Err(err(
                        ErrorCode::InvalidArgs,
                        "scroll needs scroll_direction: up, down, left or right.",
                    ));
                };
                let n = a.scroll_amount.unwrap_or(DEFAULT_SCROLL);
                if !(1..=10).contains(&n) {
                    return Err(err(
                        ErrorCode::InvalidArgs,
                        format!("scroll_amount must be 1 to 10, not {n}."),
                    ));
                }
                (
                    scroll_events(aim.global, dir, n, mods, aim.window),
                    "Scrolled",
                )
            }
            _ => unreachable!("pointer_action is only called for pointer actions"),
        };
        self.post_pointer(ctx, a, &aim, events, verb)
    }

    /// Step 2 for a click: the element under the point, pressed through
    /// accessibility when it has an action for this click. `None` when the
    /// click needs mouse events instead.
    fn click_through_ax(
        &self,
        ctx: &CallContext,
        a: &ComputerArgs,
        aim: &Aim<B::El>,
    ) -> Res<Option<Done>> {
        let t = &aim.t;
        let Some(chain) = self.hit_chain(aim)? else {
            return Ok(None);
        };
        if !chain.contains(&t.win.el) {
            return Ok(None);
        }
        self.press_in_chain(ctx, a, aim, &chain)
    }

    /// The element at the aim's point and its ancestors up to the window
    /// (`None` when nothing is there). A hit hosted by a refused process is
    /// `refused_app` (DESIGN 8.1 step 2, 11.3), for every pointer action.
    fn hit_chain(&self, aim: &Aim<B::El>) -> Res<Option<Vec<B::El>>> {
        let t = &aim.t;
        let app_el = self.backend.app_element(t.app.key.pid);
        let win = t.win.el.clone();
        let (x, y) = aim.local;
        // The element at the point, and its ancestors up to the window.
        let chain = self
            .ax(&t.app.key, &t.app.name, move |b, _| {
                let Some(hit) = b.element_at_in(&app_el, &win, x, y)? else {
                    return Ok(None);
                };
                let mut chain = vec![hit.clone()];
                let mut cur = hit;
                for _ in 0..12 {
                    match b.attr(&cur, attr::AXParent) {
                        Ok(Some(AxValue::El(p))) => {
                            chain.push(p.clone());
                            if p == win {
                                break;
                            }
                            cur = p;
                        }
                        _ => break,
                    }
                }
                Ok::<_, fm_ax_api::AxErr>(Some(chain))
            })?
            .map_err(|e| Fail::from(ax_error(e, &t.app.name)).with_target(Some(t.audit())))?;
        let Some(chain) = chain else {
            return Ok(None);
        };
        // A hit hosted by another process is that process's: refused
        // processes are never pressed or posted to (DESIGN 11.3).
        self.check_owner(t, &chain[0])?;
        Ok(Some(chain))
    }

    /// The deepest element of `chain` that a press can stand in for this
    /// click, pressed as `mac_press` would.
    fn press_in_chain(
        &self,
        ctx: &CallContext,
        a: &ComputerArgs,
        aim: &Aim<B::El>,
        chain: &[B::El],
    ) -> Res<Option<Done>> {
        let t = &aim.t;
        let snap = self
            .snap(t)
            .map_err(|e| Fail::from(e).with_target(Some(t.audit())))?;
        let Some(root) = &snap.root else {
            return Ok(None);
        };
        let right = a.action == ComputerAction::RightClick;
        let mut pick = None;
        for el in chain {
            if *el == t.win.el {
                break;
            }
            let mut found = None;
            root.visit(&mut |n, _| {
                if found.is_none() && &n.el == el {
                    found = Some(n);
                }
            });
            if let Some(n) = found {
                let usable = if right {
                    n.actions.iter().any(|x| x == action::AXShowMenu)
                } else {
                    crate::roles::has_meaningful_action(&n.actions)
                        || n.row.is_some()
                        || crate::roles::is_text_entry(&n.ax_role)
                };
                if usable && n.ax_role != role::AXWindow {
                    pick = Some(n);
                }
                break;
            }
        }
        let Some(n) = pick else {
            return Ok(None);
        };
        let label = self.label_for(ctx, t, n);
        let act = if right {
            PressAction::ShowMenu
        } else {
            PressAction::Press
        };
        let mut done = self.press_like(ctx, &label, act, a.return_mode)?;
        done.text.push_str(&format!(
            "\nNote: {} is {} [{label}]; it was pressed through accessibility, as {TOOL_PREFIX}press {{\"ref\":\"{label}\"}} does.",
            aim.shown,
            n.label()
        ));
        Ok(Some(done))
    }

    /// Steps 3 and 4: post, compare, and answer.
    fn post_pointer(
        &self,
        ctx: &CallContext,
        a: &ComputerArgs,
        aim: &Aim<B::El>,
        events: Vec<MouseEvent>,
        verb: &str,
    ) -> Res<Shown> {
        let t = &aim.t;
        let audit_t = t.audit();
        let audit = AuditFacts {
            target: Some(audit_t.clone()),
            route: Some("pid-mouse".into()),
            ..AuditFacts::default()
        };
        if !self.platform.can_post_mouse() {
            return self.background_failed(
                ctx,
                a,
                aim,
                &events,
                verb,
                format!(
                    "{} cannot get mouse events in the background on this system.",
                    t.app.name
                ),
                audit,
            );
        }
        let before = self.before(t, &audit_t)?;
        let multi = matches!(
            a.action,
            ComputerAction::DoubleClick | ComputerAction::TripleClick
        );
        let sel_before = if multi {
            self.focused_selection(t)
        } else {
            None
        };
        let front = self.platform.frontmost_pid();
        let posted_at = self.clock.now();
        let posted = self.platform.post_mouse(t.app.key.pid, &events);
        self.own_posts_since(posted_at);
        if let Err(e) = posted {
            self.keys_failed(&ctx.session, &t.app.key);
            return self.background_failed(
                ctx,
                a,
                aim,
                &events,
                verb,
                format!(
                    "the mouse events could not be posted to {}: {e}.",
                    t.app.name
                ),
                audit,
            );
        }
        let effect = self.effect(t, &before);
        let hover = a.action == ComputerAction::Hover;
        let quiet = effect.changes.is_empty() && !effect.read_failed && !effect.partial;
        let verdict = if quiet && !hover {
            let sel_after = if multi {
                self.focused_selection(t)
            } else {
                None
            };
            if a.action == ComputerAction::Scroll {
                // A view already at its end does not move: that is no
                // sign that the background failed.
                Verdict::NoChange {
                    within: std::time::Duration::from_millis(1500),
                    next_step: format!(
                        "Nothing moved; the view may already be at its end. Scroll the other way, or call {TOOL_PREFIX}read or take a screenshot to check"
                    ),
                }
            } else if multi && sel_after.is_some() && sel_after != sel_before {
                // A double or triple click that only selected text.
                Verdict::Verified {
                    evidence: "the text selection changed".into(),
                }
            } else {
                // Step 4: the background did not reach it.
                self.keys_failed(&ctx.session, &t.app.key);
                return self.background_failed(
                    ctx,
                    a,
                    aim,
                    &events,
                    verb,
                    format!(
                        "mouse events posted to {} at {} changed nothing within 1.5 s; the app may ignore clicks while in the background.",
                        t.app.name, aim.shown
                    ),
                    audit,
                );
            }
        } else {
            Self::verdict_of(
                &effect,
                &localize("Call mac_read or take a screenshot to check before repeating"),
            )
        };
        let (notes, activation) = self.notes(ctx, &t.app, front);
        let done = format!(
            "{verb} {} in {} by mouse events posted to the app (the real cursor did not move)",
            aim.shown,
            t.where_()
        );
        let (text, lines) = self.report(
            ctx,
            t,
            done,
            &effect.changes,
            verdict.clone(),
            notes,
            None,
            a.return_mode.unwrap_or_default(),
        );
        Ok(Shown::from(Done {
            text,
            audit: AuditFacts {
                verdict: Some(verdict.code()),
                changes: lines,
                activation,
                ..audit
            },
        }))
    }

    /// `needs_takeover`, with the exact retry line while take-over is on
    /// (else saying it is off in settings, with no retry line); when the
    /// call asked for take-over, the take-over route.
    #[allow(clippy::too_many_arguments)]
    fn background_failed(
        &self,
        ctx: &CallContext,
        a: &ComputerArgs,
        aim: &Aim<B::El>,
        events: &[MouseEvent],
        verb: &str,
        why: String,
        audit: AuditFacts,
    ) -> Res<Shown> {
        if a.takeover == Some(true) {
            return self.coordinate_takeover(ctx, a, aim, events, verb);
        }
        let mut e = ToolError::new(ErrorCode::NeedsTakeover, why);
        if self.takeover_available() {
            let mut retry = a.clone();
            retry.takeover = Some(true);
            if retry.screenshot_id.is_none()
                && let Some(id) = aim.frame
            {
                retry.screenshot_id = Some(format!("s{id}"));
            }
            let line = format!(
                "{TOOL_PREFIX}computer {}",
                serde_json::to_string(&retry).unwrap_or_default()
            );
            e = e.with_details(format!("Retry with take-over: {line}"));
        } else if self.refusals.takeover_gate() == fm_proto::approval::TakeoverGate::Never {
            e.message.push_str(&format!(
                " Take-over (the real mouse and keyboard) is off in {PRODUCT}'s settings."
            ));
        }
        let mut f = Fail::from(e);
        *f.audit = AuditFacts {
            verdict: Some(
                Verdict::NoChange {
                    within: std::time::Duration::from_millis(1500),
                    next_step: String::new(),
                }
                .code(),
            ),
            ..audit
        };
        Err(f)
    }

    /// The app's focused element and its text selection, which a double or
    /// triple click changes without anything else to see. `None` when
    /// nothing has focus or it has no selection; a password field is never
    /// read (DESIGN 11.4).
    fn focused_selection(&self, t: &Target<B::El>) -> Option<(B::El, (i64, i64))> {
        let pid = t.app.key.pid;
        self.ax(&t.app.key, &t.app.name, move |b, _| {
            let Ok(Some(AxValue::El(f))) = b.attr(&b.app_element(pid), attr::AXFocusedUIElement)
            else {
                return None;
            };
            let v = b
                .attrs(&f, &[attr::AXSubrole, attr::AXSelectedTextRange])
                .ok()?;
            let sub = v.first().cloned().flatten();
            if sub.as_ref().and_then(|s| s.as_str())
                == Some(fm_ax_api::names::subrole::AXSecureTextField)
            {
                return None;
            }
            match v.get(1).cloned().flatten() {
                Some(AxValue::Range(l, n)) => Some((f, (l, n))),
                _ => None,
            }
        })
        .ok()
        .flatten()
    }

    /// Take-over for a coordinate action (DESIGN 8.2): the same events
    /// through the real mouse and the global event stream, under the lease,
    /// after the target app is in front and its window is the one on top at
    /// the point. The window is compared before and after, as for any
    /// action.
    pub(crate) fn coordinate_takeover(
        &self,
        ctx: &CallContext,
        a: &ComputerArgs,
        aim: &Aim<B::El>,
        events: &[MouseEvent],
        verb: &str,
    ) -> Res<Shown> {
        let t = &aim.t;
        let audit_t = t.audit();
        let audit = crate::takeover::takeover_audit(&audit_t, "takeover-mouse");
        let what = format!("{} {} in {}", present(verb), aim.shown, t.where_());
        // The real cursor goes to the first point, then the events follow
        // (a hover is the move alone).
        let mut evs: Vec<GlobalEvent> = Vec::new();
        if let Some(first) = events.first()
            && first.kind != MouseKind::Moved
        {
            let mut mv = MouseEvent::at(MouseKind::Moved, first.x, first.y);
            mv.mods = first.mods;
            evs.push(GlobalEvent::Mouse(mv));
        }
        evs.extend(
            events
                .iter()
                .map(|e| GlobalEvent::Mouse(MouseEvent { window: None, ..*e })),
        );
        // Every point the real mouse presses, drags through or lets go at
        // must be on the target's window when the events go out (a drag
        // presses at its start point, not only at `aim.global`).
        let mut points: Vec<Point> = Vec::new();
        for ev in &evs {
            if let GlobalEvent::Mouse(m) = ev
                && !points
                    .iter()
                    .any(|p| (p.0 - m.x).abs() < 0.5 && (p.1 - m.y).abs() < 0.5)
            {
                points.push((m.x, m.y));
            }
        }
        let took = self.take_over(ctx, &t.app, &what, &audit, false, |inp| {
            // Bringing the app forward does not raise every window it has
            // (live, macOS 27.2): raise the target window, then give the
            // window server a moment to reorder before the covering check.
            // Activation brings only the app's main window forward (macOS
            // 14 and later ignore "all windows"), so the window is made the
            // app's main window and raised, then the app is activated again.
            let raise = |activate: bool| {
                let w = t.win.el.clone();
                let _ = self.ax(&t.app.key, &t.app.name, move |b, _| {
                    let _ = b.set_attr(&w, attr::AXMain, AxValue::Bool(true));
                    b.perform(&w, action::AXRaise)
                });
                if activate {
                    let _ = self.platform.activate(t.app.key.pid);
                }
            };
            raise(false);
            let mut tries = 0;
            while let Err(e) = self.on_top(&t.app, aim.global, &aim.shown, &audit) {
                if tries >= RAISE_TRIES {
                    return Err(e);
                }
                tries += 1;
                self.clock.sleep(RAISE_SETTLE);
                // A raise right after the app came forward can be lost:
                // ask again, and activate the app with the window now main.
                raise(true);
            }
            for p in &points {
                let at = format!("({:.0}, {:.0})", p.0, p.1);
                self.on_top(&t.app, *p, &at, &audit)?;
            }
            let before = self.before(t, &audit_t)?;
            inp.post_all(evs)?;
            Ok(self.effect(t, &before))
        })?;
        let effect = took.value;
        let verdict = Self::verdict_of(
            &effect,
            &localize("Call mac_read or take a screenshot to check before repeating"),
        );
        let done = format!(
            "{verb} {} in {} with the real mouse (take-over)",
            aim.shown,
            t.where_()
        );
        let (text, lines) = self.report(
            ctx,
            t,
            done,
            &effect.changes,
            verdict.clone(),
            took.notes,
            None,
            a.return_mode.unwrap_or_default(),
        );
        Ok(Shown::from(Done {
            text,
            audit: AuditFacts {
                verdict: Some(verdict.code()),
                changes: lines,
                ..audit
            },
        }))
    }
}
