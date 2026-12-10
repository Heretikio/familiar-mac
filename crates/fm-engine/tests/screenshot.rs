//! Screenshots and zoom on FakePlatform (DESIGN 9.1, 9.2, M3): the
//! permission gate, the result text byte for byte, sizes, formats,
//! exclusions, refusals, ids, saving and pruning, and the audit facts. No
//! ScreenCaptureKit call and no prompting call is made: FakePlatform answers.

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use common::*;
use fm_ax_api::capture::{Display, Encoding, decode_png};
use fm_ax_api::fake::FakeCapture;
use fm_ax_api::{Platform, Rect};
use fm_engine::EngineConfig;
use fm_proto::errors::ErrorCode;
use serde_json::json;

/// The canvas app (pid 900, windows w9000 900x700 and w9001 1800x1100),
/// one main display, Screen Recording granted.
pub fn pixels() -> H {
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

fn scratch(name: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let base = std::env::var_os("FM_TEST_SCRATCH")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!(
        "fm-shots-{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn no_screen_recording_is_permission_missing_with_nothing_captured() {
    let h = pixels();
    h.platform.set_screen_capture_allowed(false);
    let e = h.engine();
    let c = ctx("s1");
    let t = fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "screenshot", "window": "w9000"}),
        ErrorCode::PermissionMissing,
    );
    assert!(t.contains("Screen Recording is not granted"), "{t}");
    fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "screenshot", "display": "main"}),
        ErrorCode::PermissionMissing,
    );
    assert!(h.platform.captures().is_empty());
    assert!(h.platform.encodes().is_empty());
    // mac_context says so too.
    let t = ok(&e, &c, "mac_context", json!({}));
    assert!(
        t.lines()
            .next()
            .unwrap()
            .contains("Screen Recording: NOT granted"),
        "{t}"
    );
}

#[test]
fn a_window_under_the_cap_says_pixels_equal_points_in_one_short_line() {
    let h = pixels();
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "screenshot", "window": "w9000"}),
    );
    assert!(!r.output.is_error, "{}", r.output.text);
    assert_eq!(
        r.output.text,
        "Screenshot s1 of w9000 \"Canvas\" (Sketch Pad). Frame: window points, 900x700. Image: 900x700 px, 1 px = 1 pt."
    );
    assert_eq!(r.output.images.len(), 1);
    assert_eq!(r.output.images[0].mime_type, "image/png");
    assert_eq!(h.platform.encodes(), vec![Encoding::Png]);
    match &h.platform.captures()[0] {
        FakeCapture::Window { id, opts } => {
            assert_eq!(*id, 9000);
            assert_eq!(opts.px_per_pt, 1.0);
            assert_eq!(opts.max_long_edge, 1568);
            assert!(opts.hide_cursor);
            assert!(opts.region.is_none());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_large_window_states_the_factor() {
    let h = pixels();
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "screenshot", "window": "w9001"}),
    );
    assert_eq!(
        r.output.text,
        "Screenshot s1 of w9001 \"Poster\" (Sketch Pad). Frame: window points, 1800x1100. Image: 1568x958 px (1 px = 1.148 pt). Send coordinates in window points, not image pixels."
    );
}

#[test]
fn scale_shrinks_the_image_and_keeps_the_frame() {
    let h = pixels();
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "screenshot", "window": "w9000", "scale": 0.5}),
    );
    assert_eq!(
        r.output.text,
        "Screenshot s1 of w9000 \"Canvas\" (Sketch Pad). Frame: window points, 900x700. Image: 450x350 px (1 px = 2 pt). Send coordinates in window points, not image pixels."
    );
}

#[test]
fn a_display_is_a_jpeg_and_states_its_factor() {
    let h = pixels();
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "screenshot", "display": "main"}),
    );
    assert_eq!(
        r.output.text,
        "Screenshot s1 of display:1 (main). Frame: display points, 1512x982. Image: 1512x982 px (1 px = 1 pt). Send coordinates in display points, not image pixels."
    );
    assert_eq!(r.output.images[0].mime_type, "image/jpeg");
    assert_eq!(h.platform.encodes(), vec![Encoding::Jpeg(80)]);
    // display:1 names the same display; an unknown one lists them.
    ok(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "screenshot", "display": "display:1"}),
    );
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "screenshot", "display": "display:9"}),
        ErrorCode::InvalidArgs,
    );
    assert!(t.contains("display:1"), "{t}");
}

#[test]
fn zoom_shows_a_region_at_two_pixels_per_point_under_the_cap() {
    let h = pixels();
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "zoom", "window": "w9000", "region": [10, 10, 110, 60]}),
    );
    assert_eq!(
        r.output.text,
        "Zoom s1 of w9000 \"Canvas\" (Sketch Pad): region (10, 10) to (110, 60). Frame: window points, 900x700. Image: 200x100 px (1 px = 0.5 pt). Send coordinates in window points, not image pixels."
    );
    match &h.platform.captures()[0] {
        FakeCapture::Window { opts, .. } => {
            assert_eq!(opts.px_per_pt, 2.0);
            assert_eq!(opts.region, Some(Rect::new(10.0, 10.0, 100.0, 50.0)));
        }
        other => panic!("{other:?}"),
    }
    // A wide region: 2 px per point would pass 1,568 px, so less.
    let r = call(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "zoom", "window": "w9001", "region": [0, 0, 1000, 200]}),
    );
    assert!(
        r.output
            .text
            .contains("Image: 1568x314 px (1 px = 0.638 pt)"),
        "{}",
        r.output.text
    );
    // Zoom needs a region; a screenshot takes none.
    fails(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "zoom", "window": "w9000"}),
        ErrorCode::InvalidArgs,
    );
    fails(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "screenshot", "window": "w9000", "region": [0, 0, 5, 5]}),
        ErrorCode::InvalidArgs,
    );
}

#[test]
fn a_display_capture_leaves_out_familiar_and_refused_apps() {
    let mut h = pixels();
    h.add_plain_app(
        77,
        "com.1password.1password",
        "1Password",
        Some(Rect::new(300.0, 300.0, 400.0, 300.0)),
    );
    h.add_plain_app(
        78,
        "com.apple.keychainaccess",
        "Keychain Access",
        Some(Rect::new(10.0, 10.0, 200.0, 100.0)),
    );
    let e = h.engine();
    ok(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "screenshot", "display": "main"}),
    );
    match &h.platform.captures()[0] {
        FakeCapture::Display {
            id,
            exclude_pids,
            exclude_window_ids,
            ..
        } => {
            assert_eq!(*id, 1);
            assert!(exclude_pids.contains(&(std::process::id() as i32)));
            assert!(exclude_pids.contains(&77) && exclude_pids.contains(&78));
            assert!(!exclude_pids.contains(&900));
            assert_eq!(exclude_window_ids, &vec![770, 780]);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn system_settings_windows_are_left_out_unless_their_pane_is_known_harmless() {
    let mut h = pixels();
    h.load("settings_privacy", false);
    let e = h.engine();
    let shot = |h: &H| -> (Vec<i32>, Vec<u32>) {
        ok(
            &e,
            &ctx("s1"),
            "mac_computer",
            json!({"action": "screenshot", "display": "main"}),
        );
        match h.platform.captures().last().unwrap() {
            FakeCapture::Display {
                exclude_pids,
                exclude_window_ids,
                ..
            } => (exclude_pids.clone(), exclude_window_ids.clone()),
            other => panic!("{other:?}"),
        }
    };
    // Trusted, on Privacy & Security: that window is left out.
    let (pids, wins) = shot(&h);
    assert!(!pids.contains(&500));
    assert_eq!(wins, vec![5001]);
    // Trusted, on General: shown.
    h.ax.with_tree(|t| {
        t.set(3030, "AXSelected", json!(false));
        t.set(3010, "AXSelected", json!(true));
        t.set(3002, "AXTitle", json!("General"));
    });
    let (_, wins) = shot(&h);
    assert!(wins.is_empty(), "{wins:?}");
    // The pane cannot be read (no sidebar selection): left out.
    h.ax.with_tree(|t| t.set(3010, "AXSelected", json!(false)));
    let (_, wins) = shot(&h);
    assert_eq!(wins, vec![5001]);
    // Without Accessibility nothing of System Settings is shown.
    h.ax.set_trusted(false);
    let (pids, wins) = shot(&h);
    assert!(pids.contains(&500), "{pids:?}");
    assert_eq!(wins, vec![5001]);
}

#[test]
fn a_display_capture_leaves_out_helpers_of_refused_apps() {
    let mut h = pixels();
    // The Passwords menu bar extra: its own bundle id, under the app's.
    h.add_plain_app(
        81,
        "com.apple.Passwords.MenuBarExtra",
        "PasswordsMenuBarExtra",
        Some(Rect::new(300.0, 0.0, 300.0, 400.0)),
    );
    // A login item with an unrelated id, inside the refused app's bundle.
    h.add_plain_app(
        82,
        "com.example.unrelated-helper",
        "Helper",
        Some(Rect::new(10.0, 10.0, 200.0, 100.0)),
    );
    let mut apps = h.platform.running_apps();
    let helper = apps.iter_mut().find(|a| a.pid == 82).unwrap();
    helper.path = Some("/Applications/1Password.app/Contents/Library/LoginItems/Helper.app".into());
    h.platform.add_app(helper.clone());
    h.platform
        .add_bundle("/Applications/1Password.app", "com.1password.1password");
    let e = h.engine();
    ok(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "screenshot", "display": "main"}),
    );
    match &h.platform.captures()[0] {
        FakeCapture::Display {
            exclude_pids,
            exclude_window_ids,
            ..
        } => {
            assert!(exclude_pids.contains(&81) && exclude_pids.contains(&82));
            assert_eq!(exclude_window_ids, &vec![810, 820]);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_refused_window_is_refused_app_and_not_captured() {
    let mut h = pixels();
    h.add_plain_app(
        77,
        "com.1password.1password",
        "1Password",
        Some(Rect::new(300.0, 300.0, 400.0, 300.0)),
    );
    let e = h.engine();
    fails(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "screenshot", "window": "w770"}),
        ErrorCode::RefusedApp,
    );
    assert!(h.platform.captures().is_empty());
}

#[test]
fn ids_are_per_session_and_screenshot_id_picks_an_older_frame() {
    let h = pixels();
    h.platform.on_mouse(|_, _| {});
    let e = h.engine();
    let a = ctx("sa");
    let b = ctx("sb");
    let shot = |c, w: &str| {
        ok(
            &e,
            c,
            "mac_computer",
            json!({"action": "screenshot", "window": w}),
        )
    };
    assert!(shot(&a, "w9000").starts_with("Screenshot s1 of w9000"));
    assert!(shot(&a, "w9001").starts_with("Screenshot s2 of w9001"));
    assert!(shot(&b, "w9001").starts_with("Screenshot s1 of w9001"));
    // s1 of session a is the Canvas window: a coordinate in it lands there,
    // although the session's latest screenshot is of Poster.
    call(
        &e,
        &a,
        "mac_computer",
        json!({"action": "hover", "coordinate": [500, 400], "screenshot_id": "s1"}),
    );
    let posted = h.platform.mouse_posted();
    let ev = posted.last().unwrap().1[0];
    assert_eq!((ev.x, ev.y), (600.0, 450.0));
    assert_eq!(ev.window, Some(9000));
    // Without screenshot_id, the latest (Poster at (1100, 0)).
    call(
        &e,
        &a,
        "mac_computer",
        json!({"action": "hover", "coordinate": [500, 400]}),
    );
    let ev = h.platform.mouse_posted().last().unwrap().1[0];
    assert_eq!((ev.x, ev.y), (1600.0, 400.0));
    assert_eq!(ev.window, Some(9001));
    // Another session's number is not this session's.
    fails(
        &e,
        &b,
        "mac_computer",
        json!({"action": "hover", "coordinate": [5, 5], "screenshot_id": "s2"}),
        ErrorCode::InvalidArgs,
    );
}

#[test]
fn the_audit_gets_size_and_hash_never_the_image() {
    let h = pixels();
    let e = h.engine();
    let r = call(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "screenshot", "window": "w9000"}),
    );
    let shot = r.audit.screenshot.clone().expect("screenshot facts");
    let data = &r.output.images[0].data;
    assert_eq!(shot.sha256.len(), 64);
    assert!(shot.bytes > 900 * 700 * 4, "{}", shot.bytes);
    assert_eq!(r.audit.route.as_deref(), Some("screenshot"));
    let facts = serde_json::to_string(&r.audit).unwrap();
    assert!(
        !facts.contains(&data[..64]),
        "image data in the audit facts"
    );
    assert!(facts.contains(&shot.sha256));
}

#[test]
fn save_to_disk_writes_under_the_session_folder() {
    let h = pixels();
    let dir = scratch("save");
    let e = h.engine_with(EngineConfig {
        shots_dir: Some(dir.clone()),
        ..H::config()
    });
    let t = ok(
        &e,
        &ctx("sv1"),
        "mac_computer",
        json!({"action": "screenshot", "window": "w9000", "save_to_disk": true}),
    );
    let want = dir.join("sv1").join("s1.png");
    assert!(t.ends_with(&format!("Saved to {}", want.display())), "{t}");
    let img = decode_png(&std::fs::read(&want).unwrap()).unwrap();
    assert_eq!((img.width, img.height), (900, 700));
}

#[test]
fn shots_older_than_seven_days_are_removed_at_start() {
    let home = scratch("prune");
    let env = fm_proto::paths::Env::with_home(&home);
    let shots = env.shots_dir(fm_proto::paths::Variant::Dev);
    let old_dir = shots.join("sold");
    let new_dir = shots.join("snew");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::create_dir_all(&new_dir).unwrap();
    let old = old_dir.join("s1.png");
    let fresh = new_dir.join("s1.png");
    std::fs::write(&old, b"x").unwrap();
    std::fs::write(&fresh, b"y").unwrap();
    let eight_days = Duration::from_secs(8 * 24 * 3600);
    std::fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(SystemTime::now() - eight_days)
        .unwrap();
    let n = fm_engine::screenshot::prune_shots(
        &shots,
        SystemTime::now(),
        fm_engine::screenshot::SHOTS_MAX_AGE,
    )
    .unwrap();
    assert_eq!(n, 1);
    assert!(!old.exists() && !old_dir.exists());
    assert!(fresh.exists());
    // A folder that is not there yet is fine.
    assert_eq!(
        fm_engine::screenshot::prune_shots(
            &home.join("missing"),
            SystemTime::now(),
            fm_engine::screenshot::SHOTS_MAX_AGE
        )
        .unwrap(),
        0
    );
}

#[test]
fn screenshots_off_in_settings_is_denied() {
    struct NoShots(fm_proto::policy::RefusedRules);
    impl fm_proto::handler::Refusals for NoShots {
        fn check(
            &self,
            t: &fm_proto::policy::TargetIdentity,
        ) -> Option<fm_proto::policy::RefusalReason> {
            self.0.check(t)
        }
        fn screenshots_allowed(&self) -> bool {
            false
        }
    }
    let h = pixels();
    let e = fm_engine::Engine::with_config(
        h.ax.clone(),
        h.platform.clone(),
        h.clock.clone(),
        std::sync::Arc::new(NoShots(fm_proto::policy::RefusedRules::defaults())),
        H::config(),
    );
    fails(
        &e,
        &ctx("s1"),
        "mac_computer",
        json!({"action": "screenshot", "window": "w9000"}),
        ErrorCode::Denied,
    );
    assert!(h.platform.captures().is_empty());
    let t = ok(&e, &ctx("s1"), "mac_context", json!({}));
    assert!(
        t.contains("Screen Recording: granted, screenshots off in settings"),
        "{t}"
    );
}

#[test]
fn mac_context_lists_displays_when_asked() {
    let h = pixels();
    h.platform.set_displays(vec![
        Display {
            id: 1,
            frame: Rect::new(0.0, 0.0, 1512.0, 982.0),
            scale: 2.0,
            main: true,
        },
        Display {
            id: 3,
            frame: Rect::new(-1920.0, -98.0, 1920.0, 1080.0),
            scale: 1.0,
            main: false,
        },
    ]);
    let e = h.engine();
    let t = ok(&e, &ctx("s1"), "mac_context", json!({"displays": true}));
    assert!(t.contains("Screen Recording: granted."), "{t}");
    assert!(
        t.contains(
            "Displays (2), in global points:\n  display:1 main 1512x982 at (0, 0), scale 2\n  display:3 1920x1080 at (-1920, -98), scale 1"
        ),
        "{t}"
    );
    let t = ok(&e, &ctx("s1"), "mac_context", json!({}));
    assert!(!t.contains("Displays ("), "{t}");
}

#[test]
fn without_screenshots_on_this_system_the_answer_names_no_permission() {
    let h = pixels();
    h.platform.set_can_capture(false);
    h.platform.set_screen_capture_allowed(false);
    let e = h.engine();
    let c = ctx("s1");
    let t = fails(
        &e,
        &c,
        "mac_computer",
        json!({"action": "screenshot", "window": "w9000"}),
        ErrorCode::InvalidArgs,
    );
    assert!(t.contains("screenshots are not available in"), "{t}");
    assert!(!t.contains("Screen Recording"), "{t}");
    assert!(!t.contains("grant"), "{t}");
    assert!(h.platform.captures().is_empty());
    let t = ok(&e, &c, "mac_context", json!({}));
    assert!(
        t.contains("Screen Recording: not used (screenshots are not available on this system yet)"),
        "{t}"
    );
}
