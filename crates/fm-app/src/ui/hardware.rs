//! Hardware-only buttons (DESIGN 11.5): an approving button acts only on a
//! real mouse click or key press, never on an accessibility press (another
//! AX client could press it without posting any event) and never on an event
//! a process posted.

use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSEventType, NSView};
use objc2_core_graphics::{CGEvent, CGEventField};
use objc2_foundation::NSProcessInfo;

/// The kind of the event that triggered an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerKind {
    Mouse,
    Key,
    /// No event, or one that a person cannot have made directly.
    Other,
}

/// Whether an action came from a person: a mouse or key event whose source
/// pid is 0 (the HID system) and that we did not post ourselves (M1 posts
/// nothing, so `own_post` is always false until M3).
pub fn is_person_event(kind: TriggerKind, source_pid: i64, own_post: bool) -> bool {
    matches!(kind, TriggerKind::Mouse | TriggerKind::Key) && source_pid == 0 && !own_post
}

/// The most seconds between a person's event and the action it triggered.
/// `NSApp.currentEvent` is not cleared after dispatch, so an older event is
/// one that happened before (the click that opened a menu), not the trigger.
pub const MAX_EVENT_AGE_S: f64 = 0.5;

/// What the check knows about the event behind an action.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EventFacts {
    pub kind: TriggerKind,
    pub source_pid: i64,
    pub own_post: bool,
    /// Seconds from the event to now.
    pub age_s: f64,
    /// The event belongs to the window that holds the control.
    pub on_window: bool,
    /// A click lies inside the control (key events: true).
    pub on_control: bool,
}

/// Whether an action came from a person acting on this control just now.
pub fn is_fresh_person_event(f: &EventFacts) -> bool {
    is_person_event(f.kind, f.source_pid, f.own_post)
        && (-0.05..=MAX_EVENT_AGE_S).contains(&f.age_s)
        && f.on_window
        && f.on_control
}

/// Checks `NSApp.currentEvent` for the action of `control` being handled
/// right now: a mouse-up inside it or a key press in its window, from the
/// HID system, within [`MAX_EVENT_AGE_S`].
pub fn current_event_from_person_on(mtm: MainThreadMarker, control: &NSView) -> bool {
    let app = NSApplication::sharedApplication(mtm);
    let Some(ev) = app.currentEvent() else {
        return false;
    };
    let t = ev.r#type();
    let kind = if t == NSEventType::LeftMouseUp {
        TriggerKind::Mouse
    } else if t == NSEventType::KeyDown || t == NSEventType::KeyUp {
        TriggerKind::Key
    } else {
        TriggerKind::Other
    };
    let Some(cg) = ev.CGEvent() else {
        return false;
    };
    let source_pid =
        CGEvent::integer_value_field(Some(&cg), CGEventField::EventSourceUnixProcessID);
    let age_s = NSProcessInfo::processInfo().systemUptime() - ev.timestamp();
    let window = control.window();
    let on_window = match (ev.window(mtm), &window) {
        (Some(a), Some(b)) => std::ptr::eq(&*a, &**b),
        _ => false,
    };
    let on_control = match kind {
        TriggerKind::Mouse => {
            let r = control.convertRect_toView(control.bounds(), None);
            let p = ev.locationInWindow();
            p.x >= r.origin.x
                && p.x <= r.origin.x + r.size.width
                && p.y >= r.origin.y
                && p.y <= r.origin.y + r.size.height
        }
        TriggerKind::Key => true,
        TriggerKind::Other => false,
    };
    is_fresh_person_event(&EventFacts {
        kind,
        source_pid,
        own_post: false,
        age_s,
        on_window,
        on_control,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_hid_mouse_and_key_events_count() {
        assert!(is_person_event(TriggerKind::Mouse, 0, false));
        assert!(is_person_event(TriggerKind::Key, 0, false));
        // Posted by a process (an agent's synthetic click).
        assert!(!is_person_event(TriggerKind::Mouse, 4242, false));
        // Our own post.
        assert!(!is_person_event(TriggerKind::Key, 0, true));
        // An accessibility press arrives with no mouse or key event at all.
        assert!(!is_person_event(TriggerKind::Other, 0, false));
    }

    #[test]
    fn a_stale_or_misplaced_event_does_not_approve() {
        let fresh = EventFacts {
            kind: TriggerKind::Mouse,
            source_pid: 0,
            own_post: false,
            age_s: 0.05,
            on_window: true,
            on_control: true,
        };
        assert!(is_fresh_person_event(&fresh));
        // The person's last click (on the menu line that opened the panel)
        // is still NSApp.currentEvent when an AX press arrives a second later.
        assert!(!is_fresh_person_event(&EventFacts {
            age_s: 1.07,
            ..fresh
        }));
        // A click in another window, or on Keep rather than Apply.
        assert!(!is_fresh_person_event(&EventFacts {
            on_window: false,
            ..fresh
        }));
        assert!(!is_fresh_person_event(&EventFacts {
            on_control: false,
            ..fresh
        }));
        // Posted by a process.
        assert!(!is_fresh_person_event(&EventFacts {
            source_pid: 4242,
            ..fresh
        }));
        // A key press in the panel (Return on the default button) counts.
        assert!(is_fresh_person_event(&EventFacts {
            kind: TriggerKind::Key,
            ..fresh
        }));
    }
}
