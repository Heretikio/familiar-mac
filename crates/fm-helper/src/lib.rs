//! The helper: `familiar-mac`, the signed helper inside the bundle (DESIGN
//! 2, 5, 20.2), and `familiar-desktop`, the same program under its Linux name
//! (DECISIONS 26). Both binaries (`src/main.rs`, `src/bin/familiar-desktop.rs`)
//! only call [`main`]. `mcp` is the stdio MCP server agents spawn; the other
//! subcommands are the CLI. It links no AX, CoreGraphics, ScreenCaptureKit
//! or AppKit code, no D-Bus on Linux, and never checks grants itself
//! (scripts/lint.sh enforces it).
//!
//! The dispatch below is final; setup, update, doctor and uninstall go to
//! `fm_install::run`.

use std::process::ExitCode;

mod audit;
mod call;
mod cli;
mod link;
// Built on every system so its tests run on the Mac (package 4).
mod link_linux;
mod mcp;
mod pause;
mod quit;
mod selftest;
mod status;
mod tools;
mod version;

/// The usage text, under this system's helper name.
fn usage() -> String {
    USAGE.replacen("familiar-mac", fm_proto::os::HELPER, 1)
}

const USAGE: &str = "usage: familiar-mac <command> [args]

agent:
  mcp                 stdio MCP server (what Claude Code and pi run)
cli:
  call <tool> [json]  call one tool in a one-shot session
  status [--json]     what the running app reports about itself
  quit                ask the app to finish in-flight calls and quit
  pause               pause all agents (like the stop key)
  resume              resume agents (Linux, from a terminal; on the Mac
                      use Resume agents in the menu)
  selftest            background-only check against the running app
  tools --json        the tool list this build ships
  audit [list|show|follow|export]
                      the audit trail, read from disk (audit --help)
  version             version and commit
install:
  setup | update | doctor | uninstall   (see README.md)";

/// The whole program; `argv[0]` does not matter.
pub fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(cmd) = args.next() else {
        eprintln!("{}", usage());
        return ExitCode::from(2);
    };
    let rest: Vec<String> = args.collect();
    let code = match cmd.as_str() {
        "mcp" => mcp::run(&rest),
        "call" => call::run(&rest),
        "status" => status::run(&rest),
        "quit" => quit::run(&rest),
        "pause" => pause::run(&rest, true),
        "resume" => pause::run(&rest, false),
        "selftest" => selftest::run(&rest),
        "tools" => tools::run(&rest),
        "audit" => audit::run(&rest),
        "version" | "--version" | "-V" => version::run(&rest),
        "setup" | "update" | "doctor" | "uninstall" => fm_install::run(&cmd, &rest),
        "help" | "--help" | "-h" => {
            println!("{}", usage());
            0
        }
        other => {
            eprintln!(
                "{}: unknown command {other:?}\n\n{}",
                fm_proto::os::HELPER,
                usage()
            );
            2
        }
    };
    ExitCode::from(code.clamp(0, 255) as u8)
}
