//! One geometry module (DESIGN 9.2): window points, display points, global
//! top-left points and AppKit bottom-left points, and which display holds a
//! point.
//!
//! - Window points: (0, 0) at the window's top-left, y down.
//! - Display points: (0, 0) at that display's top-left, y down.
//! - Global top-left points (what accessibility, CGWindowList and CGEvent
//!   use): (0, 0) at the top-left of the main display, y down; a display
//!   left of or above the main one has negative coordinates.
//! - AppKit points (NSScreen, NSWindow): (0, 0) at the bottom-left of the
//!   main display, y up.
//!
//! Every function is pure and tested on synthetic layouts of two and three
//! displays (`tests/geometry.rs`).

use fm_ax_api::Rect;
use fm_ax_api::capture::Display;

/// A point.
pub type Point = (f64, f64);

/// A window point in global top-left points, for a window whose top-left is
/// at `origin` (global).
pub fn window_to_global(origin: Point, p: Point) -> Point {
    (origin.0 + p.0, origin.1 + p.1)
}

/// A global point in the window frame of a window whose top-left is at
/// `origin` (global).
pub fn global_to_window(origin: Point, p: Point) -> Point {
    (p.0 - origin.0, p.1 - origin.1)
}

/// A display point of `d` in global top-left points.
pub fn display_to_global(d: &Display, p: Point) -> Point {
    (d.frame.x + p.0, d.frame.y + p.1)
}

/// A global point in `d`'s display points.
pub fn global_to_display(d: &Display, p: Point) -> Point {
    (p.0 - d.frame.x, p.1 - d.frame.y)
}

/// The main display (the one marked main, else the one at the origin).
pub fn main_display(displays: &[Display]) -> Option<&Display> {
    displays.iter().find(|d| d.main).or_else(|| {
        displays
            .iter()
            .find(|d| d.frame.x == 0.0 && d.frame.y == 0.0)
    })
}

/// The height AppKit flips around: the main display's.
fn flip_height(displays: &[Display]) -> Option<f64> {
    main_display(displays).map(|m| m.frame.h)
}

/// A global top-left point in AppKit bottom-left points. `None` without a
/// main display.
pub fn global_to_appkit(displays: &[Display], p: Point) -> Option<Point> {
    Some((p.0, flip_height(displays)? - p.1))
}

/// An AppKit bottom-left point in global top-left points.
pub fn appkit_to_global(displays: &[Display], p: Point) -> Option<Point> {
    Some((p.0, flip_height(displays)? - p.1))
}

/// A global top-left rectangle as an AppKit rectangle (its origin is the
/// bottom-left corner).
pub fn rect_global_to_appkit(displays: &[Display], r: Rect) -> Option<Rect> {
    Some(Rect::new(
        r.x,
        flip_height(displays)? - (r.y + r.h),
        r.w,
        r.h,
    ))
}

/// An AppKit rectangle as a global top-left rectangle.
pub fn rect_appkit_to_global(displays: &[Display], r: Rect) -> Option<Rect> {
    Some(Rect::new(
        r.x,
        flip_height(displays)? - (r.y + r.h),
        r.w,
        r.h,
    ))
}

/// The display that holds a global point.
pub fn display_at(displays: &[Display], p: Point) -> Option<&Display> {
    displays.iter().find(|d| d.frame.contains(p.0, p.1))
}

/// The display that holds most of a global rectangle (a window spanning two
/// displays belongs to the one with more of it), else the one holding its
/// center.
pub fn display_of_rect(displays: &[Display], r: Rect) -> Option<&Display> {
    let area = |d: &Display| {
        let x0 = r.x.max(d.frame.x);
        let y0 = r.y.max(d.frame.y);
        let x1 = (r.x + r.w).min(d.frame.x + d.frame.w);
        let y1 = (r.y + r.h).min(d.frame.y + d.frame.h);
        ((x1 - x0).max(0.0)) * ((y1 - y0).max(0.0))
    };
    displays
        .iter()
        .filter(|d| area(d) > 0.0)
        .max_by(|a, b| area(a).total_cmp(&area(b)))
        .or_else(|| display_at(displays, (r.x + r.w / 2.0, r.y + r.h / 2.0)))
}

/// `display:<id>` for agents.
pub fn display_ref(d: &Display) -> String {
    format!("display:{}", d.id)
}

/// The display a `display` argument names: `main`, `display:<id>` or a
/// bare id. `Err` holds the ids there are, for the message.
pub fn parse_display<'a>(displays: &'a [Display], spec: &str) -> Result<&'a Display, String> {
    let s = spec.trim();
    let list = || {
        let ids: Vec<String> = displays.iter().map(display_ref).collect();
        if ids.is_empty() {
            "no display is known".to_string()
        } else {
            format!("the displays are main, {}", ids.join(", "))
        }
    };
    if s.eq_ignore_ascii_case("main") {
        return main_display(displays).ok_or_else(list);
    }
    let digits = s
        .strip_prefix("display:")
        .or_else(|| s.strip_prefix("display"))
        .unwrap_or(s)
        .trim();
    match digits.parse::<u32>() {
        Ok(id) => displays.iter().find(|d| d.id == id).ok_or_else(list),
        Err(_) => Err(list()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_point_round_trips() {
        let o = (612.0, 140.0);
        let g = window_to_global(o, (10.5, 20.0));
        assert_eq!(g, (622.5, 160.0));
        assert_eq!(global_to_window(o, g), (10.5, 20.0));
    }
}
