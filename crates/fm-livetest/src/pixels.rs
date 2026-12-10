//! The M3 pixels live cases (DESIGN 9, 8.1, 15.3): screenshots, zoom and
//! marks of the fixture, and coordinate actions on its canvas (which shows
//! nothing to accessibility, so every action there is a pid-posted mouse
//! event) and on its form (where a coordinate on a button is pressed
//! through accessibility). Effects are checked in the fixture's JSONL log;
//! the canvas logs in window points, the frame screenshots state.
//!
//! Every case acts only in Familiar Fixture, posts only to its pid (the
//! real cursor does not move; the suite checks the cursor after), and
//! skips with a clear message when the dev app has no Screen Recording
//! grant (asked through `mac_context`, the app's own view) or the build
//! does not list what the case needs.

use std::time::Duration;

use serde_json::{Value, json};

use crate::ctx::{Fixture, tail};
use crate::mcp::Session;
use crate::parse::{find_ref, listed};
use crate::report::{Outcome, Report, expect};

/// Given as the reason of every skipped case without the grant.
pub const NO_SCREEN_RECORDING: &str = "Familiar for Mac (dev) has no Screen Recording grant: grant it from its menu bar onboarding (then Restart Familiar), and rerun";

/// Names of the M3 pixels cases, for the skip list.
pub const TESTS: &[&str] = &[
    "live m3: screenshot of the canvas window",
    "live m3: zoom on the canvas",
    "live m3: a coordinate click lands on the canvas",
    "live m3: a double click on the canvas",
    "live m3: a drag on the canvas",
    "live m3: a scroll on the canvas",
    "live m3: a coordinate on a button presses it through accessibility",
    "live m3: marks list refs that press",
];

fn call(s: &mut Session, tool: &str, args: Value) -> (String, bool) {
    s.call(tool, args, Duration::from_secs(60))
        .unwrap_or_else(|e| (format!("Error [harness]: {e}\nNext step: none"), true))
}

/// Whether `mac_context` says the dev app holds Screen Recording.
pub fn screen_recording(header: &str) -> bool {
    header.contains("Screen Recording: granted")
}

/// `(x, y)` from the first `at (x, y)` of a line containing `words`.
pub fn point_on(text: &str, words: &str) -> Option<(f64, f64)> {
    let words: Vec<String> = words.split_whitespace().map(str::to_lowercase).collect();
    let line = text.lines().find(|l| {
        let lower = l.to_lowercase();
        l.contains(" at (") && words.iter().all(|w| lower.contains(w.as_str()))
    })?;
    let rest = &line[line.rfind(" at (")? + 5..];
    let inner = &rest[..rest.find(')')?];
    let (x, y) = inner.split_once(',')?;
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

/// A canvas log line near the point sent (within 1.5 points).
fn near(l: &Value, x: f64, y: f64) -> bool {
    let (Some(lx), Some(ly)) = (
        l.pointer("/value/x").and_then(Value::as_f64),
        l.pointer("/value/y").and_then(Value::as_f64),
    ) else {
        return false;
    };
    (lx - x).abs() <= 1.5 && (ly - y).abs() <= 1.5
}

/// Waits for a canvas line of `event` that `ok` accepts.
fn canvas_line(f: &Fixture, event: &str, ok: impl Fn(&Value) -> bool) -> bool {
    crate::proc::wait_until(Duration::from_secs(4), || {
        f.lines().iter().any(|l| {
            l.get("event").and_then(Value::as_str) == Some(event)
                && l.get("control").and_then(Value::as_str) == Some("canvas")
                && ok(l)
        })
    })
}

fn outcome(ok: bool, e: bool, t: &str, what: &str) -> Outcome {
    expect(!e && ok, format!("{what}: {}", tail(t, 3)))
}

/// The honest answer for a canvas action the background could not do:
/// `needs_takeover` with no retry line, saying take-over is off (the live
/// suite's scratch settings keep take-over at Never).
fn honest_needs_takeover(t: &str) -> bool {
    t.starts_with("Error [needs_takeover]")
        && !t.contains("Retry with take-over:")
        && t.contains("is off in")
}

/// The honest answer for a scroll that moved nothing: no error, and the
/// verdict says no change was seen (the view may be at its end), so the
/// call claims nothing it did not do.
fn honest_no_change(e: bool, t: &str) -> bool {
    !e && t.contains("Changes: none detected") && t.contains("No change detected")
}

/// A canvas action: the canvas logged it and the call succeeded, or the
/// call answered the honest `needs_takeover`. On macOS 27.2 mouse events
/// posted to the fixture's pid do not reach its canvas while it is in the
/// background, so that answer is what this Mac gives; a silent success
/// (no error, nothing logged) fails.
fn canvas_outcome(landed: bool, e: bool, t: &str, what: &str) -> Outcome {
    if e && honest_needs_takeover(t) {
        return Outcome::Pass(
            "needs_takeover: pid-posted mouse events did not reach the background canvas".into(),
        );
    }
    outcome(landed, e, t, what)
}

/// Runs the cases through the suite's session.
pub fn run(s: &mut Session, r: &mut Report, f: &Fixture) {
    let tools = match s.tools() {
        Ok(t) => t,
        Err(e) => {
            for t in TESTS {
                r.fail(t, format!("tools/list: {e}"));
            }
            return;
        }
    };
    if !listed(&tools, "mac_computer", Some("coordinate")) {
        for t in TESTS {
            r.skip(t, "mac_computer takes no coordinate in this build");
        }
        return;
    }
    let (header, _) = call(s, "mac_context", json!({}));
    if !screen_recording(header.lines().next().unwrap_or_default()) {
        println!("live m3: skipped: {NO_SCREEN_RECORDING}");
        for t in TESTS {
            r.skip(t, NO_SCREEN_RECORDING);
        }
        return;
    }
    let Some(canvas) = f.window("canvas") else {
        for t in TESTS {
            r.fail(t, "the fixture lists no canvas window");
        }
        return;
    };
    let shot = |s: &mut Session, w: &str| {
        call(
            s,
            "mac_computer",
            json!({"action": "screenshot", "window": w}),
        )
    };

    let (t, e) = shot(s, &canvas);
    r.add(
        TESTS[0],
        outcome(
            t.starts_with("Screenshot s") && t.contains("Frame: window points"),
            e,
            &t,
            "no screenshot result",
        ),
    );
    let (t, e) = call(
        s,
        "mac_computer",
        json!({"action": "zoom", "window": canvas, "region": [20, 40, 120, 100]}),
    );
    r.add(
        TESTS[1],
        outcome(
            t.starts_with("Zoom s") && t.contains("(1 px = 0.5 pt)"),
            e,
            &t,
            "no zoom at 2 px per point",
        ),
    );

    // The canvas fills the window's content; (100, 120) is inside it, below
    // the title bar, in window points.
    shot(s, &canvas);
    let (t, e) = call(
        s,
        "mac_computer",
        json!({"action": "left_click", "coordinate": [100, 120]}),
    );
    r.add(
        TESTS[2],
        canvas_outcome(
            canvas_line(f, "click", |l| {
                near(l, 100.0, 120.0) && l.pointer("/value/clicks") == Some(&json!(1))
            }),
            e,
            &t,
            "the canvas logged no click at (100, 120)",
        ),
    );
    let (t, e) = call(
        s,
        "mac_computer",
        json!({"action": "double_click", "coordinate": [150, 140]}),
    );
    r.add(
        TESTS[3],
        canvas_outcome(
            canvas_line(f, "click", |l| {
                near(l, 150.0, 140.0) && l.pointer("/value/clicks") == Some(&json!(2))
            }),
            e,
            &t,
            "the canvas logged no second click",
        ),
    );
    let (t, e) = call(
        s,
        "mac_computer",
        json!({"action": "left_click_drag", "start_coordinate": [60, 80], "coordinate": [200, 160]}),
    );
    r.add(
        TESTS[4],
        canvas_outcome(
            canvas_line(f, "drag", |l| {
                let p = |k: &str, i: usize| {
                    l.pointer(&format!("/value/{k}/{i}"))
                        .and_then(Value::as_f64)
                        .unwrap_or(-1.0)
                };
                (p("from", 0) - 60.0).abs() <= 1.5
                    && (p("from", 1) - 80.0).abs() <= 1.5
                    && (p("to", 0) - 200.0).abs() <= 1.5
                    && (p("to", 1) - 160.0).abs() <= 1.5
            }),
            e,
            &t,
            "the canvas logged no drag from (60, 80) to (200, 160)",
        ),
    );
    let (t, e) = call(
        s,
        "mac_computer",
        json!({"action": "scroll", "coordinate": [120, 120], "scroll_direction": "down", "scroll_amount": 2}),
    );
    r.add(
        TESTS[5],
        if honest_no_change(e, &t) {
            Outcome::Pass("No change: pid-posted scroll did not reach the background canvas".into())
        } else {
            canvas_outcome(
                canvas_line(f, "scroll", |l| {
                    l.pointer("/value/dy")
                        .and_then(Value::as_f64)
                        .is_some_and(|d| d < 0.0)
                }),
                e,
                &t,
                "the canvas logged no downward scroll",
            )
        },
    );

    // The form's Submit button: mac_find gives its center in window points.
    let form = f.window("form");
    match form.as_deref() {
        None => r.fail(TESTS[6], "the fixture lists no form window"),
        Some(w) => {
            let (found, _) = call(
                s,
                "mac_find",
                json!({"window": w, "query": "Submit button"}),
            );
            match point_on(&found, "submit") {
                None => r.fail(
                    TESTS[6],
                    format!("mac_find gave no Submit position: {}", tail(&found, 3)),
                ),
                Some((x, y)) => {
                    shot(s, w);
                    let (t, e) = call(
                        s,
                        "mac_computer",
                        json!({"action": "left_click", "coordinate": [x, y]}),
                    );
                    r.add(
                        TESTS[6],
                        outcome(
                            t.starts_with("Pressed")
                                && f.wait_for(
                                    Duration::from_secs(4),
                                    "action",
                                    "form.submit",
                                    None,
                                ),
                            e,
                            &t,
                            "Submit was not pressed through accessibility",
                        ),
                    );
                }
            }
            let (t, e) = call(
                s,
                "mac_computer",
                json!({"action": "screenshot", "window": w, "marks": true}),
            );
            let m = t
                .lines()
                .find(|l| l.starts_with('[') && l.to_lowercase().contains("cancel"))
                .and_then(|l| l.split_whitespace().nth(2))
                .map(String::from)
                .or_else(|| find_ref(&t, "cancel"));
            match m {
                Some(m) if !e => {
                    let (pt, pe) = call(s, "mac_press", json!({"ref": m}));
                    r.add(
                        TESTS[7],
                        outcome(
                            f.wait_for(Duration::from_secs(4), "action", "form.cancel", None),
                            pe,
                            &pt,
                            "the marked Cancel button was not pressed",
                        ),
                    );
                }
                _ => r.fail(TESTS[7], format!("no mark for Cancel: {}", tail(&t, 4))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_honest_canvas_answer_has_no_retry_line() {
        let off = "Error [needs_takeover]: mouse events posted to Familiar Fixture at (100, 120) changed nothing within 1.5 s; the app may ignore clicks while in the background. Take-over (the real mouse and keyboard) is off in Familiar for Mac (dev)'s settings.\nNext step: do not repeat this call as it was. If a \"Retry with take-over\" line follows, that exact call uses the real mouse and keyboard while the user watches (the user can stop it).";
        assert!(honest_needs_takeover(off));
        let retry = format!("{off}\nRetry with take-over: mac_computer {{}}");
        assert!(!honest_needs_takeover(&retry));
        assert!(matches!(
            canvas_outcome(false, true, off, "x"),
            Outcome::Pass(_)
        ));
        assert!(matches!(
            canvas_outcome(false, false, "Clicked", "x"),
            Outcome::Fail(_)
        ));
        assert!(matches!(
            canvas_outcome(true, false, "Clicked", "x"),
            Outcome::Pass(_)
        ));
    }

    #[test]
    fn reads_positions_and_the_grant() {
        let found = "Found 1 element(s) matching \"Submit\":\n[m13] button \"Submit\" in window \"Fixture Form\" at (612, 401)";
        assert_eq!(point_on(found, "submit"), Some((612.0, 401.0)));
        assert_eq!(point_on(found, "nothing"), None);
        assert!(screen_recording(
            "... Accessibility: granted. Screen Recording: granted."
        ));
        assert!(!screen_recording(
            "... Screen Recording: NOT granted (no screenshots; tree tools work without it)."
        ));
        let l = json!({"value": {"x": 100.4, "y": 119.0}});
        assert!(near(&l, 100.0, 120.0));
        assert!(!near(&l, 110.0, 120.0));
    }
}
