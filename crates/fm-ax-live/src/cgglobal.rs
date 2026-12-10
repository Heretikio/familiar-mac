//! Take-over input (DESIGN 8.2, M3): one event at a time to the global HID
//! event stream, `CGEventPost` at the HID tap. A mouse event moves the real
//! cursor; a key goes to the frontmost app. Only the engine's take-over path
//! calls this, under its lease, after the gate, the guards and the
//! indicator; it posts one event per call so the engine can check the
//! user-active guard and the stop key between events and record what is
//! down (the engine brings every key and button up on every exit path).
//!
//! Events come from a private event source with their flags set on each
//! event, as the pid-targeted routes do. Whether such posts reset the HID
//! idle counter is the open live check (provisional 11).

use std::time::Duration;

use fm_ax_api::global::GlobalEvent;
use fm_ax_api::mouse::MouseEvent;
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventSource, CGEventSourceStateID, CGEventTapLocation};

/// Between a text event's down and up.
const TEXT_GAP: Duration = Duration::from_millis(2);

/// Posts one event to the global stream.
pub(crate) fn post_global(ev: &GlobalEvent) -> Result<(), String> {
    let src = CGEventSource::new(CGEventSourceStateID::Private)
        .ok_or_else(|| "could not create an event source".to_string())?;
    let post = |ev: &CGEvent| CGEvent::post(CGEventTapLocation::HIDEventTap, Some(ev));
    match ev {
        GlobalEvent::Mouse(m) => {
            // The HID position decides where it lands: no window fields.
            let ev = crate::cgmouse::make(&src, &MouseEvent { window: None, ..*m })?;
            post(&ev);
        }
        GlobalEvent::Key { code, down, mods } => {
            let ev = crate::cgevent::key_event(&src, *code, *down, *mods)?;
            post(&ev);
        }
        GlobalEvent::Text(t) => {
            for piece in crate::cgevent::chunks(t) {
                let d = crate::cgevent::text_event(&src, &piece, true)?;
                let u = crate::cgevent::text_event(&src, &piece, false)?;
                post(&d);
                std::thread::sleep(TEXT_GAP);
                post(&u);
            }
        }
    }
    Ok(())
}

/// Puts the real cursor at a global point without a mouse event.
pub(crate) fn warp(x: f64, y: f64) -> Result<(), String> {
    let e = objc2_core_graphics::CGWarpMouseCursorPosition(CGPoint { x, y });
    if e == objc2_core_graphics::CGError::Success {
        Ok(())
    } else {
        Err(format!("CGWarpMouseCursorPosition failed ({})", e.0))
    }
}
