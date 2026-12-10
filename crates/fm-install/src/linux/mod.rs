//! setup, update, doctor and uninstall on Linux (LINUX-VIABILITY 4.8).
//! Package 4 owns everything under `src/linux/` (LINUX-PACKAGES.md).
//!
//! An install is two static binaries in `~/.local/lib/familiar`
//! ([`layout`]), copied from a build folder made on the Mac by
//! `scripts/build-linux.sh` ([`install`]); two systemd user units that are
//! never enabled ([`units`]); a link in `~/.local/bin`; `build.json` in
//! `~/.config/familiar/linux` ([`record`]); and the `familiar-desktop` entry
//! in Claude Code and pi ([`register`], the Mac's rules and backups). Doctor
//! ([`doctor`]) explains the accessibility bus, the session and
//! `GNOME_ACCESSIBILITY=1` for Firefox ([`probe`]). Setup leaves
//! `toolkit-accessibility` alone (LINUX-SPIKES spike 3).
//!
//! Every effect goes through the traits of [`crate::sys`], and the session
//! comes in as a [`probe::Session`], so the tests in [`tests`] run all of
//! this on the Mac against a scratch `HOME` and `XDG_RUNTIME_DIR`.

use crate::ctx::Ctx;
use crate::{EXIT_USAGE, Opts};

pub mod doctor;
pub mod install;
pub mod layout;
pub mod probe;
pub mod record;
pub mod register;
pub mod setup;
pub mod sys;
pub mod uninstall;
pub mod units;
pub mod update;

#[cfg(test)]
pub(crate) mod tests;

use layout::{HELPER, Layout};
use probe::Session;

/// Exit code for a command this build does not have (kept for callers of
/// the scaffold; every command is built now).
pub const EXIT_NOT_BUILT: i32 = 4;

/// Runs one of [`crate::COMMANDS`] on Linux with this process's session.
pub fn dispatch(ctx: &Ctx, cmd: &str, opts: &Opts) -> i32 {
    run(ctx, &Session::from_process(), cmd, opts)
}

/// [`dispatch`] with the session given (the tests' own).
pub fn run(ctx: &Ctx, s: &Session, cmd: &str, opts: &Opts) -> i32 {
    let l = Layout::of(&ctx.env);
    match cmd {
        "setup" => setup::run(ctx, s, &l, opts),
        "update" => update::run(ctx, s, &l, opts),
        "doctor" => doctor::run(ctx, s, &l, opts.json),
        "uninstall" => uninstall::run(ctx, &l, opts),
        other => {
            eprintln!("{HELPER}: unknown command {other:?}");
            EXIT_USAGE
        }
    }
}

/// The ordinary folders setup and the daemon write into and may have to
/// create: `~/.local` with `lib`, `bin` and `state`, `~/.cache`, and
/// `~/.config` with `systemd/user`. Setup records the ones that did not
/// exist yet, and uninstall removes those again when they are empty.
pub(crate) fn standard_dirs(l: &Layout) -> Vec<std::path::PathBuf> {
    let local = l.home.join(".local");
    let config = l.home.join(".config");
    vec![
        local.join("lib"),
        local.join("bin"),
        local.join("state"),
        local,
        l.home.join(".cache"),
        l.units_dir.clone(),
        config.join("systemd"),
        config,
    ]
}

/// Says which Mac-only options this command ignores (nothing is signed on
/// Linux, so there is no identity and no grant to keep).
pub(crate) fn ignored_options(ctx: &Ctx, o: &Opts) {
    if o.identity.is_some() {
        ctx.say("skip", "--identity: not used on Linux (nothing is signed)");
    }
    if o.accept_regrant {
        ctx.say(
            "skip",
            "--accept-regrant: not used on Linux (there is no grant to keep)",
        );
    }
}

/// Shows the plan and, unless `--yes` or `--dry-run`, asks `[Y/n]`.
/// Returns false when nothing should be applied (the caller exits 3).
pub(crate) fn confirm(ctx: &Ctx, cmd: &str, plan: &[String], o: &Opts) -> bool {
    ctx.con.out(&format!("{HELPER} {cmd} will:"));
    for (i, step) in plan.iter().enumerate() {
        ctx.con.out(&format!("  {}. {step}", i + 1));
    }
    if o.dry_run {
        ctx.say(
            "dry",
            &format!("a dry run: these lines show what {cmd} would do; nothing is written."),
        );
        return true;
    }
    if o.yes {
        return true;
    }
    if !ctx.con.interactive() {
        ctx.say(
            "dry",
            &format!("nothing was changed. Run {HELPER} {cmd} --yes to apply, or --dry-run to see each step."),
        );
        return false;
    }
    if ctx.con.ask_yes("Go ahead? [Y/n] ") {
        true
    } else {
        ctx.say("dry", "nothing was changed.");
        false
    }
}
