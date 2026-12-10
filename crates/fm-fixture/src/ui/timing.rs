//! The timing window: an element that appears 1.5 s after a press, a label
//! that changes on a press, a slow button that blocks the main thread past
//! the 2 s AX timeout, and a button that only works while its window is key
//! (the `needs_takeover` case) (DESIGN 15.2). The Key Log is in the form
//! window: this window is the one the fixture keeps from being key.

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSTextField, NSWindow};
use objc2_foundation::NSString;
use serde_json::json;

use super::{after, button, label, set_id, vstack, window_named, with};

/// Seconds before the late element appears.
pub const LATE_SECS: f64 = 1.5;

#[derive(Default)]
pub struct TimingState {
    pub changes: u32,
    pub late_generation: u64,
}

pub fn build(mtm: MainThreadMarker) -> Retained<NSWindow> {
    let win = super::window(mtm, "Fixture Timing", "timing", 380.0, 320.0);
    let later = button(mtm, "Show Later", "timing.later.open");
    let arrived = button(mtm, "Arrived", "timing.later.button");
    arrived.setHidden(true);
    let change = button(mtm, "Change Label", "timing.change");
    let status = label(mtm, "Waiting");
    set_id(&status, "timing.label");
    let slow = button(mtm, "Slow Button", "timing.slow");
    let key_only = button(mtm, "Key Only", "timing.keyonly");
    with(|s| {
        s.labels.insert("timing.label".into(), status.clone());
    });
    let content = vstack(
        mtm,
        &[
            &label(mtm, "Timing"),
            &later,
            &arrived,
            &change,
            &status,
            &slow,
            &key_only,
        ],
    );
    win.setContentView(Some(&content));
    win
}

fn status_label() -> Option<Retained<NSTextField>> {
    with(|s| s.labels.get("timing.label").cloned())
}

pub fn on_action(id: &str) {
    match id {
        "timing.later.open" => {
            super::log("action", Some(id), None);
            let generation = with(|s| {
                s.timing.late_generation += 1;
                s.timing.late_generation
            });
            if let Some(b) = super::button_named("timing.later.button") {
                b.setHidden(true);
            }
            after(LATE_SECS, move || {
                // Only the latest press shows the element.
                if with(|s| s.timing.late_generation) != generation {
                    return;
                }
                if let Some(b) = super::button_named("timing.later.button") {
                    b.setHidden(false);
                    super::log("appear", Some("timing.later.button"), None);
                }
            });
        }
        "timing.later.button" => super::log("action", Some(id), None),
        "timing.change" => {
            let n = with(|s| {
                s.timing.changes += 1;
                s.timing.changes
            });
            let text = format!("Changed {n}");
            if let Some(l) = status_label() {
                l.setStringValue(&NSString::from_str(&text));
            }
            super::log("action", Some(id), None);
            super::log("label", Some("timing.label"), Some(json!(text)));
        }
        "timing.slow" => {
            let ms = with(|s| s.slow_ms);
            super::log("slow_start", Some(id), Some(json!(ms)));
            std::thread::sleep(std::time::Duration::from_millis(ms));
            super::log("slow_end", Some(id), None);
        }
        "timing.keyonly" => {
            let key = window_named("timing").is_some_and(|w| w.isKeyWindow());
            if key {
                super::log("action", Some(id), None);
            } else {
                super::log("ignored", Some(id), Some(json!("the window is not key")));
            }
        }
        _ => {}
    }
}
