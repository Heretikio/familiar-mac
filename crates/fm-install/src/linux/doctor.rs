//! `familiar-desktop doctor [--json]` (LINUX-VIABILITY 4.8): the session,
//! the accessibility bus and setting, at-spi2-core, Firefox, the install,
//! the units, the daemon and the two MCP entries. Read only: it writes no
//! file, starts no unit, never starts `claude`, and asks the daemon about
//! itself only when systemd says it is already running (a connection to the
//! socket would start it).
//!
//! The report is [`crate::doctor::Check`] lines, printed by
//! [`crate::doctor::report`] like the Mac's.

use std::os::unix::fs::PermissionsExt;

use crate::ctx::Ctx;
use crate::doctor::{Check, report};
use crate::sys::Cmd;

use super::layout::{BINARIES, HELPER, Layout, PRODUCT, SERVER, SERVICE_UNIT, SOCKET_UNIT};
use super::probe::{self, ATSPI_TESTED, GNOME_ACCESSIBILITY, Session};
use super::record;
use super::register;
use super::units::{self, UNITS, UnitState};

fn pass(name: &str, detail: impl Into<String>) -> Check {
    Check {
        name: name.into(),
        ok: true,
        warn: false,
        detail: detail.into(),
        hint: None,
    }
}

fn fail(name: &str, detail: impl Into<String>, hint: impl Into<String>) -> Check {
    Check {
        name: name.into(),
        ok: false,
        warn: false,
        detail: detail.into(),
        hint: Some(hint.into()),
    }
}

fn warn(name: &str, detail: impl Into<String>, hint: impl Into<String>) -> Check {
    Check {
        ok: true,
        warn: true,
        ..fail(name, detail, hint)
    }
}

/// The hint for apps that are not GTK, LibreOffice or Firefox. Untested:
/// none of them is on the test machine (LINUX-SPIKES).
pub const OTHER_TOOLKITS: &str = "Chromium and Electron apps: start them with --force-renderer-accessibility; Qt apps: QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1 (both untested)";

pub fn check_session_type(s: &Session) -> Check {
    match s.session_type.as_deref() {
        Some("wayland") => pass("session_type", "Wayland"),
        Some("x11") => warn(
            "session_type",
            "an X11 session: Familiar for Linux is built and tested on Wayland",
            "reading and pressing through accessibility work the same; window positions are untested on X11. Log in with the Wayland session when you can",
        ),
        other => warn(
            "session_type",
            format!(
                "not inside a desktop session (XDG_SESSION_TYPE is {})",
                other.unwrap_or("not set")
            ),
            "run doctor from a terminal inside the GNOME session: the checks of the accessibility bus need it",
        ),
    }
}

pub fn check_desktop(s: &Session) -> Check {
    if s.is_gnome() {
        return pass(
            "desktop",
            format!("GNOME ({})", s.desktop.as_deref().unwrap_or("")),
        );
    }
    warn(
        "desktop",
        format!(
            "{} is not GNOME: the first version of {PRODUCT} supports GNOME only",
            s.desktop
                .as_deref()
                .unwrap_or("an unnamed desktop (XDG_CURRENT_DESKTOP is not set)")
        ),
        "GTK and LibreOffice apps may still read and act through accessibility; menus through GTK actions and the refused list of system dialogs are written for GNOME",
    )
}

pub fn check_runtime_dir(s: &Session, l: &Layout) -> Check {
    match &s.runtime_dir {
        Some(_) => pass(
            "runtime_dir",
            format!("the socket is {}", l.socket.display()),
        ),
        None => fail(
            "runtime_dir",
            "XDG_RUNTIME_DIR is not set, so there is no private folder for the socket",
            "log in through the desktop (or an ssh session with systemd-logind), which sets it",
        ),
    }
}

pub fn check_bus(ctx: &Ctx) -> Check {
    match probe::a11y_bus(ctx) {
        Ok(addr) => pass("accessibility_bus", format!("answers ({addr})")),
        Err(why) => fail(
            "accessibility_bus",
            format!("the accessibility bus does not answer ({why})"),
            "the bus comes with at-spi2-core, which GNOME always installs: run doctor inside the desktop session; if it still fails, check: systemctl --user status at-spi-dbus-bus.service",
        ),
    }
}

pub fn check_setting(ctx: &Ctx) -> Check {
    match probe::a11y_enabled(ctx) {
        Some(true) => pass("accessibility_setting", "toolkit-accessibility is on"),
        Some(false) => pass(
            "accessibility_setting",
            "toolkit-accessibility is off, and stays off: GTK 4 and LibreOffice apps are on the bus without it, and Firefox needs GNOME_ACCESSIBILITY=1 instead (see the firefox line)",
        ),
        None => pass(
            "accessibility_setting",
            "toolkit-accessibility could not be read (no gsettings, no answer on the bus); Familiar does not need it on",
        ),
    }
}

pub fn check_atspi(ctx: &Ctx) -> Check {
    let (a, b, c) = ATSPI_TESTED;
    let tested = format!("{a}.{b}.{c}");
    let Some(v) = probe::atspi_version(ctx) else {
        return pass(
            "at_spi2_core",
            "version unknown (neither rpm nor dpkg knows the package at-spi2-core)",
        );
    };
    match probe::parse_version(&v) {
        Some(n) if n >= ATSPI_TESTED => pass("at_spi2_core", v),
        _ => warn(
            "at_spi2_core",
            format!("{v} is older than {tested}, the version {PRODUCT} is tested with"),
            "it may work; if reading an app fails, update the system (at-spi2-core comes with it)",
        ),
    }
}

pub fn check_firefox(ctx: &Ctx, s: &Session, l: &Layout) -> Check {
    let session_wide = probe::environment_d_setting(ctx, l);
    let ffs = probe::firefoxes(ctx, &s.proc_root);
    let how = format!(
        "start Firefox with {GNOME_ACCESSIBILITY}=1 in its environment (Familiar does that for Firefox it opens itself), or set it once for the whole session: put the line {GNOME_ACCESSIBILITY}=1 in {} and log in again",
        l.tilde(&l.environment_d.join("familiar.conf"))
    );
    let blind: Vec<String> = ffs
        .iter()
        .filter(|f| !f.accessible)
        .map(|f| f.pid.to_string())
        .collect();
    if !blind.is_empty() {
        return warn(
            "firefox",
            format!(
                "Firefox is running without {GNOME_ACCESSIBILITY}=1 (pid {}): Familiar cannot read its pages until it is restarted with it",
                blind.join(", ")
            ),
            how,
        );
    }
    let set = match &session_wide {
        Some(p) => format!(
            "; {} sets {GNOME_ACCESSIBILITY}=1 for the session",
            l.tilde(p)
        ),
        None => String::new(),
    };
    if ffs.is_empty() {
        let detail = match &session_wide {
            Some(_) => format!("not running{set}"),
            None => format!(
                "not running; Familiar starts it with {GNOME_ACCESSIBILITY}=1, and a Firefox you start yourself needs it in its environment to be read"
            ),
        };
        return pass("firefox", detail);
    }
    pass(
        "firefox",
        format!("running with {GNOME_ACCESSIBILITY}=1: its pages can be read{set}"),
    )
}

pub fn check_other_toolkits() -> Check {
    pass("other_apps", OTHER_TOOLKITS)
}

fn is_exec(p: &std::path::Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

pub fn check_installed(ctx: &Ctx, l: &Layout) -> Check {
    let missing: Vec<&str> = BINARIES
        .iter()
        .copied()
        .filter(|b| !is_exec(&l.install_dir.join(b)))
        .collect();
    if !missing.is_empty() {
        return fail(
            "installed",
            format!(
                "{PRODUCT} is not installed ({} missing in {})",
                missing.join(" and "),
                l.tilde(&l.install_dir)
            ),
            format!(
                "copy a build here (scripts/build-linux.sh on the Mac), then run its {HELPER} setup"
            ),
        );
    }
    let out = ctx.run(Cmd::new(l.helper.to_string_lossy()).arg("version"));
    let running = record::parse_version_line(&out.stdout);
    let recorded = record::read(ctx, l);
    match (running, recorded) {
        (Some((v, c)), Ok(Some(r))) if r.commit == c && r.version == v => pass(
            "installed",
            format!("{HELPER} {v} (commit {c}) in {}", l.tilde(&l.install_dir)),
        ),
        (Some((v, c)), Ok(Some(r))) => fail(
            "installed",
            format!(
                "{} holds {v} (commit {c}) but build.json records {} (commit {})",
                l.tilde(&l.install_dir),
                r.version,
                r.commit
            ),
            format!("run {HELPER} setup again from the build folder"),
        ),
        (Some((v, c)), Ok(None)) => fail(
            "installed",
            format!(
                "{v} (commit {c}) is in place but {} is missing",
                l.tilde(&l.build_json)
            ),
            format!("run {HELPER} setup again from the build folder"),
        ),
        (_, Err(e)) => fail(
            "installed",
            e,
            format!("run {HELPER} setup again to rewrite it"),
        ),
        (None, _) => fail(
            "installed",
            format!(
                "{} version did not answer ({})",
                l.tilde(&l.helper),
                out.first_error_line()
            ),
            format!("copy a fresh build and run its {HELPER} setup"),
        ),
    }
}

pub fn check_units(ctx: &Ctx, l: &Layout) -> Check {
    let mut wrong = Vec::new();
    for (name, text) in UNITS {
        match units::state(ctx, l, name, text) {
            UnitState::Same => {}
            UnitState::Missing => wrong.push(format!("{name} is missing")),
            UnitState::Different => wrong.push(format!("{name} differs from this build's")),
        }
    }
    if wrong.is_empty() {
        pass(
            "units",
            format!(
                "{SOCKET_UNIT} and {SERVICE_UNIT} in {}",
                l.tilde(&l.units_dir)
            ),
        )
    } else {
        fail(
            "units",
            wrong.join("; "),
            format!("run {HELPER} setup again: it writes both units (never enabled)"),
        )
    }
}

pub fn check_socket(ctx: &Ctx) -> Check {
    match units::is_active(ctx, SOCKET_UNIT).as_deref() {
        Some("active") => pass("socket", format!("{SOCKET_UNIT} is listening")),
        Some("failed") => fail(
            "socket",
            format!("{SOCKET_UNIT} failed"),
            format!(
                "see journalctl --user -u {SOCKET_UNIT}, then: systemctl --user restart {SOCKET_UNIT}"
            ),
        ),
        Some(state) => pass(
            "socket",
            format!("{SOCKET_UNIT} is {state}; the helper starts it on the first call"),
        ),
        None => warn(
            "socket",
            "systemctl --user did not answer",
            "the units need a systemd user manager; run doctor inside the desktop session",
        ),
    }
}

pub fn check_daemon(ctx: &Ctx, l: &Layout) -> Check {
    match units::is_active(ctx, SERVICE_UNIT).as_deref() {
        Some("active") => {
            let o = ctx.run(Cmd::new(l.helper.to_string_lossy()).args(["status", "--json"]));
            if o.ok() {
                let v = crate::appstatus::parse(&o.stdout)
                    .ok()
                    .and_then(|s| s.version);
                pass(
                    "daemon",
                    match v {
                        Some(v) => format!("running and answering ({v})"),
                        None => "running and answering".to_string(),
                    },
                )
            } else {
                fail(
                    "daemon",
                    format!("running, but it does not answer ({})", o.first_error_line()),
                    format!(
                        "see journalctl --user -u {SERVICE_UNIT}; restart it with: systemctl --user restart {SERVICE_UNIT}"
                    ),
                )
            }
        }
        Some("failed") => fail(
            "daemon",
            format!("{SERVICE_UNIT} failed"),
            format!("see journalctl --user -u {SERVICE_UNIT}; the next call starts it again"),
        ),
        Some(state) => pass(
            "daemon",
            format!("not running ({state}); it starts on the first call"),
        ),
        None => pass("daemon", "unknown (systemctl --user did not answer)"),
    }
}

pub fn check_claude(ctx: &Ctx, l: &Layout) -> Check {
    match register::claude_ok(ctx, l) {
        Ok(Some(true)) => pass(
            "claude_code",
            format!("\"{SERVER}\" runs {}", l.tilde(&l.helper)),
        ),
        Ok(Some(false)) => fail(
            "claude_code",
            format!("\"{SERVER}\" is registered with another command or timeout"),
            format!("run {HELPER} setup again"),
        ),
        Ok(None) if ctx.claude.is_none() => pass("claude_code", "Claude Code is not installed"),
        Ok(None) => fail(
            "claude_code",
            format!("no \"{SERVER}\" entry"),
            format!("run {HELPER} setup again"),
        ),
        Err(e) => fail("claude_code", e, "fix ~/.claude.json, then run setup again"),
    }
}

pub fn check_pi(ctx: &Ctx, l: &Layout) -> Check {
    if !ctx.fs.is_dir(&ctx.pi_dir()) {
        return pass("pi", "pi is not installed (~/.pi/agent does not exist)");
    }
    match register::pi_ok(ctx, l) {
        Ok(Some(true)) => pass("pi", format!("\"{SERVER}\" runs {}", l.tilde(&l.helper))),
        Ok(Some(false)) => fail(
            "pi",
            format!("\"{SERVER}\" in ~/.pi/agent/mcp.json is not what setup writes"),
            format!("run {HELPER} setup again"),
        ),
        Ok(None) => fail(
            "pi",
            format!("no \"{SERVER}\" entry"),
            format!("run {HELPER} setup again"),
        ),
        Err(e) => fail("pi", e, "fix ~/.pi/agent/mcp.json, then run setup again"),
    }
}

/// Every check, the desktop first (what an install cannot fix), then the
/// install.
pub fn checks(ctx: &Ctx, s: &Session, l: &Layout) -> Vec<Check> {
    vec![
        check_session_type(s),
        check_desktop(s),
        check_runtime_dir(s, l),
        check_bus(ctx),
        check_setting(ctx),
        check_atspi(ctx),
        check_firefox(ctx, s, l),
        check_other_toolkits(),
        check_installed(ctx, l),
        check_units(ctx, l),
        check_socket(ctx),
        check_daemon(ctx, l),
        check_claude(ctx, l),
        check_pi(ctx, l),
    ]
}

/// `doctor [--json]`: exit 0 when every check passed.
pub fn run(ctx: &Ctx, s: &Session, l: &Layout, json: bool) -> i32 {
    let cs = checks(ctx, s, l);
    if report(ctx, &cs, json) { 0 } else { 1 }
}
