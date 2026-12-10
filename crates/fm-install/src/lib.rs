//! setup, update, doctor and uninstall (DESIGN 14, 20.6), called by the helper
//! as `fm_install::run(cmd, args)`.
//!
//! Every effect goes through a small trait in [`sys`] (subprocesses, files,
//! the Trash, the clock, the console) so the tests in this crate run the same
//! code with the fakes in [`fake`] against a scratch `HOME`. Paths come from
//! [`fm_proto::paths::Env`] and follow `HOME`. Nothing here checks a grant
//! itself, prints a certificate hash, or installs anything system-wide.

use std::path::{Path, PathBuf};

pub mod appstatus;
pub mod bridgecheck;
pub mod browser;
pub mod buildinfo;
pub mod ctx;
pub mod doctor;
pub mod dr;
pub mod fake;
pub mod first_grant;
pub mod identity;
pub mod install;
// Built on every system so its tests run on the Mac (package 4); only the
// two Linux system calls in `linux::sys` are Linux only.
pub mod linux;
pub mod lsreg;
pub mod make;
pub mod register;
pub mod setup;
pub mod sys;
pub mod time;
pub mod uninstall;
pub mod update;

use ctx::{CLAUDE_ENV, Ctx, find_program};
use fm_proto::paths::Env;
use sys::{RealClock, RealConsole, RealFs, RealRunner, RealTrash};

/// The commands this crate owns.
pub const COMMANDS: &[&str] = &["setup", "update", "doctor", "uninstall"];

/// Exit code when nothing was applied (no terminal to ask, or the person said no).
pub const EXIT_NOT_APPLIED: i32 = 3;
/// Exit code for bad arguments.
pub const EXIT_USAGE: i32 = 2;

/// Options shared by the four commands; each accepts the ones its usage lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Opts {
    /// The checkout (the entry script passes `--repo <checkout>`).
    pub repo: Option<PathBuf>,
    pub yes: bool,
    pub dry_run: bool,
    pub identity: Option<String>,
    pub json: bool,
    pub accept_regrant: bool,
    pub purge: bool,
    /// setup: do not wait for the Accessibility grant (kept for older
    /// scripts: setup waits only at a terminal anyway).
    pub no_wait: bool,
    /// setup: run the browser product's setup without asking (kept for
    /// older scripts: --yes covers it).
    pub with_browser: bool,
}

pub fn usage(cmd: &str) -> &'static str {
    match cmd {
        "setup" => {
            "usage: familiar-mac setup [--yes] [--dry-run]\n  --yes      answer yes to every question (for scripts and agents)\n  --dry-run  show what would change, change nothing\n  rarely needed: --identity \"<name>\" (several signing identities), --accept-regrant (install a build signed differently without a terminal to ask)"
        }
        "update" => {
            "usage: familiar-mac update [--yes] [--dry-run]\n  --yes      answer yes to every question (for scripts and agents)\n  --dry-run  show what would change, change nothing\n  rarely needed: --identity \"<name>\", --accept-regrant"
        }
        "doctor" => "usage: familiar-mac doctor [--json]",
        "uninstall" => "usage: familiar-mac uninstall [--yes] [--dry-run] [--purge]",
        _ => "usage: familiar-mac setup | update | doctor | uninstall",
    }
}

/// Parses `args` for `cmd`.
pub fn parse_opts(cmd: &str, args: &[String]) -> Result<Opts, String> {
    let allowed: &[&str] = match cmd {
        "setup" => &[
            "--repo",
            "--yes",
            "--dry-run",
            "--identity",
            "--accept-regrant",
            "--no-wait",
            "--with-browser",
        ],
        "update" => &[
            "--repo",
            "--yes",
            "--dry-run",
            "--identity",
            "--accept-regrant",
        ],
        "doctor" => &["--repo", "--json"],
        "uninstall" => &["--repo", "--yes", "--dry-run", "--purge"],
        other => return Err(format!("unknown command {other:?}")),
    };
    let mut o = Opts::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        if !allowed.contains(&flag) {
            return Err(format!("{cmd}: unknown option {a:?}"));
        }
        let mut value = || {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("{cmd}: {flag} needs a value"))
        };
        match flag {
            "--repo" => o.repo = Some(PathBuf::from(value()?)),
            "--identity" => o.identity = Some(value()?),
            "--yes" => o.yes = true,
            "--dry-run" => o.dry_run = true,
            "--json" => o.json = true,
            "--accept-regrant" => o.accept_regrant = true,
            "--purge" => o.purge = true,
            "--no-wait" => o.no_wait = true,
            "--with-browser" => o.with_browser = true,
            _ => unreachable!("checked against the allowed list"),
        }
    }
    Ok(o)
}

/// Runs one command with the real system. Returns the process exit code.
pub fn run(cmd: &str, args: &[String]) -> i32 {
    let opts = match parse_opts(cmd, args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("familiar-mac {e}\n{}", usage(cmd));
            return EXIT_USAGE;
        }
    };
    let env = Env::from_process();
    let (runner, fs, trash, clock, con) = (RealRunner, RealFs, RealTrash, RealClock, RealConsole);
    let mut ctx = Ctx::new(env, &runner, &fs, &trash, &clock, &con);
    let path = std::env::var("PATH").ok();
    ctx.claude = locate_claude(
        &ctx.env.home,
        std::env::var(CLAUDE_ENV).ok(),
        path.as_deref(),
    );
    ctx.browser_dir = std::env::var_os(browser::DIR_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    ctx.chained = std::env::var_os(ctx::CHAINED_ENV).is_some_and(|v| !v.is_empty());
    ctx.cargo = find_program(
        "cargo",
        path.as_deref(),
        &[ctx.env.home.join(".cargo").join("bin")],
    );
    dispatch(&ctx, cmd, &opts)
}

/// The `claude` binary: FAMILIAR_MAC_CLAUDE when set, else PATH, else the
/// usual install folders under the home folder.
pub fn locate_claude(home: &Path, named: Option<String>, path: Option<&str>) -> Option<PathBuf> {
    if let Some(n) = named.filter(|n| !n.is_empty()) {
        return Some(PathBuf::from(n));
    }
    find_program(
        "claude",
        path,
        &[
            home.join(".local").join("bin"),
            home.join(".claude").join("local"),
        ],
    )
}

/// Runs a command against any context (the tests' fakes or the real system).
#[cfg(target_os = "macos")]
pub fn dispatch(ctx: &Ctx, cmd: &str, opts: &Opts) -> i32 {
    match cmd {
        "setup" => setup::run(ctx, opts),
        "update" => update::run(ctx, opts),
        "doctor" => doctor::run(ctx, opts.repo.as_deref(), opts.json),
        "uninstall" => uninstall::run(ctx, opts),
        other => {
            eprintln!("familiar-mac: unknown command {other:?}");
            EXIT_USAGE
        }
    }
}

/// Linux: the same four commands, built by package 4 (LINUX-PACKAGES.md).
#[cfg(target_os = "linux")]
pub fn dispatch(ctx: &Ctx, cmd: &str, opts: &Opts) -> i32 {
    linux::dispatch(ctx, cmd, opts)
}

/// 0 when no line asks the person to act, else 1.
pub(crate) fn finish(ctx: &Ctx) -> i32 {
    if ctx.any(&["todo", "fail"]) { 1 } else { 0 }
}

/// A build signed differently from the installed one (the DR guard refused
/// it): at a terminal, asks whether to install it anyway instead of making
/// the person run the command again with `--accept-regrant`. Without a terminal
/// the refusal stands.
pub(crate) fn ask_regrant(ctx: &Ctx, guard: dr::Guard) -> dr::Guard {
    let dr::Guard::Refused { .. } = &guard else {
        return guard;
    };
    if !ctx.con.interactive() {
        return guard;
    }
    ctx.say(
        "warn",
        "this build is signed differently from the installed one, so macOS will treat it as a new app: Accessibility (and Screen Recording, if it was on) must be switched on again",
    );
    if ctx
        .con
        .ask_yes("Install it anyway and switch them on again afterwards? [Y/n] ")
    {
        dr::Guard::Regrant {
            rows: dr::regrant_rows(),
        }
    } else {
        guard
    }
}

/// Shows the plan and, unless `--yes` or `--dry-run`, asks `[Y/n]`.
/// Returns false when nothing should be applied (the caller exits 3).
pub(crate) fn confirm(ctx: &Ctx, cmd: &str, plan: &[String], o: &Opts) -> bool {
    ctx.con.out(&format!("familiar-mac {cmd} will:"));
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
            &format!(
                "nothing was changed. Run ./familiar-mac {cmd} --yes to apply, or --dry-run to see each step."
            ),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn options() {
        let o = parse_opts(
            "setup",
            &a(&[
                "--repo",
                "/r",
                "--identity=Apple Development: X (Y)",
                "--yes",
                "--dry-run",
            ]),
        )
        .unwrap();
        assert_eq!(o.repo.as_deref(), Some(Path::new("/r")));
        assert_eq!(o.identity.as_deref(), Some("Apple Development: X (Y)"));
        assert!(o.yes && o.dry_run);
        assert!(parse_opts("doctor", &a(&["--yes"])).is_err());
        assert!(parse_opts("update", &a(&["--identity"])).is_err());
        assert!(
            parse_opts("uninstall", &a(&["--purge", "--repo", "/r"]))
                .unwrap()
                .purge
        );
        assert!(parse_opts("doctor", &a(&["--json"])).unwrap().json);
    }

    #[test]
    fn claude_location() {
        let home = Path::new("/nonexistent-home");
        assert_eq!(
            locate_claude(home, Some("/x/recorder".into()), None),
            Some(PathBuf::from("/x/recorder"))
        );
        assert_eq!(locate_claude(home, None, Some("/nonexistent")), None);
    }

    #[test]
    fn unknown_option_is_a_usage_error() {
        assert_eq!(run("doctor", &a(&["--bogus"])), EXIT_USAGE);
    }
}
