//! Chromium and Electron tree switching (DESIGN 6.2, 6.4, 10.1, 15.4): which
//! apps get AXManualAccessibility, once per process, AXEnhancedUserInterface
//! only for a Chromium web area that stays empty, the 1 s settle on the
//! Clock, `tree_unavailable` when the web content stays empty, and the
//! `tree=` hints of `mac_context`.

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use common::*;
use fm_ax_api::fake::{FakeEl, FakeTree};
use fm_ax_api::snapshot::{SnapNode, Snapshot};
use fm_ax_api::{AxValue, CgWindow, Platform, Rect};
use fm_proto::errors::ErrorCode;
use serde_json::{Value, json};

const MANUAL: &str = "AXManualAccessibility";
const ENHANCED: &str = "AXEnhancedUserInterface";

/// The switch attributes set so far, as (element, attribute).
fn switch_sets(h: &H) -> Vec<(u64, String)> {
    h.ax.sets()
        .into_iter()
        .filter(|(_, a, _)| a == MANUAL || a == ENHANCED)
        .map(|(e, a, v)| {
            assert_eq!(v, AxValue::Bool(true), "{a} set to {v:?}");
            (e, a)
        })
        .collect()
}

/// A hook that fills the web area under `base + 4` with a dozen links, the
/// way Chromium builds its tree once switched on.
fn fill(base: u64) -> impl FnMut(&mut FakeTree, &AxValue<FakeEl>) + Send + 'static {
    fill_web(base + 4, base)
}

/// The same for the web area `web`, with link ids from `base + 100`.
fn fill_web(web: u64, base: u64) -> impl FnMut(&mut FakeTree, &AxValue<FakeEl>) + Send + 'static {
    move |t, _| {
        if !t.children(web).is_empty() {
            return;
        }
        for i in 0..12u64 {
            let link = SnapNode::new(base + 100 + i, "AXLink")
                .attr("AXTitle", json!(format!("Story {i}")))
                .attr("AXFrame", json!([120, 150 + 30 * i, 300, 24]))
                .action("AXPress");
            t.add_child(web, link).unwrap();
        }
    }
}

/// A fresh folder for one test, under FM_TEST_SCRATCH when set.
fn scratch(name: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let base = std::env::var_os("FM_TEST_SCRATCH")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!(
        "fme-{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A fake `.app` folder that contains the Electron framework.
fn electron_bundle(name: &str) -> (PathBuf, PathBuf) {
    let dir = scratch(name);
    let app = dir.join(format!("{name}.app"));
    std::fs::create_dir_all(app.join("Contents/Frameworks/Electron Framework.framework")).unwrap();
    (dir, app)
}

/// Points a running app's path at `path`.
fn set_path(h: &H, pid: i32, path: &std::path::Path) {
    let mut app = h
        .platform
        .running_apps()
        .into_iter()
        .find(|a| a.pid == pid)
        .unwrap();
    app.path = Some(path.to_string_lossy().into_owned());
    h.platform.add_app(app);
}

fn shift_ids(v: &mut Value, by: u64) {
    match v {
        Value::Object(o) => {
            for (k, x) in o.iter_mut() {
                match (k.as_str(), x.as_u64()) {
                    ("id" | "el", Some(n)) => *x = json!(n + by),
                    _ => shift_ids(x, by),
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| shift_ids(x, by)),
        _ => {}
    }
}

/// Loads a snapshot file as another process: new pid, ids shifted, maybe
/// another bundle id, with its window in front.
fn load_as(h: &H, name: &str, pid: i32, by: u64, bundle: Option<&str>) {
    let text = std::fs::read_to_string(testdata(&format!("{name}.json"))).unwrap();
    let mut v: Value = serde_json::from_str(&text).unwrap();
    shift_ids(&mut v, by);
    v["app"]["pid"] = json!(pid);
    if let Some(b) = bundle {
        v["app"]["bundle_id"] = json!(b);
    }
    let s = Snapshot::from_json(&v.to_string()).unwrap();
    let mut app = fm_ax_api::fake::FakePlatform::app_for(&s.app, start_time(pid));
    app.path = Some(format!("/Applications/{}.app", s.app.name));
    let mut wins = h.platform.windows();
    for w in wins.iter_mut() {
        w.order += 1;
    }
    wins.push(CgWindow {
        id: base_window_id(pid),
        pid,
        bounds: Rect::new(100.0, 60.0, 1100.0, 760.0),
        layer: 0,
        on_screen: true,
        order: 0,
    });
    h.ax.load(s).unwrap();
    h.platform.add_app(app);
    h.platform.set_windows(wins);
}

#[test]
fn chrome_is_switched_on_once_and_its_tree_fills() {
    let h = H::new(&["chrome_thin"]);
    h.ax.on_set(61001, MANUAL, fill(61000));
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(&e, &c, "mac_read", json!({"app": "Google Chrome"}));
    assert!(t.contains("link \"Story 3\""), "{t}");
    assert!(!t.contains("Few elements"), "{t}");
    // The tree filled: AXEnhancedUserInterface was never needed.
    assert_eq!(switch_sets(&h), vec![(61001, MANUAL.to_string())]);
    // A second call, and other tools, do not set again.
    ok(&e, &c, "mac_read", json!({"app": "Google Chrome"}));
    let f = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "Story 5", "app": "Google Chrome"}),
    );
    assert!(f.contains("Story 5"), "{f}");
    ok(&e, &ctx("s2"), "mac_read", json!({"window": "w6100"}));
    assert_eq!(switch_sets(&h).len(), 1);
    let t = ok(&e, &c, "mac_context", json!({}));
    assert!(
        t.contains("Google Chrome (com.google.Chrome) pid:610 frontmost tree=enabled-by-familiar"),
        "{t}"
    );
    assert!(!t.contains("tree=thin or tree=none"), "{t}");
}

#[test]
fn find_and_the_default_target_switch_on_too() {
    let h = H::new(&["chrome_thin"]);
    h.ax.on_set(61001, MANUAL, fill(61000));
    let e = h.engine();
    // No app or window: the frontmost window, which is Chrome's.
    let f = ok(&e, &ctx("s1"), "mac_find", json!({"query": "Story 2"}));
    assert!(f.contains("Story 2"), "{f}");
    assert_eq!(switch_sets(&h).len(), 1);
}

#[test]
fn a_tree_that_stays_thin_gives_tree_unavailable_after_one_second() {
    let h = H::new(&["chrome_thin"]);
    // This Chromium ignores AXManualAccessibility: it does not read on.
    h.ax.on_set(61001, MANUAL, |_, _| {});
    let e = h.engine();
    let c = ctx("s1");
    let before = h.clock.elapsed();
    let t = fails(
        &e,
        &c,
        "mac_read",
        json!({"app": "Google Chrome"}),
        ErrorCode::TreeUnavailable,
    );
    let waited = h.clock.elapsed() - before;
    assert!(waited <= Duration::from_secs(1), "{waited:?}");
    assert!(waited >= Duration::from_millis(750), "{waited:?}");
    assert!(
        t.contains("Google Chrome is a Chromium browser; Familiar for Mac just switched its accessibility tree on, but after 1 s its web content is still empty."),
        "{t}"
    );
    assert!(
        t.contains("Next step: if the message says the tree was just switched on, call again once. Otherwise, or if it is still empty, try mac_menu_list or mac_find once (not the tool that just failed)"),
        "{t}"
    );
    // Still empty halfway: the fallback attribute was set too.
    assert_eq!(
        switch_sets(&h),
        vec![(61001, MANUAL.to_string()), (61001, ENHANCED.to_string())]
    );
    // Called again once: the thin tree, with its note, and no second switch.
    let t = ok(&e, &c, "mac_read", json!({"app": "Google Chrome"}));
    assert!(t.contains("Few elements (tree=thin)"), "{t}");
    assert_eq!(switch_sets(&h).len(), 2);
    let t = ok(&e, &c, "mac_context", json!({}));
    assert!(t.contains("pid:610 frontmost tree=thin"), "{t}");
}

#[test]
fn a_tree_that_fills_during_the_settle_is_read_at_once() {
    let h = H::new(&["chrome_thin"]);
    let w = Wrap::new(&h);
    // Chromium builds the tree half a second after the switch.
    let mut f = fill(61000);
    w.at(Duration::from_millis(500), move |t| {
        f(t, &AxValue::Bool(true))
    });
    let e = h.engine_over(w, H::config());
    let before = h.clock.elapsed();
    let t = ok(&e, &ctx("s1"), "mac_read", json!({"app": "Google Chrome"}));
    assert!(t.contains("Story 11"), "{t}");
    let waited = h.clock.elapsed() - before;
    assert!(waited >= Duration::from_millis(500), "{waited:?}");
    assert!(waited < Duration::from_secs(1), "{waited:?}");
    // Filled while still waiting on AXManualAccessibility.
    assert_eq!(switch_sets(&h).len(), 1);
}

#[test]
fn electron_is_found_by_its_framework_and_gets_manual_accessibility_only() {
    let h = H::new(&["electron_notes"]);
    let (dir, app) = electron_bundle("Notesy");
    set_path(&h, 620, &app);
    h.ax.on_set(62001, MANUAL, fill(62000));
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(&e, &c, "mac_read", json!({"app": "Notesy"}));
    assert!(t.contains("link \"Story 0\""), "{t}");
    assert_eq!(switch_sets(&h), vec![(62001, MANUAL.to_string())]);
    let t = ok(&e, &c, "mac_context", json!({}));
    assert!(
        t.contains("Notesy (com.example.notesy) pid:620 frontmost tree=electron-enabled"),
        "{t}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_electron_tree_that_stays_thin_names_electron() {
    let h = H::new(&["electron_notes"]);
    let (dir, app) = electron_bundle("Notesy");
    set_path(&h, 620, &app);
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_read",
        json!({"app": "Notesy"}),
        ErrorCode::TreeUnavailable,
    );
    assert!(t.contains("Notesy is an Electron app;"), "{t}");
    assert_eq!(switch_sets(&h), vec![(62001, MANUAL.to_string())]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn native_apps_never_get_either_attribute() {
    let mut h = H::new(&["textedit", "finder"]);
    // An app without the Electron framework in its bundle is native too.
    h.load("electron_notes", false);
    let e = h.engine();
    let c = ctx("s1");
    ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "Save", "app": "TextEdit"}),
    );
    ok(&e, &c, "mac_read", json!({"app": "Finder"}));
    ok(&e, &c, "mac_read", json!({"app": "Notesy"}));
    ok(&e, &c, "mac_read", json!({}));
    let t = ok(&e, &c, "mac_context", json!({}));
    assert!(
        t.contains("TextEdit (com.apple.TextEdit) pid:812 frontmost tree=full"),
        "{t}"
    );
    assert!(
        t.contains("Notesy (com.example.notesy) pid:620 tree=thin"),
        "{t}"
    );
    assert_eq!(switch_sets(&h), vec![]);
}

#[test]
fn a_refused_electron_app_is_never_switched_on() {
    let h = H::new(&["textedit"]);
    load_as(
        &h,
        "electron_notes",
        630,
        1_000,
        Some("com.1password.1password"),
    );
    let (dir, app) = electron_bundle("1Password");
    set_path(&h, 630, &app);
    let e = h.engine();
    let c = ctx("s1");
    fails(
        &e,
        &c,
        "mac_read",
        json!({"app": "pid:630"}),
        ErrorCode::RefusedApp,
    );
    // Not even as the default target when its window is in front.
    ok(&e, &c, "mac_read", json!({}));
    ok(&e, &c, "mac_context", json!({}));
    assert_eq!(switch_sets(&h), vec![]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn attribute_unsupported_is_recorded_and_not_retried() {
    // Chatter has the framework but refuses the attribute (not settable).
    let h = H::new(&["electron_thin"]);
    let (dir, app) = electron_bundle("Chatter");
    set_path(&h, 600, &app);
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(&e, &c, "mac_read", json!({"app": "Chatter"}));
    assert!(t.contains("Few elements (tree=thin)"), "{t}");
    assert_eq!(switch_sets(&h), vec![(4001, MANUAL.to_string())]);
    ok(&e, &c, "mac_read", json!({"app": "Chatter"}));
    ok(
        &e,
        &ctx("s2"),
        "mac_find",
        json!({"query": "Message", "app": "Chatter"}),
    );
    assert_eq!(switch_sets(&h).len(), 1);
    let t = ok(&e, &c, "mac_context", json!({}));
    assert!(
        t.contains("Chatter (com.example.chatter) pid:600 frontmost tree=thin"),
        "{t}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_timeout_is_not_recorded_and_the_next_call_tries_again() {
    let h = H::new(&["chrome_thin"]);
    h.ax.inject(
        Some(fm_ax_api::fake::FakeOp::Set),
        Some(61001),
        None,
        fm_ax_api::fake::FaultEffect::Error(fm_ax_api::AxErr::CannotComplete),
        Some(2),
    );
    h.ax.on_set(61001, MANUAL, fill(61000));
    let e = h.engine();
    let c = ctx("s1");
    // Not answering: the thin tree as it is, nothing recorded. A busy app
    // does not get the fallback attribute either.
    ok(&e, &c, "mac_read", json!({"app": "Google Chrome"}));
    assert_eq!(switch_sets(&h).len(), 1);
    ok(&e, &c, "mac_read", json!({"app": "Google Chrome"}));
    assert_eq!(switch_sets(&h).len(), 2);
    let t = ok(&e, &c, "mac_read", json!({"app": "Google Chrome"}));
    assert!(t.contains("Story 4"), "{t}");
    assert_eq!(switch_sets(&h).len(), 3);
}

#[test]
fn a_new_process_is_switched_on_again() {
    let h = H::new(&["chrome_thin"]);
    h.ax.on_set(61001, MANUAL, fill(61000));
    let e = h.engine();
    let c = ctx("s1");
    ok(&e, &c, "mac_read", json!({"app": "Google Chrome"}));
    assert_eq!(switch_sets(&h).len(), 1);
    // Chrome quits and starts again: a new pid and a new start time.
    h.platform.remove_app(610);
    h.platform.set_windows(
        h.platform
            .windows()
            .into_iter()
            .filter(|w| w.pid != 610)
            .collect(),
    );
    load_as(&h, "chrome_thin", 611, 2_000, None);
    h.ax.on_set(63001, MANUAL, fill(63000));
    let t = ok(&e, &c, "mac_read", json!({"app": "Google Chrome"}));
    assert!(t.contains("Story 1"), "{t}");
    assert_eq!(switch_sets(&h)[1..], [(63001, MANUAL.to_string())]);
    // The same pid with another start time is another process too.
    let mut app = h
        .platform
        .running_apps()
        .into_iter()
        .find(|a| a.pid == 611)
        .unwrap();
    app.start_time += 7;
    h.platform.add_app(app);
    ok(&e, &c, "mac_read", json!({"app": "Google Chrome"}));
    assert_eq!(switch_sets(&h).len(), 3);
}

#[test]
fn context_shows_which_trees_familiar_switched_on() {
    let mut h = H::new(&["chrome_thin", "textedit"]);
    h.load("electron_notes", false);
    let (dir, app) = electron_bundle("Notesy");
    set_path(&h, 620, &app);
    h.ax.on_set(61001, MANUAL, fill(61000));
    h.ax.on_set(62001, MANUAL, fill(62000));
    let e = h.engine();
    let c = ctx("s1");
    // Before any call targets them, both show their thin trees (an empty
    // web area).
    let t = ok(&e, &c, "mac_context", json!({}));
    assert!(t.contains("pid:610 frontmost tree=thin"), "{t}");
    assert!(t.contains("pid:620 tree=thin"), "{t}");
    assert_eq!(switch_sets(&h), vec![]);
    ok(&e, &c, "mac_read", json!({"app": "Notesy"}));
    ok(&e, &c, "mac_read", json!({"app": "Google Chrome"}));
    let t = ok(&e, &c, "mac_context", json!({}));
    golden("context_enabled", &t, 300);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn browser_ui_over_an_empty_web_area_still_waits_and_is_thin() {
    // Real Chrome shows its tab strip, toolbar and bookmarks (21 elements)
    // even while the web area is empty.
    let h = H::new(&["chrome_toolbar"]);
    h.ax.on_set(64001, MANUAL, |_, _| {});
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(&e, &c, "mac_context", json!({}));
    assert!(t.contains("pid:640 frontmost tree=thin"), "{t}");
    let before = h.clock.elapsed();
    let t = fails(
        &e,
        &c,
        "mac_read",
        json!({"app": "Google Chrome"}),
        ErrorCode::TreeUnavailable,
    );
    let waited = h.clock.elapsed() - before;
    assert!(waited >= Duration::from_millis(750), "{waited:?}");
    assert!(waited <= Duration::from_secs(1), "{waited:?}");
    assert!(
        t.contains("after 1 s its web content is still empty."),
        "{t}"
    );
    assert_eq!(
        switch_sets(&h),
        vec![(64001, MANUAL.to_string()), (64001, ENHANCED.to_string())]
    );
    // Called again: the browser UI is read, with the thin note.
    let t = ok(&e, &c, "mac_read", json!({"app": "Google Chrome"}));
    assert!(t.contains("Address and search bar"), "{t}");
    assert!(t.contains("Few elements (tree=thin)"), "{t}");
    let t = ok(&e, &c, "mac_context", json!({}));
    assert!(t.contains("pid:640 frontmost tree=thin"), "{t}");
    assert!(!t.contains("enabled-by-familiar"), "{t}");
}

#[test]
fn browser_ui_with_a_filled_web_area_is_full_without_the_fallback() {
    let h = H::new(&["chrome_toolbar"]);
    h.ax.on_set(64001, MANUAL, fill_web(64022, 64000));
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(&e, &c, "mac_read", json!({"app": "Google Chrome"}));
    assert!(t.contains("link \"Story 7\""), "{t}");
    assert!(!t.contains("Few elements"), "{t}");
    assert_eq!(switch_sets(&h), vec![(64001, MANUAL.to_string())]);
    let t = ok(&e, &c, "mac_context", json!({}));
    assert!(
        t.contains("pid:640 frontmost tree=enabled-by-familiar"),
        "{t}"
    );
}

#[test]
fn a_chromium_that_ignores_manual_accessibility_gets_the_fallback() {
    let h = H::new(&["chrome_toolbar"]);
    h.ax.on_set(64001, MANUAL, |_, _| {});
    h.ax.on_set(64001, ENHANCED, fill_web(64022, 64000));
    let e = h.engine();
    let before = h.clock.elapsed();
    let t = ok(&e, &ctx("s1"), "mac_read", json!({"app": "Google Chrome"}));
    assert!(t.contains("link \"Story 2\""), "{t}");
    let waited = h.clock.elapsed() - before;
    assert!(waited >= Duration::from_millis(500), "{waited:?}");
    assert!(waited < Duration::from_secs(1), "{waited:?}");
    assert_eq!(
        switch_sets(&h),
        vec![(64001, MANUAL.to_string()), (64001, ENHANCED.to_string())]
    );
}

#[test]
fn a_switch_by_a_tool_that_does_not_wait_is_settled_by_the_next_target() {
    let h = H::new(&["chrome_toolbar"]);
    h.ax.on_set(64001, MANUAL, |_, _| {});
    h.ax.on_set(64001, ENHANCED, fill_web(64022, 64000));
    let e = h.engine();
    let c = ctx("s1");
    // mac_menu_list switches the tree on without waiting for the web area.
    let _ = call(&e, &c, "mac_menu_list", json!({"app": "Google Chrome"}));
    assert_eq!(switch_sets(&h), vec![(64001, MANUAL.to_string())]);
    // The first window target still gets its time to fill.
    let t = ok(
        &e,
        &c,
        "mac_find",
        json!({"query": "Story 3", "app": "Google Chrome"}),
    );
    assert!(t.contains("Story 3"), "{t}");
    assert_eq!(switch_sets(&h).len(), 2);
}

#[test]
fn context_never_switches_a_tree_on() {
    // A timed out switch is forgotten, so the next caller tries again;
    // mac_context naming the session's last window is not such a caller.
    let h = H::new(&["chrome_thin"]);
    h.ax.inject(
        Some(fm_ax_api::fake::FakeOp::Set),
        Some(61001),
        None,
        fm_ax_api::fake::FaultEffect::Error(fm_ax_api::AxErr::CannotComplete),
        Some(2),
    );
    let e = h.engine();
    let c = ctx("s1");
    ok(&e, &c, "mac_read", json!({"app": "Google Chrome"}));
    let n = switch_sets(&h).len();
    let t = ok(&e, &c, "mac_context", json!({}));
    assert!(
        t.contains("This session last used window \"New Tab\""),
        "{t}"
    );
    assert_eq!(switch_sets(&h).len(), n);
}

#[test]
fn a_blank_or_loading_tab_does_not_get_the_fallback() {
    // The switch took (it reads on) and the web area is there but empty:
    // a blank or still-loading tab, not a browser that ignored the switch.
    let h = H::new(&["chrome_toolbar"]);
    let e = h.engine();
    let t = fails(
        &e,
        &ctx("s1"),
        "mac_read",
        json!({"app": "Google Chrome"}),
        ErrorCode::TreeUnavailable,
    );
    assert!(t.contains("its web content is still empty"), "{t}");
    assert_eq!(switch_sets(&h), vec![(64001, MANUAL.to_string())]);
}

/// The switch attributes written, with their values.
fn switch_writes(h: &H) -> Vec<(u64, String, AxValue<FakeEl>)> {
    h.ax.sets()
        .into_iter()
        .filter(|(_, a, _)| a == MANUAL || a == ENHANCED)
        .collect()
}

#[test]
fn a_switch_familiar_made_is_turned_off_when_the_last_session_ends() {
    let h = H::new(&["electron_notes"]);
    let (dir, app) = electron_bundle("Notesy");
    set_path(&h, 620, &app);
    h.ax.with_tree(|t| t.set_settable(62001, MANUAL, true));
    let e = h.engine();
    let (c1, c2) = (ctx("s1"), ctx("s2"));
    let _ = call(&e, &c1, "mac_read", json!({"app": "Notesy"}));
    let _ = call(&e, &c2, "mac_read", json!({"app": "Notesy"}));
    assert_eq!(
        switch_writes(&h),
        vec![(62001, MANUAL.to_string(), AxValue::Bool(true))]
    );
    // One session ends: the other still works in the app.
    fm_proto::handler::EngineApi::end_session(&e, &c1.session);
    assert_eq!(switch_writes(&h).len(), 1);
    // The last one ends: switched back off.
    fm_proto::handler::EngineApi::end_session(&e, &c2.session);
    assert_eq!(
        switch_writes(&h).last(),
        Some(&(62001, MANUAL.to_string(), AxValue::Bool(false)))
    );
    // A later call switches it on again.
    let _ = call(&e, &c1, "mac_read", json!({"app": "Notesy"}));
    assert_eq!(
        switch_writes(&h).last(),
        Some(&(62001, MANUAL.to_string(), AxValue::Bool(true)))
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_switch_that_already_read_on_is_neither_set_nor_turned_off() {
    let h = H::new(&["electron_notes"]);
    let (dir, app) = electron_bundle("Notesy");
    set_path(&h, 620, &app);
    // A screen reader (or the user) turned it on before.
    h.ax.with_tree(|t| t.set(62001, MANUAL, json!(true)));
    let e = h.engine();
    let c = ctx("s1");
    let _ = call(&e, &c, "mac_read", json!({"app": "Notesy"}));
    fm_proto::handler::EngineApi::end_session(&e, &c.session);
    assert!(switch_writes(&h).is_empty(), "{:?}", switch_writes(&h));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_app_left_idle_gets_its_switch_turned_off() {
    let mut h = H::new(&["electron_notes"]);
    h.load("fixture_form", false);
    let (dir, app) = electron_bundle("Notesy");
    set_path(&h, 620, &app);
    h.ax.with_tree(|t| t.set_settable(62001, MANUAL, true));
    let e = h.engine();
    let c = ctx("s1");
    let _ = call(&e, &c, "mac_read", json!({"app": "Notesy"}));
    // Ten minutes on, a call to another app restores the idle one.
    h.clock.advance(Duration::from_secs(9 * 60));
    let _ = call(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    assert_eq!(switch_writes(&h).len(), 1);
    h.clock.advance(Duration::from_secs(61));
    let _ = call(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    assert_eq!(
        switch_writes(&h).last(),
        Some(&(62001, MANUAL.to_string(), AxValue::Bool(false)))
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_one_shot_cli_session_leaves_the_switch_to_the_idle_timeout() {
    let h = H::new(&["electron_notes"]);
    let (dir, app) = electron_bundle("Notesy");
    set_path(&h, 620, &app);
    h.ax.with_tree(|t| t.set_settable(62001, MANUAL, true));
    let e = h.engine();
    let c = fm_proto::handler::CallContext::new(
        fm_proto::ids::SessionId::new("s9999").unwrap(),
        std::sync::Arc::new(fm_proto::handler::ClientInfo::named(
            "familiar-mac call",
            fm_proto::wire::HelloKind::Cli,
        )),
    );
    let _ = call(&e, &c, "mac_read", json!({"app": "Notesy"}));
    fm_proto::handler::EngineApi::end_session(&e, &c.session);
    assert_eq!(switch_writes(&h).len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}
