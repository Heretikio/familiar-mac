//! The canvas window (DESIGN 15.2, M3): a view that draws shapes and shows
//! nothing to accessibility, the case only screenshots and coordinates
//! reach. It logs what reaches it in window points ((0, 0) at the window's
//! top-left, title bar included, the frame `mac_computer` screenshots
//! state), so a live test can check that a coordinate landed where it was
//! sent:
//!
//! - `click` `{"x", "y", "button", "clicks"}` on every press (a double
//!   click logs clicks 1 then 2);
//! - `drag` `{"from": [x, y], "to": [x, y]}` when the button comes up more
//!   than 2 points from where it went down;
//! - `scroll` `{"x", "y", "dy", "dx"}` per wheel event (lines; positive is
//!   up or left).

use std::cell::Cell;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSBezierPath, NSColor, NSEvent, NSView, NSWindow};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use serde_json::json;

/// How far the pointer must travel with the button down to count as a drag.
pub const DRAG_MIN: f64 = 2.0;

thread_local! {
    /// Where the left button went down, in window points.
    static DOWN: Cell<Option<(f64, f64)>> = const { Cell::new(None) };
}

/// An event's position in window points, top-left origin.
fn window_point(view: &NSView, event: &NSEvent) -> (f64, f64) {
    let p = event.locationInWindow();
    let h = view.window().map(|w| w.frame().size.height).unwrap_or(0.0);
    (p.x, h - p.y)
}

fn round(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// A press at `x`, `y` (window points).
pub fn clicked(x: f64, y: f64, button: &str, clicks: i64) {
    super::log(
        "click",
        Some("canvas"),
        Some(json!({"x": round(x), "y": round(y), "button": button, "clicks": clicks})),
    );
}

/// The left button went down at `x`, `y`.
pub fn pressed(x: f64, y: f64, clicks: i64) {
    DOWN.with(|d| d.set(Some((x, y))));
    clicked(x, y, "left", clicks);
}

/// The left button came up at `x`, `y`: a drag when it moved.
pub fn released(x: f64, y: f64) {
    if let Some((fx, fy)) = DOWN.with(|d| d.take())
        && ((x - fx).powi(2) + (y - fy).powi(2)).sqrt() > DRAG_MIN
    {
        super::log(
            "drag",
            Some("canvas"),
            Some(json!({"from": [round(fx), round(fy)], "to": [round(x), round(y)]})),
        );
    }
}

/// A wheel turn at `x`, `y` by `dy` and `dx` lines.
pub fn scrolled(x: f64, y: f64, dy: f64, dx: f64) {
    super::log(
        "scroll",
        Some("canvas"),
        Some(json!({"x": round(x), "y": round(y), "dy": round(dy), "dx": round(dx)})),
    );
}

/// Draws a few shapes (in the view's flipped coordinates).
fn draw(bounds: NSRect) {
    NSColor::whiteColor().setFill();
    NSBezierPath::fillRect(bounds);
    NSColor::systemBlueColor().setFill();
    NSBezierPath::fillRect(NSRect::new(
        NSPoint::new(30.0, 30.0),
        NSSize::new(100.0, 60.0),
    ));
    NSColor::systemOrangeColor().setFill();
    NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
        NSPoint::new(170.0, 120.0),
        NSSize::new(90.0, 90.0),
    ))
    .fill();
}

define_class!(
    /// The canvas view: draws, logs pointer input, exposes nothing to
    /// accessibility.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "FMFixturePixelCanvas"]
    pub struct PixelCanvas;

    impl PixelCanvas {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _e: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            draw(self.bounds());
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let (x, y) = window_point(self, event);
            pressed(x, y, event.clickCount() as i64);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let (x, y) = window_point(self, event);
            released(x, y);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            let (x, y) = window_point(self, event);
            clicked(x, y, "right", event.clickCount() as i64);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let (x, y) = window_point(self, event);
            scrolled(x, y, event.scrollingDeltaY(), event.scrollingDeltaX());
        }

        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            false
        }

        #[unsafe(method_id(accessibilityChildren))]
        fn accessibility_children(&self) -> Option<Retained<AnyObject>> {
            None
        }
    }
);

impl PixelCanvas {
    pub fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<PixelCanvas> {
        unsafe { msg_send![PixelCanvas::alloc(mtm), initWithFrame: frame] }
    }
}

pub fn build(mtm: MainThreadMarker) -> Retained<NSWindow> {
    let win = super::window(mtm, "Fixture Canvas", "canvas", 320.0, 260.0);
    let canvas = PixelCanvas::new(
        mtm,
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(320.0, 260.0)),
    );
    win.setContentView(Some(&canvas));
    win
}
