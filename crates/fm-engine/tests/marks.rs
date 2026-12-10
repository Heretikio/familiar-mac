//! Set-of-marks (DESIGN 9.1): numbered outlines on the returned copy, and a
//! list whose refs `mac_press` accepts.

mod common;

use common::*;
use fm_ax_api::Rect;
use fm_ax_api::capture::{Display, Image, decode_png};
use serde_json::json;

fn pixels() -> H {
    let h = H::new(&["pixels_canvas"]);
    h.platform.set_displays(vec![Display {
        id: 1,
        frame: Rect::new(0.0, 0.0, 1512.0, 982.0),
        scale: 2.0,
        main: true,
    }]);
    h.platform.set_screen_capture_allowed(true);
    h
}

/// Standard base64 back to bytes (the test reads the returned image).
fn unbase64(s: &str) -> Vec<u8> {
    let val = |c: u8| -> u32 {
        match c {
            b'A'..=b'Z' => (c - b'A') as u32,
            b'a'..=b'z' => (c - b'a' + 26) as u32,
            b'0'..=b'9' => (c - b'0' + 52) as u32,
            b'+' => 62,
            _ => 63,
        }
    };
    let mut out = Vec::new();
    for q in s.as_bytes().chunks(4) {
        let n = q
            .iter()
            .take_while(|c| **c != b'=')
            .fold(0u32, |a, c| (a << 6) | val(*c));
        let pad = q.iter().filter(|c| **c == b'=').count();
        let n = n << (6 * pad);
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&bytes[..3 - pad]);
    }
    out
}

#[test]
fn marks_list_refs_that_mac_press_accepts() {
    let h = pixels();
    h.platform
        .set_window_image(9000, Image::filled(900, 700, [255, 255, 255, 255]));
    let e = h.engine();
    let c = ctx("s1");
    let r = call(
        &e,
        &c,
        "mac_computer",
        json!({"action": "screenshot", "window": "w9000", "marks": true}),
    );
    assert!(!r.output.is_error, "{}", r.output.text);
    let t = &r.output.text;
    let lines: Vec<&str> = t.lines().collect();
    assert_eq!(
        lines[1], "Marks (press one by its ref with mac_press):",
        "{t}"
    );
    assert!(lines[2].starts_with("[1] = m"), "{t}");
    assert!(lines[2].ends_with(" button \"Save\""), "{t}");
    assert!(
        lines[3].starts_with("[2] = m") && lines[3].ends_with(" button \"Clear\""),
        "{t}"
    );
    // Not interactive: the text and the bare canvas get no mark.
    assert_eq!(lines.len(), 4, "{t}");
    // The outline is drawn on the returned copy: the Save button's frame
    // (120, 60) 80x24 in global points is (20, 10) in window points.
    let png = unbase64(&r.output.images[0].data);
    let img = decode_png(&png).unwrap();
    assert_ne!(img.pixel(20, 10), Some([255, 255, 255, 255]));
    assert_ne!(img.pixel(99, 33), Some([255, 255, 255, 255]));
    assert_eq!(img.pixel(60, 30), Some([255, 255, 255, 255]));
    // [2] names a ref mac_press takes, and it presses Clear.
    let m = lines[3].split_whitespace().nth(2).unwrap().to_string();
    let t = ok(&e, &c, "mac_press", json!({"ref": m}));
    assert!(t.starts_with("Pressed button \"Clear\""), "{t}");
    assert!(h.ax.performs().contains(&(9004, "AXPress".to_string())));
}

#[test]
fn marks_on_a_display_say_they_need_a_window() {
    let h = pixels();
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "screenshot", "display": "main", "marks": true}),
    );
    assert!(
        t.contains("marks are drawn on window screenshots only"),
        "{t}"
    );
}

#[test]
fn a_zoom_marks_only_what_it_shows() {
    let h = pixels();
    let e = h.engine();
    let t = ok(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "zoom", "window": "w9000", "region": [0, 0, 100, 40], "marks": true}),
    );
    assert!(t.contains("button \"Save\""), "{t}");
    assert!(!t.contains("button \"Clear\""), "{t}");
}

fn marks_text(h: &H) -> String {
    h.platform
        .set_window_image(9000, Image::filled(900, 700, [255, 255, 255, 255]));
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "screenshot", "window": "w9000", "marks": true}),
    );
    assert!(!r.output.is_error, "{}", r.output.text);
    r.output.text
}

#[test]
fn an_element_scrolled_out_of_its_scroll_area_gets_no_mark() {
    let h = pixels();
    h.ax.with_tree(|t| {
        t.add_child(
            9002,
            serde_json::from_value(json!({
                "id": 9100, "role": "AXScrollArea",
                "attrs": {"AXFrame": [100, 300, 900, 450]},
                "children": [
                    {"id": 9101, "role": "AXButton", "attrs": {"AXTitle": "Scrolled away", "AXFrame": [150, 120, 80, 24]}, "actions": ["AXPress"]},
                    {"id": 9102, "role": "AXButton", "attrs": {"AXTitle": "In view", "AXFrame": [150, 400, 80, 24]}, "actions": ["AXPress"]}
                ]
            }))
            .unwrap(),
        )
        .unwrap();
    });
    let t = marks_text(&h);
    assert!(t.contains("button \"In view\""), "{t}");
    assert!(!t.contains("Scrolled away"), "{t}");
}

#[test]
fn marks_past_the_cap_are_counted_in_a_note() {
    let h = pixels();
    // Three groups of 40 buttons (a group shows at most 50 children).
    h.ax.with_tree(|t| {
        for g in 0..3u64 {
            let kids: Vec<serde_json::Value> = (0..40u64)
                .map(|j| {
                    let i = g * 40 + j;
                    let x = 110 + (i % 12) * 70;
                    let y = 120 + (i / 12) * 40;
                    json!({"id": 9200 + i, "role": "AXButton",
                           "attrs": {"AXTitle": format!("B{i}"), "AXFrame": [x, y, 60, 30]},
                           "actions": ["AXPress"]})
                })
                .collect();
            t.add_child(
                9002,
                serde_json::from_value(json!({
                    "id": 9190 + g, "role": "AXGroup",
                    "attrs": {"AXFrame": [100, 100 + g * 200, 900, 200], "AXDescription": format!("Tools {g}")},
                    "children": kids
                }))
                .unwrap(),
            )
            .unwrap();
        }
    });
    let t = marks_text(&h);
    assert!(t.contains("[99] = m"), "{t}");
    assert!(!t.contains("[100] = m"), "{t}");
    // Save, Clear and 120 buttons: 122, of which 99 are marked.
    assert!(
        t.contains("Note: 23 more interactive elements are not marked (at most 99 per image)"),
        "{t}"
    );
}

#[test]
fn a_group_with_the_frame_of_its_only_button_is_marked_once() {
    let h = pixels();
    h.ax.with_tree(|t| {
        t.add_child(
            9002,
            serde_json::from_value(json!({
                "id": 9300, "role": "AXGroup",
                "attrs": {"AXFrame": [400, 60, 80, 24]},
                "actions": ["AXPress"],
                "children": [
                    {"id": 9301, "role": "AXButton", "attrs": {"AXTitle": "Inner", "AXFrame": [400, 60, 80, 24]}, "actions": ["AXPress"]}
                ]
            }))
            .unwrap(),
        )
        .unwrap();
    });
    let t = marks_text(&h);
    let lines: Vec<&str> = t.lines().filter(|l| l.starts_with('[')).collect();
    assert_eq!(lines.len(), 3, "{t}");
}

#[test]
fn a_mark_number_sent_as_a_ref_names_the_ref_it_stands_for() {
    let h = pixels();
    h.platform
        .set_window_image(9000, Image::filled(900, 700, [255, 255, 255, 255]));
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(
        &e,
        &c,
        "mac_computer",
        json!({"action": "screenshot", "window": "w9000", "marks": true}),
    );
    let line = t.lines().find(|l| l.starts_with("[2] = ")).unwrap();
    let m = line.split_whitespace().nth(2).unwrap().to_string();
    for sent in ["2", "[2]"] {
        let t = fails(
            &e,
            &c,
            "mac_press",
            json!({"ref": sent}),
            fm_proto::errors::ErrorCode::InvalidArgs,
        );
        assert!(
            t.contains(&format!("mark [2] in s1 is {m}; send ref \"{m}\"")),
            "{t}"
        );
    }
    // A number no mark has: the general explanation, never m<number>.
    let t = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": "40"}),
        fm_proto::errors::ErrorCode::InvalidArgs,
    );
    assert!(t.contains("screenshot mark number"), "{t}");
    assert!(!t.contains("m40"), "{t}");
}
