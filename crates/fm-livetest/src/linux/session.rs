//! Starting and stopping the private test session
//! (`familiar-test-session.service`, LINUX-SPIKES spike 1). The unit is
//! only ever started and stopped by hand: never enabled (it has no
//! `[Install]` section), never edited here.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::env::{APP_UNIT_PREFIX, ENV_FILE, SessionEnv, UNIT, runtime_dir};
use crate::proc::{Output, run, wait_until};

/// `systemctl --user <args>` with the caller's own environment (the real
/// user manager; never the private bus).
pub fn systemctl(args: &[&str], timeout: Duration) -> Output {
    let mut c = Command::new("systemctl");
    c.arg("--user").args(args);
    run(&mut c, timeout)
}

/// `active`, `inactive`, `failed`, ...
pub fn state() -> String {
    systemctl(&["is-active", UNIT], Duration::from_secs(10))
        .stdout
        .trim()
        .to_string()
}

/// Whether the unit file is installed.
pub fn installed() -> bool {
    systemctl(&["cat", UNIT], Duration::from_secs(10)).ok()
}

/// The `fam-app-*` units that still exist (running or not yet collected).
pub fn app_units() -> Vec<String> {
    let o = systemctl(
        &[
            "list-units",
            &format!("{APP_UNIT_PREFIX}*"),
            "--all",
            "--no-legend",
            "--plain",
        ],
        Duration::from_secs(10),
    );
    o.stdout
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .map(String::from)
        .collect()
}

pub fn env_file() -> PathBuf {
    runtime_dir().join(ENV_FILE)
}

/// Starts the unit and waits for its address file, the shell and the
/// accessibility bus; leaves the shell's overview (it starts in it).
pub fn start(log: &mut dyn FnMut(&str)) -> Result<SessionEnv, String> {
    let o = systemctl(&["start", UNIT], Duration::from_secs(40));
    if !o.ok() {
        return Err(format!("systemctl --user start {UNIT}: {}", o.all().trim()));
    }
    let file = env_file();
    if !wait_until(Duration::from_secs(20), || file.exists()) {
        return Err(format!("{} never appeared", file.display()));
    }
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let unit_env = systemctl(
        &["show", "-P", "Environment", UNIT],
        Duration::from_secs(10),
    );
    let env = SessionEnv::from_parts(&runtime_dir(), &text, &unit_env.stdout)?;
    for name in ["org.gnome.Shell", "org.a11y.Bus"] {
        let o = gdbus(&env, &["wait", "--session", "--timeout", "25", name], 30);
        if !o.ok() {
            return Err(format!(
                "{name} never appeared on the session bus: {}",
                o.all().trim()
            ));
        }
    }
    // The shell owns its name a moment before it exports /org/gnome/Shell.
    let mut o = crate::proc::Output::default();
    wait_until(Duration::from_secs(10), || {
        o = overview_off(&env);
        o.ok()
    });
    if !o.ok() {
        log(&format!("could not leave the overview: {}", o.all().trim()));
    }
    Ok(env)
}

/// Leaves the shell's overview (it starts there, and returns there when
/// the last window closes).
pub fn overview_off(env: &SessionEnv) -> Output {
    gdbus(
        env,
        &[
            "call",
            "--session",
            "-d",
            "org.gnome.Shell",
            "-o",
            "/org/gnome/Shell",
            "-m",
            "org.freedesktop.DBus.Properties.Set",
            "org.gnome.Shell",
            "OverviewActive",
            "<false>",
        ],
        10,
    )
}

/// `gdbus` on the session's private bus.
pub fn gdbus(env: &SessionEnv, args: &[&str], timeout_s: u64) -> Output {
    let mut c = Command::new("gdbus");
    env.apply(&mut c);
    c.args(args);
    run(&mut c, Duration::from_secs(timeout_s))
}

/// Stops the unit (and with it every `fam-app-*` unit, which are `PartOf`
/// it) and waits until it is inactive. Returns what is left.
pub fn stop() -> Result<(), String> {
    let o = systemctl(&["stop", UNIT], Duration::from_secs(40));
    let mut left = Vec::new();
    for u in app_units() {
        systemctl(&["stop", &u], Duration::from_secs(20));
        left.push(u);
    }
    let inactive = wait_until(Duration::from_secs(10), || {
        matches!(state().as_str(), "inactive" | "failed")
    });
    if !o.ok() || !inactive {
        return Err(format!(
            "the unit did not stop cleanly (state {}): {}",
            state(),
            o.all().trim()
        ));
    }
    if !left.is_empty() {
        return Err(format!("app units outlived the session: {left:?}"));
    }
    Ok(())
}

/// Starts `argv` in the session as the transient unit `fam-app-<name>`,
/// output appended to `out`.
pub fn launch(env: &SessionEnv, name: &str, out: &Path, argv: &[String]) -> Result<(), String> {
    let mut c = Command::new("systemd-run");
    c.args(env.systemd_run_args(name, out, argv));
    let o = run(&mut c, Duration::from_secs(20));
    if o.ok() {
        Ok(())
    } else {
        Err(format!("systemd-run {name}: {}", o.all().trim()))
    }
}

/// Stops one `fam-app-*` unit.
pub fn stop_app(name: &str) {
    systemctl(
        &["stop", &format!("{APP_UNIT_PREFIX}{name}")],
        Duration::from_secs(20),
    );
}
