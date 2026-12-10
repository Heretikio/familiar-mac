//! `mac_computer` (DESIGN 6.2): every action of the browser's `computer`
//! tool, on Mac windows and displays.
//!
//! - `screenshot` and `zoom`: [`crate::screenshot`].
//! - `left_click` and `right_click` with a `ref`: the same route as
//!   `mac_press` (`press` and `show_menu`), so a model used to sending
//!   `computer` with a ref cannot pick the wrong tool.
//! - Every pointer action with a `coordinate` (and the other pointer actions
//!   with a ref, at the element's center): the delivery ladder of DESIGN 8.1
//!   in [`crate::coord`].
//! - `type` and `key`: the `mac_type` and `mac_key` paths, unchanged.
//! - `wait`: on the Clock, at most 10 s, cancellable.

use std::time::Duration;

use fm_ax_api::input::Modifiers;
use fm_ax_api::mouse::{MouseButton, MouseEvent, MouseKind};
use fm_ax_api::{AxBackend, Clock, Platform};
use fm_proto::errors::ErrorCode;
use fm_proto::handler::{AuditFacts, CallContext};
use fm_proto::os::TOOL_PREFIX;
use fm_proto::results::ImageBlock;
use fm_proto::tools::{
    ComputerAction, ComputerArgs, KeyArgs, PressAction, ScrollDirection, TypeArgs,
};

use crate::{Done, Engine, Res, err};

/// A `mac_computer` result: the text and audit, plus images.
pub(crate) struct Shown {
    pub done: Done,
    pub images: Vec<ImageBlock>,
}

impl From<Done> for Shown {
    fn from(done: Done) -> Shown {
        Shown {
            done,
            images: Vec::new(),
        }
    }
}

/// The longest `wait`.
pub(crate) const MAX_WAIT: Duration = Duration::from_secs(10);

/// Wheel notches a scroll turns when `scroll_amount` is left out.
pub(crate) const DEFAULT_SCROLL: u32 = 3;

/// `"cmd+shift"` as modifier flags. Accepts the names `mac_key` accepts
/// and the browser tool's (`meta`, `alt`, `win`).
pub(crate) fn parse_modifiers(s: &str) -> Result<Modifiers, String> {
    let mut m = Modifiers::default();
    for part in s.split(['+', ' ', ',']).filter(|p| !p.trim().is_empty()) {
        match part.trim().to_ascii_lowercase().as_str() {
            "cmd" | "command" | "meta" | "win" | "windows" | "super" => m.cmd = true,
            "ctrl" | "control" => m.ctrl = true,
            "opt" | "option" | "alt" => m.opt = true,
            "shift" => m.shift = true,
            "fn" => m.fn_key = true,
            other => {
                return Err(format!(
                    "unknown modifier {other:?} in {s:?}: use cmd, ctrl, opt, shift or fn, joined with +."
                ));
            }
        }
    }
    Ok(m)
}

/// A click of `clicks` (1 to 3) at a global point: down and up for each
/// click, each pair carrying its click count, so the app sees a double or
/// triple click.
pub(crate) fn click_events(
    p: (f64, f64),
    button: MouseButton,
    clicks: u32,
    mods: Modifiers,
    window: Option<u32>,
) -> Vec<MouseEvent> {
    let mut out = Vec::new();
    for n in 1..=clicks.max(1) {
        for kind in [MouseKind::Down, MouseKind::Up] {
            out.push(MouseEvent {
                kind,
                button,
                clicks: n,
                mods,
                window,
                ..MouseEvent::at(kind, p.0, p.1)
            });
        }
    }
    out
}

/// The pointer resting at a global point.
pub(crate) fn hover_events(p: (f64, f64), mods: Modifiers, window: Option<u32>) -> Vec<MouseEvent> {
    vec![MouseEvent {
        mods,
        window,
        ..MouseEvent::at(MouseKind::Moved, p.0, p.1)
    }]
}

/// A drag from `from` to `to` (global points): down, dragged through the
/// midpoint and to the end, up.
pub(crate) fn drag_events(
    from: (f64, f64),
    to: (f64, f64),
    mods: Modifiers,
    window: Option<u32>,
) -> Vec<MouseEvent> {
    let mid = ((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0);
    let ev = |kind, p: (f64, f64), clicks| MouseEvent {
        clicks,
        mods,
        window,
        ..MouseEvent::at(kind, p.0, p.1)
    };
    vec![
        ev(MouseKind::Down, from, 1),
        ev(MouseKind::Dragged, mid, 0),
        ev(MouseKind::Dragged, to, 0),
        ev(MouseKind::Up, to, 1),
    ]
}

/// A scroll at a global point: the pointer moves there, then one wheel
/// event per notch (positive lines scroll up or left).
pub(crate) fn scroll_events(
    p: (f64, f64),
    dir: ScrollDirection,
    notches: u32,
    mods: Modifiers,
    window: Option<u32>,
) -> Vec<MouseEvent> {
    let wheel = match dir {
        ScrollDirection::Up => (1, 0),
        ScrollDirection::Down => (-1, 0),
        ScrollDirection::Left => (0, 1),
        ScrollDirection::Right => (0, -1),
    };
    let mut out = hover_events(p, mods, window);
    for _ in 0..notches.max(1) {
        out.push(MouseEvent {
            wheel,
            mods,
            window,
            ..MouseEvent::at(MouseKind::Scroll, p.0, p.1)
        });
    }
    out
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    pub(crate) fn mac_computer(&self, ctx: &CallContext, a: &ComputerArgs) -> Res<Shown> {
        use ComputerAction as A;
        if a.element.is_some() && a.coordinate.is_some() {
            return Err(err(
                ErrorCode::InvalidArgs,
                "give ref or coordinate, not both.",
            ));
        }
        if a.window.is_some() && a.display.is_some() {
            return Err(err(
                ErrorCode::InvalidArgs,
                "give window or display, not both.",
            ));
        }
        match a.action {
            A::Screenshot => self.screenshot(ctx, a, false),
            A::Zoom => self.screenshot(ctx, a, true),
            // A click on a ref is a press, unless it holds modifiers: a
            // press has none, so those go as mouse events at the ref's
            // center instead.
            A::LeftClick | A::RightClick
                if a.coordinate.is_none() && a.element.is_some() && a.modifiers.is_none() =>
            {
                let act = if a.action == A::LeftClick {
                    PressAction::Press
                } else {
                    PressAction::ShowMenu
                };
                let r = a.element.as_deref().unwrap_or_default();
                self.press_or_takeover(ctx, r, act, a.return_mode, a.takeover)
                    .map(Shown::from)
            }
            A::LeftClick
            | A::RightClick
            | A::DoubleClick
            | A::TripleClick
            | A::Hover
            | A::LeftClickDrag
            | A::Scroll => self.pointer_action(ctx, a),
            A::Type => self.computer_type(ctx, a).map(Shown::from),
            A::Key => self.computer_key(ctx, a).map(Shown::from),
            A::Wait => self.computer_wait(ctx, a).map(Shown::from),
        }
    }

    /// `type` and `key` act on a window: `window` makes it the session's
    /// window first, so the `mac_type` and `mac_key` paths find it.
    fn computer_window(&self, ctx: &CallContext, a: &ComputerArgs, what: &str) -> Res<()> {
        if a.display.is_some() || a.coordinate.is_some() {
            return Err(err(
                ErrorCode::InvalidArgs,
                format!(
                    "{what} goes to a window's focused element or a ref, not to a display or coordinate; click the field first, or pass ref."
                ),
            ));
        }
        if let (Some(w), None) = (&a.window, &a.element) {
            self.target_window(ctx, Some(w), None)?;
        }
        Ok(())
    }

    fn computer_type(&self, ctx: &CallContext, a: &ComputerArgs) -> Res<Done> {
        let Some(text) = &a.text else {
            return Err(err(
                ErrorCode::InvalidArgs,
                "type needs text: the characters to enter.",
            ));
        };
        self.computer_window(ctx, a, "type")?;
        self.mac_type(
            ctx,
            &TypeArgs {
                text: text.clone(),
                element: a.element.clone(),
                method: None,
                action_summary: a.action_summary.clone(),
                return_mode: a.return_mode,
                takeover: a.takeover,
            },
        )
    }

    fn computer_key(&self, ctx: &CallContext, a: &ComputerArgs) -> Res<Done> {
        let Some(text) = &a.text else {
            return Err(err(
                ErrorCode::InvalidArgs,
                "key needs text: one or more keys, for example cmd+s or Down Down Return.",
            ));
        };
        self.computer_window(ctx, a, "key")?;
        self.mac_key(
            ctx,
            &KeyArgs {
                text: text.clone(),
                app: None,
                ref_: a.element.clone(),
                repeat: a.repeat,
                action_summary: a.action_summary.clone(),
                return_mode: a.return_mode,
                takeover: a.takeover,
            },
        )
    }

    /// `wait`: `duration` seconds on the Clock (at most 10), in steps that
    /// notice a cancel.
    fn computer_wait(&self, ctx: &CallContext, a: &ComputerArgs) -> Res<Done> {
        let Some(secs) = a.duration else {
            return Err(err(
                ErrorCode::InvalidArgs,
                format!(
                    "wait needs duration in seconds (0 to 10); to wait for something to appear, use {TOOL_PREFIX}wait_for."
                ),
            ));
        };
        if !(0.0..=MAX_WAIT.as_secs_f64()).contains(&secs) {
            return Err(err(
                ErrorCode::InvalidArgs,
                format!("duration must be 0 to 10 seconds, not {secs}."),
            ));
        }
        let total = Duration::from_secs_f64(secs);
        let start = self.clock.now();
        let step = Duration::from_millis(100);
        let mut cancelled = false;
        loop {
            let gone = self.clock.now().saturating_duration_since(start);
            if gone >= total {
                break;
            }
            if ctx.cancel.is_cancelled() {
                cancelled = true;
                break;
            }
            self.clock.sleep(step.min(total - gone));
        }
        let waited = self.clock.now().saturating_duration_since(start);
        Ok(Done {
            text: if cancelled {
                format!(
                    "Stopped waiting after {}: the call was cancelled.",
                    fm_proto::results::seconds(waited)
                )
            } else {
                format!("Waited {}.", fm_proto::results::seconds(total))
            },
            audit: AuditFacts {
                route: Some("wait".into()),
                ..AuditFacts::default()
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifiers_parse_both_vocabularies() {
        let m = parse_modifiers("cmd+shift").unwrap();
        assert!(m.cmd && m.shift && !m.opt);
        let m = parse_modifiers("ctrl+alt").unwrap();
        assert!(m.ctrl && m.opt);
        assert!(parse_modifiers("meta").unwrap().cmd);
        assert!(parse_modifiers("hyper").is_err());
        assert!(parse_modifiers("").unwrap().is_empty());
    }

    #[test]
    fn a_double_click_carries_its_counts() {
        let e = click_events(
            (1.0, 2.0),
            MouseButton::Left,
            2,
            Modifiers::default(),
            Some(9),
        );
        let kinds: Vec<(MouseKind, u32)> = e.iter().map(|e| (e.kind, e.clicks)).collect();
        assert_eq!(
            kinds,
            vec![
                (MouseKind::Down, 1),
                (MouseKind::Up, 1),
                (MouseKind::Down, 2),
                (MouseKind::Up, 2)
            ]
        );
        assert!(e.iter().all(|e| e.window == Some(9)));
    }
}
