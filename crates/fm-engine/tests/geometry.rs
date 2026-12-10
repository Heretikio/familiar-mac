//! The geometry module (DESIGN 9.2) on synthetic layouts: window points,
//! display points, global top-left points (negative left of or above main)
//! and AppKit bottom-left points.

use fm_ax_api::Rect;
use fm_ax_api::capture::Display;
use fm_engine::geometry::*;

fn d(id: u32, x: f64, y: f64, w: f64, h: f64, main: bool) -> Display {
    Display {
        id,
        frame: Rect::new(x, y, w, h),
        scale: if main { 2.0 } else { 1.0 },
        main,
    }
}

/// Main 1512x982; a 1920x1080 display to its left, lower edges aligned.
fn two() -> Vec<Display> {
    vec![
        d(1, 0.0, 0.0, 1512.0, 982.0, true),
        d(2, -1920.0, -98.0, 1920.0, 1080.0, false),
    ]
}

/// Main 2560x1440; one above it, one to its right and lower.
fn three() -> Vec<Display> {
    vec![
        d(5, 2560.0, 200.0, 1920.0, 1080.0, false),
        d(4, 320.0, -1200.0, 1920.0, 1200.0, false),
        d(1, 0.0, 0.0, 2560.0, 1440.0, true),
    ]
}

fn close(a: Point, b: Point) {
    assert!(
        (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9,
        "{a:?} != {b:?}"
    );
}

#[test]
fn every_conversion_round_trips_on_two_displays() {
    let ds = two();
    let left = &ds[1];
    for p in [(0.0, 0.0), (10.0, 20.0), (1919.0, 1079.0), (960.5, 540.25)] {
        let g = display_to_global(left, p);
        assert!(g.0 < 0.0, "left of main is negative: {g:?}");
        close(global_to_display(left, g), p);
        let ak = global_to_appkit(&ds, g).unwrap();
        close(appkit_to_global(&ds, ak).unwrap(), g);
        assert_eq!(display_at(&ds, g).unwrap().id, 2);
    }
    // The top-left of the left display is above main's top: y = -98.
    close(display_to_global(left, (0.0, 0.0)), (-1920.0, -98.0));
    // AppKit puts main's bottom-left at (0, 0), y up.
    close(global_to_appkit(&ds, (0.0, 982.0)).unwrap(), (0.0, 0.0));
    close(global_to_appkit(&ds, (0.0, 0.0)).unwrap(), (0.0, 982.0));
    // The left display's top in AppKit: 982 + 98.
    close(
        global_to_appkit(&ds, (-1920.0, -98.0)).unwrap(),
        (-1920.0, 1080.0),
    );
}

#[test]
fn every_conversion_round_trips_on_three_displays() {
    let ds = three();
    let above = ds.iter().find(|x| x.id == 4).unwrap();
    let g = display_to_global(above, (100.0, 50.0));
    close(g, (420.0, -1150.0));
    assert!(g.1 < 0.0, "above main is negative: {g:?}");
    assert_eq!(display_at(&ds, g).unwrap().id, 4);
    let ak = global_to_appkit(&ds, g).unwrap();
    close(ak, (420.0, 1440.0 + 1150.0));
    close(appkit_to_global(&ds, ak).unwrap(), g);
    let right = ds.iter().find(|x| x.id == 5).unwrap();
    let g = display_to_global(right, (0.0, 0.0));
    assert_eq!(display_at(&ds, g).unwrap().id, 5);
    close(global_to_display(right, g), (0.0, 0.0));
    // Rectangles flip by their bottom edge.
    let r = Rect::new(100.0, 200.0, 300.0, 40.0);
    let ak = rect_global_to_appkit(&ds, r).unwrap();
    assert_eq!(ak, Rect::new(100.0, 1440.0 - 240.0, 300.0, 40.0));
    assert_eq!(rect_appkit_to_global(&ds, ak).unwrap(), r);
    // No display holds the gap between them.
    assert!(display_at(&ds, (-5.0, -5.0)).is_none());
    assert_eq!(main_display(&ds).unwrap().id, 1);
}

#[test]
fn window_points_ride_on_the_window_origin_anywhere() {
    let ds = three();
    // A window on the display above main.
    let origin = (400.0, -1100.0);
    let g = window_to_global(origin, (25.0, 30.0));
    close(g, (425.0, -1070.0));
    close(global_to_window(origin, g), (25.0, 30.0));
    let win = Rect::new(origin.0, origin.1, 800.0, 600.0);
    assert_eq!(display_of_rect(&ds, win).unwrap().id, 4);
    // A window across main and the right display belongs to the one with
    // more of it.
    let across = Rect::new(2400.0, 300.0, 600.0, 400.0);
    assert_eq!(display_of_rect(&ds, across).unwrap().id, 5);
}

#[test]
fn display_arguments_name_displays() {
    let ds = two();
    assert_eq!(parse_display(&ds, "main").unwrap().id, 1);
    assert_eq!(parse_display(&ds, "display:2").unwrap().id, 2);
    assert_eq!(parse_display(&ds, " Main ").unwrap().id, 1);
    let e = parse_display(&ds, "display:7").unwrap_err();
    assert_eq!(e, "the displays are main, display:1, display:2");
    assert!(parse_display(&[], "main").is_err());
    assert_eq!(display_ref(&ds[1]), "display:2");
}
