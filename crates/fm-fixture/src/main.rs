//! `familiar-fixture`: Familiar Fixture.app (`io.heretik.familiar-mac.fixture`),
//! the app the live suite drives (DESIGN 15.2, 20.5). Every control appends
//! what it received to the JSONL file given by `--log`, so tests check
//! effects independently of AX. `--selftest` drives the controls in process
//! and checks the log.
//!
//! It is launched with `open -g -j` and never activates itself: its windows
//! are ordered behind other apps' windows and unhidden without activation.

#[cfg(target_os = "macos")]
mod args;
#[cfg(target_os = "macos")]
mod expect;
#[cfg(target_os = "macos")]
mod log;
#[cfg(target_os = "macos")]
mod selftest;
#[cfg(target_os = "macos")]
mod ui;

use std::process::ExitCode;

#[cfg(target_os = "macos")]
use objc2::MainThreadMarker;
#[cfg(target_os = "macos")]
use objc2::rc::Retained;
#[cfg(target_os = "macos")]
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSWindow};
#[cfg(target_os = "macos")]
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
#[cfg(target_os = "macos")]
use serde_json::json;

/// Where each window goes, by its top-left corner from the primary display's
/// top-left, in points.
#[cfg(target_os = "macos")]
const PLACES: &[(&str, f64, f64)] = &[
    ("form", 40.0, 60.0),
    ("list", 540.0, 60.0),
    ("dialogs", 1080.0, 60.0),
    ("timing", 1080.0, 400.0),
    ("canvas", 40.0, 720.0),
    ("web", 380.0, 720.0),
];

/// Builds one window.
#[cfg(target_os = "macos")]
type BuildFn = fn(MainThreadMarker) -> Retained<NSWindow>;

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    if let Some(salt) = option_env!("FM_BUILD_SALT") {
        // Set by scripts/check-dr.sh so two builds differ in code, not in DR.
        std::hint::black_box(salt);
    }
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let args = match args::parse(&raw) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("familiar-fixture: not on the main thread");
        return ExitCode::from(1);
    };
    let log_path = args.log.clone().unwrap_or_else(|| {
        std::env::temp_dir().join(format!("familiar-fixture-{}.jsonl", std::process::id()))
    });
    let logger = match log::Logger::open(&log_path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("familiar-fixture: cannot open {}: {e}", log_path.display());
            return ExitCode::from(1);
        }
    };
    if args.log.is_none() {
        eprintln!("familiar-fixture: logging to {}", log_path.display());
    }

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(if args.menu_bar {
        NSApplicationActivationPolicy::Regular
    } else {
        NSApplicationActivationPolicy::Accessory
    });
    // Keep App Nap away while under test: a napping app answers AX late.
    let activity = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
        NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
        &NSString::from_str("Familiar Fixture is under test"),
    );

    ui::install(ui::State {
        log: logger,
        target: ui::classes::Target::new(mtm),
        slow_ms: args.slow_ms,
        quiet: args.selftest,
        watched: Vec::new(),
        last: Default::default(),
        windows: Vec::new(),
        buttons: Default::default(),
        labels: Default::default(),
        keep: vec![unsafe { Retained::cast_unchecked(activity) }],
        list: Default::default(),
        dialogs: Default::default(),
        timing: Default::default(),
        menus: Default::default(),
        web: Default::default(),
    });
    ui::menus::install(mtm);

    let builders: &[(&str, BuildFn)] = &[
        ("form", ui::form::build),
        ("list", ui::list::build),
        ("dialogs", ui::dialogs::build),
        ("timing", ui::timing::build),
        ("canvas", ui::canvas::build),
        ("web", ui::extras::build_web),
    ];
    for (name, build) in builders {
        if !args.wants(name) {
            continue;
        }
        let w = build(mtm);
        if let Some((_, x, y)) = PLACES.iter().find(|(n, _, _)| n == name) {
            ui::place(mtm, &w, *x, *y);
        }
        if args.selftest {
            w.setAlphaValue(0.0);
        }
        // Behind every other app's windows: visible to AX, out of the way.
        w.orderBack(None);
        ui::with(|s| s.windows.push((name.to_string(), w.clone())));
    }
    ui::observe_windows(mtm);

    ui::every(0.1, ui::poll);
    let selftest = args.selftest;
    let windows = args.windows.clone();
    if !selftest {
        // The hide of `open -j` can land after the first run loop turn too:
        // stay shown for the whole run (nothing else hides the fixture).
        ui::every(0.1, move || {
            if NSApplication::sharedApplication(mtm).isHidden() {
                NSApplication::sharedApplication(mtm).unhideWithoutActivation();
            }
        });
    }
    ui::after(0.0, move || {
        if !selftest {
            show_without_activating(mtm);
        }
        let list: Vec<serde_json::Value> = ui::with(|s| {
            s.windows
                .iter()
                .map(|(n, w)| json!({ "name": n, "number": w.windowNumber(), "title": w.title().to_string() }))
                .collect()
        });
        ui::log(
            "ready",
            None,
            Some(json!({
                "pid": std::process::id(),
                "mode": if selftest { "selftest" } else { "run" },
                "version": env!("CARGO_PKG_VERSION"),
                "windows": list,
            })),
        );
        if selftest {
            selftest::start(mtm, windows);
        }
    });
    app.run();
    ExitCode::SUCCESS
}

/// `open -j` launches hidden, and the hide lands while the app finishes
/// launching, so an unhide before `run` was undone and the windows stayed off
/// screen. Run from the first turn of the run loop: unhide without
/// activating, then make the form the key window (the app's focused window,
/// still without activating), so a tool given only the app reads the form.
/// Z-order alone does not decide it: the windows sit behind every other
/// app's, and `orderBack` left the web form in front of the fixture's own.
#[cfg(target_os = "macos")]
fn show_without_activating(mtm: MainThreadMarker) {
    NSApplication::sharedApplication(mtm).unhideWithoutActivation();
    if let Some(form) = ui::window_named("form") {
        form.makeKeyWindow();
    }
}

/// Familiar Fixture is an AppKit app; on other systems the binary only says so
/// (the Linux fixture is fixture-gtk, LINUX-PACKAGES.md package 5).
#[cfg(not(target_os = "macos"))]
fn main() -> ExitCode {
    eprintln!("familiar-fixture runs on macOS only; on Linux use fixture-gtk");
    ExitCode::from(1)
}
