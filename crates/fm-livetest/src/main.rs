//! `fm-livetest`: bundle-level and live tests (DESIGN 15.1, 15.3, 20.5).
//!
//!   fm-livetest bundle [--no-build] [--keep] [-v]
//!       Tests that need no permission: the dev bundle in fake-backend mode
//!       through LaunchServices and the real helper, and the fixture
//!       launched with `open -g -j`.
//!   fm-livetest [live] [--apps] [--record] [--no-build] [--keep] [-v]
//!       The live background suite. It asks the dev app for its own
//!       Accessibility grant and skips every test, with a clear message,
//!       when the grant is missing.
//!
//! It acts only through subprocesses (scripts/bundle.sh, `open`, the
//! helper, fm-ax-probe); it never uses LiveAx, checks grants in its own
//! process, clicks, types, moves the mouse, activates an app or opens
//! System Settings. Everything it writes goes to a scratch folder
//! (`FM_SCRATCH`, else the temp folder), with a scratch HOME and socket.
//!
//!   fm-livetest [live] --takeover [--no-build] [--keep] [-v]
//!       The take-over cases (`src/takeover.rs`): they move the real cursor
//!       and bring the fixture to the front, so every case skips unless
//!       FM_TAKEOVER_LIVE=1 says the person is at the Mac (checked before
//!       anything is built or launched).
//!
//!   fm-livetest [live] --takeover --interrupt [--no-build] [--keep] [-v]
//!       the person stops two slow take-over drags by hand (the stop key, then
//!       moving the mouse); the dev app runs with FM_TAKEOVER_GAP_MS so each
//!       step lasts about 10 s. Also needs FM_TAKEOVER_LIVE=1.
//!
//!   fm-livetest linux [...]
//!       The Linux suite, run on the test machine in the private test session
//!       (`src/linux/`, LINUX-PACKAGES.md package 5).
//!
//! Exit codes: 0 when nothing failed (skips included), 1 when a test
//! failed, 2 for a usage error, 77 when nothing could run at all on this
//! Mac (no signing identity).

mod bundle;
mod ctx;
mod linux;
mod live;
mod mcp;
mod parse;
mod pixels;
mod proc;
mod refused;
mod report;
mod takeover;

use std::process::ExitCode;

use report::{Report, Verdict};

/// Exit code for "skipped, with a message".
pub const EXIT_SKIPPED: u8 = 77;

const USAGE: &str = "usage: fm-livetest bundle [--no-build] [--keep] [-v]
       fm-livetest [live] [--apps] [--record] [--no-build] [--keep] [-v]
       fm-livetest [live] --takeover [--no-build] [--keep] [-v]   (FM_TAKEOVER_LIVE=1, a person present)
       fm-livetest [live] --takeover --interrupt [--no-build] [--keep] [-v]   (same)
       fm-livetest linux [...]";

#[derive(Debug, PartialEq, Eq)]
struct Args {
    mode: Mode,
    apps: bool,
    record: bool,
    takeover: bool,
    interrupt: bool,
    build: bool,
    keep: bool,
    verbose: bool,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Mode {
    Bundle,
    Live,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args {
        mode: Mode::Live,
        apps: false,
        record: false,
        takeover: false,
        interrupt: false,
        build: true,
        keep: false,
        verbose: false,
    };
    for (i, arg) in args.iter().enumerate() {
        match arg.as_str() {
            "bundle" if i == 0 => a.mode = Mode::Bundle,
            "live" if i == 0 => a.mode = Mode::Live,
            "--apps" => a.apps = true,
            "--record" => a.record = true,
            "--takeover" => a.takeover = true,
            "--interrupt" => a.interrupt = true,
            "--no-build" => a.build = false,
            "--keep" => a.keep = true,
            "-v" | "--verbose" => a.verbose = true,
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    if a.mode == Mode::Bundle && (a.apps || a.record || a.takeover) {
        return Err("--apps, --record and --takeover belong to the live suite".into());
    }
    if a.interrupt && !a.takeover {
        return Err("--interrupt goes with --takeover".into());
    }
    if a.takeover && (a.apps || a.record) {
        return Err("--takeover runs on its own, without --apps or --record".into());
    }
    Ok(a)
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.first().map(String::as_str) == Some("linux") {
        return linux::run(&raw[1..]);
    }
    if raw.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let args = match parse_args(&raw) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("fm-livetest: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let what = match (args.mode, args.takeover) {
        (Mode::Bundle, _) => "bundle",
        (Mode::Live, false) => "live",
        (Mode::Live, true) if args.interrupt => "live takeover interrupt",
        (Mode::Live, true) => "live takeover",
    };
    // Without the person at the Mac nothing is built or launched.
    if args.takeover && !takeover::enabled() {
        let mut r = Report::new(true);
        takeover::skip_all(&mut r, args.interrupt);
        println!("{}", r.summary(what));
        return ExitCode::SUCCESS;
    }
    if !ctx::signing_identity_available() {
        println!(
            "{what}: skipped: no Apple Development signing identity on this Mac, so the dev bundle cannot be signed"
        );
        return ExitCode::from(EXIT_SKIPPED);
    }
    let ctx = match ctx::Ctx::new(args.verbose) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("fm-livetest: {e}");
            return ExitCode::from(1);
        }
    };
    let mut r = Report::new(true);
    match ctx.build_bundle(args.build) {
        Ok(()) => r.pass("scripts/bundle.sh --variant dev"),
        Err(e) => {
            r.fail("scripts/bundle.sh --variant dev", e);
        }
    }
    if r.verdict() == Verdict::Ok {
        match args.mode {
            Mode::Bundle => bundle::run(&ctx, &mut r),
            Mode::Live if args.interrupt => takeover::run_interrupt(&ctx, &mut r),
            Mode::Live if refused::enabled() => refused::run(&ctx, &mut r),
            Mode::Live if args.takeover => takeover::run(&ctx, &mut r),
            Mode::Live => live::run(
                &ctx,
                &mut r,
                &live::Options {
                    apps: args.apps,
                    record: args.record,
                },
            ),
        }
    }
    println!("{}", r.summary(what));
    ctx.cleanup(args.keep);
    match r.verdict() {
        Verdict::Ok => ExitCode::SUCCESS,
        Verdict::Failed => ExitCode::from(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &[&str]) -> Result<Args, String> {
        parse_args(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn modes_and_flags() {
        let a = p(&[]).unwrap();
        assert_eq!(a.mode, Mode::Live);
        assert!(a.build && !a.apps && !a.record);
        let a = p(&["bundle", "--no-build", "--keep", "-v"]).unwrap();
        assert_eq!(a.mode, Mode::Bundle);
        assert!(!a.build && a.keep && a.verbose);
        let a = p(&["--apps", "--record"]).unwrap();
        assert_eq!(a.mode, Mode::Live);
        assert!(a.apps && a.record);
        assert!(p(&["bundle", "--apps"]).is_err());
        assert!(p(&["--frobnicate"]).is_err());
        assert!(p(&["--apps", "bundle"]).is_err(), "the mode comes first");
        let a = p(&["live", "--takeover"]).unwrap();
        assert!(a.takeover && a.mode == Mode::Live);
        assert!(p(&["bundle", "--takeover"]).is_err());
        assert!(p(&["--takeover", "--apps"]).is_err());
        let a = p(&["live", "--takeover", "--interrupt"]).unwrap();
        assert!(a.takeover && a.interrupt);
        assert!(p(&["--interrupt"]).is_err(), "--interrupt needs --takeover");
    }

    #[test]
    fn the_no_grant_message_is_exact() {
        assert_eq!(
            live::NO_GRANT,
            "Familiar for Mac (dev) has no Accessibility grant: grant it from its menu bar onboarding, then rerun"
        );
    }
}
