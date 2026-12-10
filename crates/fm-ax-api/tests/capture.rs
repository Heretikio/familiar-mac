//! The capture and mouse seams (M3) on FakePlatform, and the pure-Rust PNG
//! writer. No permission is needed and nothing is captured for real.

use std::sync::{Arc, Mutex};

use fm_ax_api::capture::{
    CaptureErr, CaptureOpts, Display, Encoding, Image, NO_JPEG, decode_png, encode_png,
};
use fm_ax_api::fake::{FakeCapture, FakePlatform};
use fm_ax_api::mouse::{MouseEvent, MouseKind, NO_MOUSE_POSTING};
use fm_ax_api::{CgWindow, Pid, Platform, Rect};

fn opts(px: f64) -> CaptureOpts {
    CaptureOpts {
        region: None,
        px_per_pt: px,
        max_long_edge: 1568,
        hide_cursor: true,
    }
}

fn window(id: u32, pid: Pid, b: Rect) -> CgWindow {
    CgWindow {
        id,
        pid,
        bounds: b,
        layer: 0,
        on_screen: true,
        order: 0,
    }
}

/// A platform that only has the trait's defaults.
struct Bare;

impl Platform for Bare {
    fn running_apps(&self) -> Vec<fm_ax_api::RunningApp> {
        Vec::new()
    }
    fn frontmost_pid(&self) -> Option<Pid> {
        None
    }
    fn process_start(&self, _: Pid) -> Option<u64> {
        None
    }
    fn windows(&self) -> Vec<CgWindow> {
        Vec::new()
    }
    fn open_app(&self, _: &fm_ax_api::OpenSpec, _: std::time::Duration) -> Result<Pid, String> {
        Err("no".into())
    }
    fn bundle_id_at(&self, _: &str) -> Option<String> {
        None
    }
}

#[test]
fn the_defaults_keep_todays_behaviour() {
    let p = Bare;
    assert!(!p.screen_capture_allowed());
    assert!(p.displays().is_empty());
    assert_eq!(
        p.capture_window(1, &opts(1.0)),
        Err(CaptureErr::NotImplemented)
    );
    assert_eq!(
        p.capture_display(1, &[], &[], &opts(1.0)),
        Err(CaptureErr::NotImplemented)
    );
    assert!(!p.can_post_mouse());
    assert_eq!(
        p.post_mouse(1, &[MouseEvent::at(MouseKind::Moved, 1.0, 1.0)]),
        Err(NO_MOUSE_POSTING.to_string())
    );
    let img = Image::filled(2, 2, [1, 2, 3, 255]);
    assert_eq!(p.encode(&img, Encoding::Jpeg(80)), Err(NO_JPEG.to_string()));
    let png = p.encode(&img, Encoding::Png).unwrap();
    assert_eq!(decode_png(&png).unwrap(), img);
}

#[test]
fn png_round_trips_large_and_small_images() {
    for (w, h) in [(1, 1), (3, 2), (200, 120)] {
        let mut img = Image::filled(w, h, [0, 0, 0, 255]);
        for y in 0..h {
            for x in 0..w {
                img.set_pixel(x as i64, y as i64, [x as u8, y as u8, (x ^ y) as u8, 200]);
            }
        }
        let png = encode_png(&img);
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));
        assert_eq!(decode_png(&png).unwrap(), img, "{w}x{h}");
    }
    let mut bad = encode_png(&Image::filled(4, 4, [9, 9, 9, 255]));
    let n = bad.len();
    bad[n - 20] ^= 0xFF;
    assert!(decode_png(&bad).is_none());
}

#[test]
fn window_captures_are_recorded_and_sized_from_the_bounds() {
    let p = FakePlatform::new();
    p.set_windows(vec![window(10, 5, Rect::new(100.0, 50.0, 900.0, 700.0))]);
    // Not allowed: recorded, and refused.
    assert_eq!(
        p.capture_window(10, &opts(1.0)),
        Err(CaptureErr::NotAllowed)
    );
    p.set_screen_capture_allowed(true);
    let img = p.capture_window(10, &opts(0.5)).unwrap();
    assert_eq!((img.width, img.height), (450, 350));
    let zoom = CaptureOpts {
        region: Some(Rect::new(10.0, 10.0, 100.0, 40.0)),
        ..opts(2.0)
    };
    let z = p.capture_window(10, &zoom).unwrap();
    assert_eq!((z.width, z.height), (200, 80));
    assert_eq!(p.capture_window(99, &opts(1.0)), Err(CaptureErr::NotFound));
    assert_eq!(p.captures().len(), 4);
    assert!(matches!(
        p.captures()[2],
        FakeCapture::Window { id: 10, .. }
    ));
    // A scripted picture is scaled to the size asked.
    p.set_window_image(10, Image::filled(9, 7, [255, 0, 0, 255]));
    let red = p.capture_window(10, &opts(0.1)).unwrap();
    assert_eq!((red.width, red.height), (90, 70));
    assert_eq!(red.pixel(5, 5), Some([255, 0, 0, 255]));
    p.set_capture_error(Some(CaptureErr::Timeout));
    assert_eq!(p.capture_window(10, &opts(1.0)), Err(CaptureErr::Timeout));
}

#[test]
fn display_captures_record_what_they_exclude() {
    let p = FakePlatform::new();
    p.set_screen_capture_allowed(true);
    p.set_displays(vec![Display {
        id: 1,
        frame: Rect::new(0.0, 0.0, 1512.0, 982.0),
        scale: 2.0,
        main: true,
    }]);
    let img = p.capture_display(1, &[42, 7], &[4200], &opts(1.0)).unwrap();
    assert_eq!((img.width, img.height), (1512, 982));
    match &p.captures()[0] {
        FakeCapture::Display {
            id,
            exclude_pids,
            exclude_window_ids,
            ..
        } => {
            assert_eq!(*id, 1);
            assert_eq!(exclude_pids, &vec![42, 7]);
            assert_eq!(exclude_window_ids, &vec![4200]);
        }
        other => panic!("{other:?}"),
    }
    let jpg = p.encode(&img, Encoding::Jpeg(80)).unwrap();
    assert!(jpg.starts_with(&[0xFF, 0xD8]));
    assert_eq!(p.encodes(), vec![Encoding::Jpeg(80)]);
}

#[test]
fn mouse_posts_are_recorded_and_the_hook_runs() {
    let p = FakePlatform::new();
    assert!(p.can_post_mouse());
    let ev = [MouseEvent::at(MouseKind::Down, 5.0, 6.0)];
    assert!(p.post_mouse(3, &ev).is_err());
    let seen = Arc::new(Mutex::new(0));
    let s2 = seen.clone();
    p.on_mouse(move |pid, evs| {
        assert_eq!(pid, 3);
        *s2.lock().unwrap() += evs.len();
    });
    p.post_mouse(3, &ev).unwrap();
    assert_eq!(*seen.lock().unwrap(), 1);
    assert_eq!(p.mouse_posted().len(), 2);
    p.set_can_post_mouse(false);
    assert!(!p.can_post_mouse());
}
