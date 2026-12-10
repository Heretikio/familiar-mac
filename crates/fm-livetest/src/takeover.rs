//! `fm-livetest live --takeover` (DESIGN 15.3, M3): the take-over cases.
//! They move the real cursor and bring the fixture to the front, so they
//! run only with the person at the Mac: every case skips unless
//! `FM_TAKEOVER_LIVE=1` is set, before anything is built or launched.
//!
//! With it set, the dev app runs with take-over turned on in its scratch
//! settings (the scratch HOME is never the real one, so the settings file
//! and its baseline are written directly; no seal is used there), and the
//! cases act only in Familiar Fixture:
//!
//! - `tools/list` lists `takeover` and `activate` while take-over is on;
//! - a canvas click with `takeover: true` goes through the real mouse (the
//!   canvas shows nothing to accessibility, so the background route cannot
//!   verify it), lands where it was sent, and the cursor and the frontmost
//!   app come back;
//! - right after, the HID idle counter is read, which settles whether
//!   Familiar's own posts reset it (provisional 11: the 100 ms window);
//! - what only a person can judge (the pill, the border, the orange icon,
//!   the stop key mid-step, real input stopping a step) is printed as a
//!   checklist and reported as skipped, for the person to tick by eye.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::ctx::{Ctx, Launch, tail};
use crate::mcp::Session;
use crate::parse::listed;
use crate::report::{Outcome, Report, expect};

/// The variable that says the person is at the Mac.
pub const ENV: &str = "FM_TAKEOVER_LIVE";

/// Given as the reason of every case when the person is not at the Mac.
pub const NOT_PRESENT: &str = "take-over moves the real mouse and keyboard: rerun with FM_TAKEOVER_LIVE=1 while the person is at the Mac";

/// Names of the cases, for the skip list.
pub const TESTS: &[&str] = &[
    "live takeover: tools/list lists takeover and activate while it is on",
    "live takeover: a canvas click with takeover goes through the real mouse",
    "live takeover: the cursor and the frontmost app come back",
    "live takeover: what our own posts do to the HID idle counter",
    "live takeover: the indicator, the stop key and the user winning (a person looks)",
];

/// The checklist the person runs by eye during the cases.
pub const CHECKLIST: &str = "While the take-over cases run, check by eye:
  1. The menu bar icon turns orange and the menu shows a Take-over line.
  2. A pill under the menu bar names the agent and says Control-Option-Command-. stops it.
  3. An orange border frames the display; clicks pass through it; it is not in screenshots.
  4. Afterwards: run `familiar-mac call mac_computer` with a long drag and takeover, press
     Control-Option-Command-. midway: the step answers paused and no button stays down.
  5. Again, and move the mouse midway: the step answers user_active.";

/// The interrupt cases (`--takeover --interrupt`): the person stops a long
/// take-over step by hand.
pub const INTERRUPT_TESTS: &[&str] = &[
    "live takeover interrupt: the stop key mid-step answers paused, nothing left down",
    "live takeover interrupt: moving the mouse mid-step answers user_active, nothing left down",
];

/// The pause after each take-over event in the interrupt cases: a drag is
/// 5 events (move, down, two drags, up), so a step lasts about 10 s, with
/// the button down for about 6 s of it.
pub const INTERRUPT_GAP_MS: u64 = 2000;

/// Whether the person said they are at the Mac.
pub fn enabled() -> bool {
    std::env::var(ENV).is_ok_and(|v| v == "1")
}

/// Every case skipped, with the reason.
pub fn skip_all(r: &mut Report, interrupt: bool) {
    println!("live takeover: skipped: {NOT_PRESENT}");
    let names = if interrupt { INTERRUPT_TESTS } else { TESTS };
    for t in names {
        r.skip(t, NOT_PRESENT);
    }
}

/// The settings that turn take-over on, as the dev app reads them from the
/// scratch HOME: the file and the confirmed baseline (unsealed there).
pub fn settings_json() -> Value {
    json!({"version": 2, "takeover": "allowed"})
}

fn write_settings(ctx: &Ctx) -> Result<(), String> {
    let env = fm_proto::paths::Env {
        home: ctx.home.clone(),
        sock_override: Some(ctx.sock.clone()),
        user_temp: ctx.run.clone(),
    };
    let path = env.settings_path(fm_proto::paths::Variant::Dev);
    let dir = path.parent().ok_or("no settings folder")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let text = serde_json::to_string_pretty(&settings_json()).map_err(|e| e.to_string())?;
    for name in ["settings.json", "settings.confirmed.json"] {
        std::fs::write(dir.join(name), &text).map_err(|e| format!("{name}: {e}"))?;
    }
    Ok(())
}

fn call(s: &mut Session, tool: &str, args: Value) -> (String, bool) {
    s.call(tool, args, Duration::from_secs(60))
        .unwrap_or_else(|e| (format!("Error [harness]: {e}\nNext step: none"), true))
}

/// Waits until nobody has touched the mouse or keyboard for 3 s (the person
/// hands off), at most 30 s.
fn hands_off(ctx: &Ctx) -> bool {
    println!("live takeover: hands off the mouse and keyboard now (waiting for 3 s of no input)");
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(30) {
        if ctx.idle().is_some_and(|s| s >= 3.0) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

/// Runs the cases (the person at the Mac).
pub fn run(ctx: &Ctx, r: &mut Report) {
    if let Err(e) = write_settings(ctx) {
        for t in TESTS {
            r.fail(t, format!("cannot write the scratch settings: {e}"));
        }
        return;
    }
    let app = match ctx.launch_app(None) {
        Ok(a) => a,
        Err(Launch::Stub(c)) => {
            for t in TESTS {
                r.skip(t, format!("{c} is still a stub"));
            }
            return;
        }
        Err(Launch::Failed(m)) => {
            r.fail("live takeover: launch the dev app", m);
            return;
        }
    };
    match crate::live::grant(ctx, r) {
        Some(true) => cases(ctx, r),
        Some(false) => {
            for t in TESTS {
                r.skip(t, crate::live::NO_GRANT);
            }
        }
        None => {}
    }
    ctx.stop_app(&app);
}

fn cases(ctx: &Ctx, r: &mut Report) {
    println!("{CHECKLIST}");
    let fixture = match ctx.launch_fixture(&["--menu-bar"]) {
        Ok(f) => f,
        Err(e) => {
            r.fail("live takeover: launch the fixture", e);
            return;
        }
    };
    let mut s = match Session::start(&ctx.helper, &ctx.env()) {
        Ok(s) => s,
        Err(e) => {
            r.fail("live takeover: mcp session", e);
            fixture.stop();
            return;
        }
    };
    if let Err(e) = s.initialize() {
        r.fail("live takeover: mcp initialize", e);
        fixture.stop();
        return;
    }
    let tools = s.tools().unwrap_or_default();
    r.add(
        TESTS[0],
        expect(
            listed(&tools, "mac_press", Some("takeover"))
                && listed(&tools, "mac_open", Some("activate")),
            "takeover or activate is not in tools/list",
        ),
    );
    let Some(canvas) = fixture.window("canvas") else {
        for t in &TESTS[1..4] {
            r.fail(t, "the fixture lists no canvas window");
        }
        fixture.stop();
        return;
    };
    if !hands_off(ctx) {
        for t in &TESTS[1..4] {
            r.skip(t, "the mouse or keyboard was in use for 30 s");
        }
        fixture.stop();
        return;
    }
    let front_before = ctx.front();
    let cursor_before = ctx.cursor();
    let (t, e) = call(
        &mut s,
        "mac_computer",
        json!({"action": "left_click", "window": canvas, "coordinate": [100, 120], "takeover": true}),
    );
    let idle_after = ctx.idle();
    let landed = crate::proc::wait_until(Duration::from_secs(4), || {
        fixture.lines().iter().any(|l| {
            l.get("event").and_then(Value::as_str) == Some("click")
                && l.get("control").and_then(Value::as_str) == Some("canvas")
        })
    });
    if !landed {
        // What the fixture saw instead (activation, key window, events).
        for l in fixture.lines().iter().rev().take(12).rev() {
            println!("live takeover: fixture log: {l}");
        }
    }
    r.add(
        TESTS[1],
        expect(
            !e && t.contains("with the real mouse (take-over)") && landed,
            format!("landed={landed}: {}", tail(&t, 4)),
        ),
    );
    std::thread::sleep(Duration::from_millis(300));
    let front_after = ctx.front();
    let cursor_after = ctx.cursor();
    let near = match (cursor_before, cursor_after) {
        (Some(a), Some(b)) => (a.0 - b.0).abs() <= 1.0 && (a.1 - b.1).abs() <= 1.0,
        _ => false,
    };
    r.add(
        TESTS[2],
        expect(
            near && front_before == front_after,
            format!(
                "cursor {cursor_before:?} became {cursor_after:?}, front {front_before:?} became {front_after:?}"
            ),
        ),
    );
    r.add(
        TESTS[3],
        match idle_after {
            Some(secs) => {
                let finding = if secs < 0.3 {
                    "Familiar's own posts reset the HID idle counter: keep the 100 ms own-post window"
                } else {
                    "Familiar's own posts do not reset the HID idle counter: the 100 ms own-post window can go"
                };
                println!("live takeover: idle {secs:.3} s right after the step: {finding}");
                Outcome::Pass(finding.into())
            }
            None => Outcome::Fail("fm-ax-probe idle gave nothing".into()),
        },
    );
    r.skip(
        TESTS[4],
        "manual: a person checks the printed checklist by eye",
    );
    fixture.stop();
}

/// The pressed-keys file the dev app keeps in the scratch HOME.
fn pressed_file(ctx: &Ctx) -> std::path::PathBuf {
    let env = fm_proto::paths::Env {
        home: ctx.home.clone(),
        sock_override: Some(ctx.sock.clone()),
        user_temp: ctx.run.clone(),
    };
    env.config_dir(fm_proto::paths::Variant::Dev)
        .join(fm_proto::paths::TAKEOVER_PRESSED_FILE)
}

/// Waits up to 5 s until no mouse button and no modifier key is down (the person
/// lets go of the stop key); `Err` names what stays down.
fn nothing_held(ctx: &Ctx) -> Result<(), String> {
    let mut last = None;
    let clear = crate::proc::wait_until(Duration::from_secs(5), || {
        last = ctx.probe(&["held"]);
        last.as_ref().is_some_and(|v| {
            v["buttons"].as_array().is_some_and(Vec::is_empty)
                && v["modifiers"].as_array().is_some_and(Vec::is_empty)
        })
    });
    if clear {
        Ok(())
    } else {
        Err(format!("still down after 5 s: {last:?}"))
    }
}

/// The error code of a tool answer (`Error [code]: ...`).
pub fn error_code(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix("Error [")?;
    rest.split_once(']').map(|(c, _)| c)
}

/// Runs the interrupt cases (the person at the Mac).
pub fn run_interrupt(ctx: &Ctx, r: &mut Report) {
    if let Err(e) = write_settings(ctx) {
        for t in INTERRUPT_TESTS {
            r.fail(t, format!("cannot write the scratch settings: {e}"));
        }
        return;
    }
    let gap = (
        fm_proto::paths::TAKEOVER_GAP_ENV,
        INTERRUPT_GAP_MS.to_string(),
    );
    let app = match ctx.launch_app_env(None, &[gap]) {
        Ok(a) => a,
        Err(Launch::Stub(c)) => {
            for t in INTERRUPT_TESTS {
                r.skip(t, format!("{c} is still a stub"));
            }
            return;
        }
        Err(Launch::Failed(m)) => {
            r.fail("live takeover interrupt: launch the dev app", m);
            return;
        }
    };
    match crate::live::grant(ctx, r) {
        Some(true) => interrupt_cases(ctx, r),
        Some(false) => {
            for t in INTERRUPT_TESTS {
                r.skip(t, crate::live::NO_GRANT);
            }
        }
        None => {}
    }
    ctx.stop_app(&app);
}

fn interrupt_cases(ctx: &Ctx, r: &mut Report) {
    let fixture = match ctx.launch_fixture(&["--menu-bar"]) {
        Ok(f) => f,
        Err(e) => {
            r.fail("live takeover interrupt: launch the fixture", e);
            return;
        }
    };
    let mut s = match Session::start(&ctx.helper, &ctx.env()) {
        Ok(s) => s,
        Err(e) => {
            r.fail("live takeover interrupt: mcp session", e);
            fixture.stop();
            return;
        }
    };
    if let Err(e) = s.initialize() {
        r.fail("live takeover interrupt: mcp initialize", e);
        fixture.stop();
        return;
    }
    let Some(canvas) = fixture.window("canvas") else {
        for t in INTERRUPT_TESTS {
            r.fail(t, "the fixture lists no canvas window");
        }
        fixture.stop();
        return;
    };
    let pressed = pressed_file(ctx);
    // The mouse case first: the stop key pauses agents until the person
    // resumes them from the menu, so a case after it would answer paused.
    // Pressing the stop key is keyboard input too, so the step may answer
    // user_active before the key's pause lands; either stop passes, and a
    // call afterwards must answer paused (the stop key was taken).
    let cases: [(&str, &[&str], &str); 2] = [
        (
            INTERRUPT_TESTS[1],
            &["user_active"],
            "Move the mouse now (keep it moving until the step answers)",
        ),
        (
            INTERRUPT_TESTS[0],
            &["paused", "user_active"],
            "Press Control-Option-Command-period now",
        ),
    ];
    // FM_INTERRUPT_ONLY=mouse or =stop runs one case alone.
    let only = std::env::var("FM_INTERRUPT_ONLY").ok();
    for (name, want, prompt) in cases {
        let is_stop = want.contains(&"paused");
        match only.as_deref() {
            Some("mouse") if is_stop => continue,
            Some("stop") if !is_stop => continue,
            _ => {}
        }
        if !hands_off(ctx) {
            r.skip(name, "the mouse or keyboard was in use for 30 s");
            continue;
        }
        let _ = std::fs::remove_file(&pressed);
        // The prompt goes out once the real button is down: the engine
        // writes the pressed-keys file right before it presses.
        let watch = pressed.clone();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done2 = done.clone();
        let prompt_owned = prompt.to_string();
        let watcher = std::thread::spawn(move || {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(40) {
                if done2.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                if watch.exists() {
                    println!("\n>>> live takeover interrupt: {prompt_owned} <<<\n");
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        println!(
            "live takeover interrupt: a slow drag on the fixture canvas starts (about {} s); wait for the prompt",
            INTERRUPT_GAP_MS * 5 / 1000
        );
        let started = Instant::now();
        let (t, _) = call(
            &mut s,
            "mac_computer",
            json!({"action": "left_click_drag", "window": canvas, "start_coordinate": [60, 100],
                   "coordinate": [260, 220], "takeover": true}),
        );
        let took = started.elapsed();
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = watcher.join();
        let code = error_code(&t);
        let file_gone = crate::proc::wait_until(Duration::from_secs(2), || !pressed.exists());
        let held = nothing_held(ctx);
        println!(
            "live takeover interrupt: answered {} after {:.1} s",
            code.unwrap_or("ok"),
            took.as_secs_f64()
        );
        let mut why = Vec::new();
        if !code.is_some_and(|c| want.contains(&c)) {
            why.push(format!(
                "answered {} after {:.1} s, not {}: {}",
                code.unwrap_or("ok"),
                took.as_secs_f64(),
                want.join(" or "),
                tail(&t, 4)
            ));
        }
        if want.contains(&"paused") {
            let (after, _) = call(&mut s, "mac_context", json!({}));
            if error_code(&after) != Some("paused") {
                why.push(format!(
                    "a call after the stop key did not answer paused: {}",
                    tail(&after, 2)
                ));
            }
        }
        if !file_gone {
            why.push(format!("{} is still there", pressed.display()));
        }
        if let Err(e) = held {
            why.push(e);
        }
        r.add(name, expect(why.is_empty(), why.join("; ")));
    }
    fixture.stop();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cases_skip_without_a_person_and_the_settings_turn_take_over_on() {
        if std::env::var_os(ENV).is_none() {
            assert!(!enabled());
        }
        let mut r = Report::new(false);
        skip_all(&mut r, false);
        assert_eq!(r.count(), (0, 0, TESTS.len()));
        let mut r = Report::new(false);
        skip_all(&mut r, true);
        assert_eq!(r.count(), (0, 0, INTERRUPT_TESTS.len()));
        assert_eq!(settings_json()["takeover"], "allowed");
        assert_eq!(settings_json()["version"], 2);
        assert!(CHECKLIST.contains("Control-Option-Command-."));
    }

    #[test]
    fn the_interrupt_step_is_long_enough_and_codes_are_read() {
        // Five events (move, down, two drags, up), each followed by the gap.
        const { assert!(INTERRUPT_GAP_MS * 5 >= 8_000) };
        // Inside the lease's 60 s budget and the dev app's 5 s cap.
        const { assert!(INTERRUPT_GAP_MS * 5 < 60_000 && INTERRUPT_GAP_MS <= 5_000) };
        assert_eq!(
            error_code("Error [paused]: the user stopped"),
            Some("paused")
        );
        assert_eq!(
            error_code("Error [user_active]: x\nNext step: y"),
            Some("user_active")
        );
        assert_eq!(error_code("Dragged to (260, 220)"), None);
    }
}
