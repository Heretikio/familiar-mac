//! `familiar-mac selftest` (`familiar-desktop selftest` on Linux): a
//! background-only check against the running app (starting it when
//! needed). The context tool must answer (on the Mac it must list Finder);
//! when the fixture app runs, the read tool must read it. Nothing is
//! pressed or typed.

use fm_proto::os::{HELPER, Os, PRODUCT, tool};
use fm_proto::paths::FIXTURE_BUNDLE_ID;
use serde_json::json;

use crate::cli::{self, CliSession};

/// Whether the context tool's answer passes on `os`, and the line saying
/// what was checked: on the Mac Finder is always running; Linux has no
/// app that always is, so an answer without an error passes.
pub fn context_ok(os: Os, text: &str, is_error: bool) -> (bool, String) {
    let name = fm_proto::os::listed_tool_on(os, "mac_context");
    match os {
        Os::Mac => (
            !is_error && text.contains("Finder"),
            format!("{name} lists Finder"),
        ),
        Os::Linux => (!is_error, format!("{name} answers")),
    }
}

pub fn run(args: &[String]) -> i32 {
    if !args.is_empty() {
        eprintln!("usage: {HELPER} selftest");
        return 2;
    }
    let mut s = match CliSession::open(true) {
        Ok(s) => s,
        Err(b) => {
            let (target, e) = *b;
            println!("FAIL connect: {}", cli::link_error_text(&target, &e, true));
            return 1;
        }
    };
    println!(
        "ok   connected to {PRODUCT} {} (session {})",
        s.ack.app_version, s.ack.session
    );
    let mut failed = false;
    let (text, is_error) = cli::call_tool(&mut s, &tool("context"), json!({}));
    let (ok, what) = context_ok(Os::CURRENT, &text, is_error);
    if ok {
        println!("ok   {what}");
    } else {
        failed = true;
        println!("FAIL expected: {what}\n{}", indent(&text));
    }
    let read = tool("read");
    if !is_error && text.contains(FIXTURE_BUNDLE_ID) {
        let (t, e) = cli::call_tool(&mut s, &read, json!({"app": FIXTURE_BUNDLE_ID}));
        if e {
            failed = true;
            println!("FAIL {read} the fixture:\n{}", indent(&t));
        } else {
            println!("ok   {read} the fixture");
        }
    } else {
        println!("skip {read} the fixture: Familiar Fixture is not running");
    }
    if failed {
        println!("selftest: FAILED");
        1
    } else {
        println!("selftest: ok");
        0
    }
}

fn indent(s: &str) -> String {
    s.lines()
        .map(|l| format!("     {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_needs_no_finder_and_says_desktop_context() {
        let (ok, what) = context_ok(Os::Linux, "Apps: Text Editor (frontmost)", false);
        assert!(ok);
        assert_eq!(what, "desktop_context answers");
        assert!(!context_ok(Os::Linux, "Error [internal]", true).0);
        let (ok, what) = context_ok(Os::Mac, "Apps: TextEdit", false);
        assert!(!ok);
        assert_eq!(what, "mac_context lists Finder");
        assert!(context_ok(Os::Mac, "Apps: Finder (frontmost)", false).0);
    }
}
