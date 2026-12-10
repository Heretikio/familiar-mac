//! `FM_LIVE_REFUSED_CLOSE=1 fm-livetest live`: closing a window of an
//! always-refused app (Keychain Access) through the narrow close path
//! (DECISIONS 28). It opens Keychain Access in the background, so it runs
//! only when asked.

use std::time::Duration;

use serde_json::json;

use crate::ctx::{Ctx, Launch, tail};
use crate::mcp::Session;
use crate::report::{Report, expect};

/// The variable that asks for this case.
pub const ENV: &str = "FM_LIVE_REFUSED_CLOSE";
const NAME: &str = "live: close a window of an always-refused app (Keychain Access)";
const APP: &str = "/System/Library/CoreServices/Applications/Keychain Access.app";

/// Whether the case was asked for.
pub fn enabled() -> bool {
    std::env::var(ENV).is_ok_and(|v| v == "1")
}

fn call(s: &mut Session, tool: &str, args: serde_json::Value) -> (String, bool) {
    s.call(tool, args, Duration::from_secs(60))
        .unwrap_or_else(|e| (format!("Error [harness]: {e}\nNext step: none"), true))
}

/// The window refs (`w123`) on the lines of `text` that name `app`.
fn window_refs(text: &str, app: &str) -> Vec<String> {
    let mut out = Vec::new();
    // The app's header line and its indented window lines below it.
    let mut inside = false;
    let mut lines = Vec::new();
    for l in text.lines() {
        if !l.starts_with(' ') {
            inside = l.contains(app);
        }
        if inside {
            lines.push(l);
        }
    }
    for line in lines {
        for word in line.split(|c: char| !c.is_ascii_alphanumeric()) {
            if !line.contains("off-screen")
                && word.len() > 1
                && word.starts_with('w')
                && word[1..].chars().all(|c| c.is_ascii_digit())
                && !out.iter().any(|o| o == word)
            {
                out.push(word.to_string());
            }
        }
    }
    out
}

/// Runs the case.
pub fn run(ctx: &Ctx, r: &mut Report) {
    let app = match ctx.launch_app(None) {
        Ok(a) => a,
        Err(Launch::Stub(c)) => {
            r.skip(NAME, format!("{c} is still a stub"));
            return;
        }
        Err(Launch::Failed(m)) => {
            r.fail(NAME, format!("launch the dev app: {m}"));
            return;
        }
    };
    if crate::live::grant(ctx, r) == Some(true) {
        case(ctx, r);
    }
    ctx.stop_app(&app);
}

fn case(ctx: &Ctx, r: &mut Report) {
    let opened = std::process::Command::new("/usr/bin/open")
        .args(["-g", "-a", APP])
        .status();
    if !opened.is_ok_and(|s| s.success()) {
        r.fail(NAME, "could not open Keychain Access");
        return;
    }
    std::thread::sleep(Duration::from_secs(2));
    // Opened in the background it shows no window: reopen asks for its
    // main window without bringing it forward.
    let _ = std::process::Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "tell application id \"com.apple.keychainaccess\" to reopen",
        ])
        .status();
    std::thread::sleep(Duration::from_secs(2));
    let mut s = match Session::start(&ctx.helper, &ctx.env()) {
        Ok(s) => s,
        Err(e) => {
            r.fail(NAME, format!("mcp session: {e}"));
            return;
        }
    };
    if let Err(e) = s.initialize() {
        r.fail(NAME, format!("mcp initialize: {e}"));
        return;
    }
    let (ctx_text, _) = call(&mut s, "mac_context", json!({}));
    let refs = window_refs(&ctx_text, "Keychain Access");
    println!("{NAME}: mac_context lists {refs:?}");
    for l in ctx_text
        .lines()
        .filter(|l| l.to_lowercase().contains("keychain"))
    {
        println!("{NAME}: context line: {l}");
    }
    let Some(w) = refs.first() else {
        r.fail(
            NAME,
            format!(
                "mac_context lists no Keychain Access window: {}",
                tail(&ctx_text, 6)
            ),
        );
        return;
    };
    let (t, e) = call(
        &mut s,
        "mac_window",
        json!({"window": w, "action": "close"}),
    );
    println!("{NAME}: {}", tail(&t, 6));
    // A window the app does not show to accessibility (a system-hosted
    // dialog) cannot be closed: the honest answer passes too.
    let honest =
        t.starts_with("Error [window_not_found]") && t.contains("only the user can answer");
    r.add(
        NAME,
        expect(!e || honest, format!("close {w}: {}", tail(&t, 6))),
    );
    let _ = std::process::Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "tell application id \"com.apple.keychainaccess\" to quit",
        ])
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_refs_are_read_from_the_app_lines() {
        let t = "Keychain Access (com.apple.keychainaccess) pid:4 refused: x\n  w4691 refused: y\n  w4700\nFinder pid:5\n  w12 z";
        assert_eq!(window_refs(t, "Keychain Access"), vec!["w4691", "w4700"]);
    }
}
