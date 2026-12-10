//! Mouse events posted to one process (DESIGN 8.1 ladder step 3):
//! `CGEventCreateMouseEvent` (and scroll wheel events) from a private event
//! source, delivered with `CGEventPostToPid`. Never `CGEventPost`: the
//! global HID stream moves the real cursor, which is take-over (DESIGN 8.2).
//!
//! Each event carries its own flags (the user's real modifiers never mix
//! in), its click count, and the public window-under-pointer fields, so the
//! app routes it to the window the agent meant although the real cursor is
//! elsewhere. A button that went down is always released, also when a later
//! event cannot be created.

use std::time::Duration;

use fm_ax_api::Pid;
use fm_ax_api::input::Modifiers;
use fm_ax_api::mouse::{MouseButton, MouseEvent, MouseKind};
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventType,
    CGMouseButton, CGScrollEventUnit,
};

/// A short gap between events, so the target sees them in order and a
/// double click's two clicks stay within the double-click interval.
const GAP: Duration = Duration::from_millis(8);

fn flags(m: Modifiers) -> CGEventFlags {
    let mut f = CGEventFlags::empty();
    if m.cmd {
        f |= CGEventFlags::MaskCommand;
    }
    if m.ctrl {
        f |= CGEventFlags::MaskControl;
    }
    if m.opt {
        f |= CGEventFlags::MaskAlternate;
    }
    if m.shift {
        f |= CGEventFlags::MaskShift;
    }
    if m.fn_key {
        f |= CGEventFlags::MaskSecondaryFn;
    }
    f
}

fn event_type(kind: MouseKind, button: MouseButton) -> CGEventType {
    match (kind, button) {
        (MouseKind::Down, MouseButton::Left) => CGEventType::LeftMouseDown,
        (MouseKind::Up, MouseButton::Left) => CGEventType::LeftMouseUp,
        (MouseKind::Down, MouseButton::Right) => CGEventType::RightMouseDown,
        (MouseKind::Up, MouseButton::Right) => CGEventType::RightMouseUp,
        (MouseKind::Dragged, MouseButton::Left) => CGEventType::LeftMouseDragged,
        (MouseKind::Dragged, MouseButton::Right) => CGEventType::RightMouseDragged,
        (MouseKind::Moved, _) => CGEventType::MouseMoved,
        (MouseKind::Scroll, _) => CGEventType::ScrollWheel,
    }
}

fn cg_button(b: MouseButton) -> CGMouseButton {
    match b {
        MouseButton::Left => CGMouseButton::Left,
        MouseButton::Right => CGMouseButton::Right,
    }
}

/// One CGEvent for `e`, not yet posted.
pub(crate) fn make(src: &CGEventSource, e: &MouseEvent) -> Result<CFRetained<CGEvent>, String> {
    let at = CGPoint { x: e.x, y: e.y };
    let ev = if e.kind == MouseKind::Scroll {
        let ev = CGEvent::new_scroll_wheel_event2(
            Some(src),
            CGScrollEventUnit::Line,
            2,
            e.wheel.0,
            e.wheel.1,
            0,
        )
        .ok_or_else(|| "could not create a scroll event".to_string())?;
        CGEvent::set_location(Some(&ev), at);
        ev
    } else {
        CGEvent::new_mouse_event(
            Some(src),
            event_type(e.kind, e.button),
            at,
            cg_button(e.button),
        )
        .ok_or_else(|| "could not create a mouse event".to_string())?
    };
    CGEvent::set_flags(Some(&ev), flags(e.mods));
    if matches!(e.kind, MouseKind::Down | MouseKind::Up) {
        CGEvent::set_integer_value_field(
            Some(&ev),
            CGEventField::MouseEventClickState,
            e.clicks.max(1) as i64,
        );
    }
    if let Some(w) = e.window {
        for field in [
            CGEventField::MouseEventWindowUnderMousePointer,
            CGEventField::MouseEventWindowUnderMousePointerThatCanHandleThisEvent,
        ] {
            CGEvent::set_integer_value_field(Some(&ev), field, w as i64);
        }
    }
    Ok(ev)
}

/// Posts `events` to `pid` only. A button that went down is released at
/// the last place it was sent to, even when a later event fails.
pub(crate) fn post_mouse(pid: Pid, events: &[MouseEvent]) -> Result<(), String> {
    if pid <= 0 {
        return Err(format!("{pid} is not a process id"));
    }
    let src = CGEventSource::new(CGEventSourceStateID::Private)
        .ok_or_else(|| "could not create an event source".to_string())?;
    let post = |ev: &CGEvent| {
        CGEvent::post_to_pid(pid, Some(ev));
        std::thread::sleep(GAP);
    };
    let mut held: Vec<MouseEvent> = Vec::new();
    let mut result = Ok(());
    for e in events {
        match make(&src, e) {
            Ok(ev) => {
                post(&ev);
                match e.kind {
                    MouseKind::Down => held.push(*e),
                    MouseKind::Up => held.retain(|h| h.button != e.button),
                    MouseKind::Dragged => {
                        for h in held.iter_mut().filter(|h| h.button == e.button) {
                            h.x = e.x;
                            h.y = e.y;
                        }
                    }
                    _ => {}
                }
            }
            Err(err) => {
                result = Err(err);
                break;
            }
        }
    }
    for h in held {
        let up = MouseEvent {
            kind: MouseKind::Up,
            ..h
        };
        if let Ok(ev) = make(&src, &up) {
            post(&ev);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    // Creating events posts nothing and needs no permission; nothing here
    // posts (DESIGN 19.8: no test clicks).

    #[test]
    fn events_carry_their_fields() {
        let src = CGEventSource::new(CGEventSourceStateID::Private).unwrap();
        let e = MouseEvent {
            kind: MouseKind::Down,
            button: MouseButton::Right,
            x: 10.0,
            y: 20.0,
            clicks: 2,
            mods: Modifiers {
                cmd: true,
                ..Modifiers::default()
            },
            window: Some(4821),
            wheel: (0, 0),
        };
        let ev = make(&src, &e).unwrap();
        assert_eq!(
            CGEvent::integer_value_field(Some(&ev), CGEventField::MouseEventClickState),
            2
        );
        assert_eq!(
            CGEvent::integer_value_field(
                Some(&ev),
                CGEventField::MouseEventWindowUnderMousePointer
            ),
            4821
        );
        assert!(CGEvent::flags(Some(&ev)).contains(CGEventFlags::MaskCommand));
        assert_eq!(CGEvent::r#type(Some(&ev)), CGEventType::RightMouseDown);
        let p = CGEvent::location(Some(&ev));
        assert_eq!((p.x, p.y), (10.0, 20.0));
        let s = make(
            &src,
            &MouseEvent {
                wheel: (-1, 0),
                ..MouseEvent::at(MouseKind::Scroll, 5.0, 6.0)
            },
        )
        .unwrap();
        assert_eq!(CGEvent::r#type(Some(&s)), CGEventType::ScrollWheel);
        assert_eq!(
            CGEvent::integer_value_field(Some(&s), CGEventField::ScrollWheelEventDeltaAxis1),
            -1
        );
    }

    #[test]
    fn a_bad_pid_posts_nothing() {
        assert!(post_mouse(0, &[MouseEvent::at(MouseKind::Moved, 1.0, 1.0)]).is_err());
    }
}
