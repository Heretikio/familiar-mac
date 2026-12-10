//! The test session's environment: what a process needs to live in the
//! private headless GNOME session of `familiar-test-session.service`
//! (LINUX-SPIKES "The test session unit"). The Rust twin of
//! `packaging/linux-test/env.sh`.
//!
//! - The session wrapper writes `$XDG_RUNTIME_DIR/familiar-test-session.env`
//!   with the private bus address and the Wayland display.
//! - The unit sets private XDG folders (`XDG_CONFIG_HOME` and friends under
//!   `~/familiar-spikes/xdg`); apps the harness starts get the same ones, so
//!   their settings and data stay out of the real profile. They are read
//!   from the unit (`systemctl --user show -P Environment`), never guessed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The unit the harness starts and stops (never enables).
pub const UNIT: &str = "familiar-test-session.service";
/// The address file the session wrapper writes.
pub const ENV_FILE: &str = "familiar-test-session.env";
/// Transient units started into the session are named `fam-app-<name>`.
pub const APP_UNIT_PREFIX: &str = "fam-app-";

/// The XDG folders the unit makes private.
const PRIVATE_XDG: &[&str] = &[
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
];

/// What every session process gets besides the address file and the
/// private folders (env.sh sets the same).
const FIXED: &[(&str, &str)] = &[
    ("XDG_SESSION_TYPE", "wayland"),
    ("XDG_CURRENT_DESKTOP", "GNOME"),
    ("GDK_BACKEND", "wayland"),
    ("MOZ_ENABLE_WAYLAND", "1"),
    ("QT_QPA_PLATFORM", "wayland"),
    ("SAL_USE_VCLPLUGIN", "gtk3"),
];

/// The environment of the running test session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEnv {
    pub runtime_dir: PathBuf,
    pub bus: String,
    pub wayland: String,
    pub private_xdg: BTreeMap<String, String>,
}

/// `$XDG_RUNTIME_DIR`, else `/run/user/<uid>`.
pub fn runtime_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        // SAFETY: getuid never fails.
        _ => PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })),
    }
}

/// `K=V` lines of the address file. Blank lines and `#` comments are
/// skipped; a value may be quoted.
pub fn parse_env_file(text: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let v = v.trim();
            let v = v
                .strip_prefix('"')
                .and_then(|x| x.strip_suffix('"'))
                .unwrap_or(v);
            m.insert(k.trim().to_string(), v.to_string());
        }
    }
    m
}

/// The private XDG folders from `systemctl --user show -P Environment`
/// (space-separated `K=V` words; the unit's values have no spaces).
pub fn parse_unit_environment(text: &str) -> BTreeMap<String, String> {
    text.split_whitespace()
        .filter_map(|w| w.split_once('='))
        .filter(|(k, _)| PRIVATE_XDG.contains(k))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

impl SessionEnv {
    /// From the address file's text and the unit's environment line.
    pub fn from_parts(
        runtime_dir: &Path,
        env_file: &str,
        unit_env: &str,
    ) -> Result<SessionEnv, String> {
        let m = parse_env_file(env_file);
        let bus = m
            .get("DBUS_SESSION_BUS_ADDRESS")
            .filter(|v| !v.is_empty())
            .ok_or("the address file has no DBUS_SESSION_BUS_ADDRESS")?;
        let wayland = m
            .get("WAYLAND_DISPLAY")
            .filter(|v| !v.is_empty())
            .ok_or("the address file has no WAYLAND_DISPLAY")?;
        let private_xdg = parse_unit_environment(unit_env);
        if private_xdg.len() != PRIVATE_XDG.len() {
            return Err(format!(
                "the unit does not set all four private XDG folders (found {:?}); refusing to run apps in the real profile",
                private_xdg.keys().collect::<Vec<_>>()
            ));
        }
        Ok(SessionEnv {
            runtime_dir: runtime_dir.to_path_buf(),
            bus: bus.clone(),
            wayland: wayland.clone(),
            private_xdg,
        })
    }

    /// Every variable a session process gets. `DISPLAY` is removed by the
    /// caller ([`SessionEnv::apply`]).
    pub fn vars(&self) -> Vec<(String, String)> {
        let mut v = vec![
            (
                "XDG_RUNTIME_DIR".to_string(),
                self.runtime_dir.display().to_string(),
            ),
            ("DBUS_SESSION_BUS_ADDRESS".to_string(), self.bus.clone()),
            ("WAYLAND_DISPLAY".to_string(), self.wayland.clone()),
        ];
        v.extend(
            self.private_xdg
                .iter()
                .map(|(k, val)| (k.clone(), val.clone())),
        );
        v.extend(
            FIXED
                .iter()
                .map(|(k, val)| (k.to_string(), val.to_string())),
        );
        v
    }

    /// Points a command at the session.
    pub fn apply(&self, cmd: &mut std::process::Command) {
        cmd.env_remove("DISPLAY");
        for (k, v) in self.vars() {
            cmd.env(k, v);
        }
    }

    /// `systemd-run` arguments that start `argv` as the transient unit
    /// `fam-app-<name>`, part of the session unit (it stops with it), with
    /// the session's environment and its output appended to `out`. The
    /// command itself talks to the user's systemd over the real bus.
    pub fn systemd_run_args(&self, name: &str, out: &Path, argv: &[String]) -> Vec<String> {
        let mut a: Vec<String> = ["--user", "--quiet", "--collect", "--unit"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        a.push(format!("{APP_UNIT_PREFIX}{name}"));
        for p in [
            format!("PartOf={UNIT}"),
            format!("After={UNIT}"),
            format!("StandardOutput=append:{}", out.display()),
            format!("StandardError=append:{}", out.display()),
            "UnsetEnvironment=DISPLAY".to_string(),
        ] {
            a.push("-p".into());
            a.push(p);
        }
        for (k, v) in self.vars() {
            a.push(format!("--setenv={k}={v}"));
        }
        a.push("--".into());
        a.extend(argv.iter().cloned());
        a
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "DBUS_SESSION_BUS_ADDRESS=unix:path=/tmp/dbus-AbC,guid=12\nWAYLAND_DISPLAY=familiar-test-0\n";
    const UNIT_ENV: &str = "XDG_SESSION_TYPE=wayland XDG_CURRENT_DESKTOP=GNOME XDG_CONFIG_HOME=/home/u/familiar-spikes/xdg/config XDG_DATA_HOME=/home/u/familiar-spikes/xdg/data XDG_CACHE_HOME=/home/u/familiar-spikes/xdg/cache XDG_STATE_HOME=/home/u/familiar-spikes/xdg/state\n";

    fn env() -> SessionEnv {
        SessionEnv::from_parts(Path::new("/run/user/1000"), FILE, UNIT_ENV).unwrap()
    }

    #[test]
    fn the_address_file_parses() {
        let m = parse_env_file("# c\n\nA=1\nB=\"two words\"\n bad line\n");
        assert_eq!(m.get("A").map(String::as_str), Some("1"));
        assert_eq!(m.get("B").map(String::as_str), Some("two words"));
        assert_eq!(m.len(), 2);
        let e = env();
        assert_eq!(e.bus, "unix:path=/tmp/dbus-AbC,guid=12");
        assert_eq!(e.wayland, "familiar-test-0");
    }

    #[test]
    fn only_the_private_xdg_folders_come_from_the_unit() {
        let m = parse_unit_environment(UNIT_ENV);
        assert_eq!(m.len(), 4);
        assert!(!m.contains_key("XDG_SESSION_TYPE"));
        assert_eq!(m["XDG_DATA_HOME"], "/home/u/familiar-spikes/xdg/data");
    }

    #[test]
    fn a_unit_without_private_folders_is_refused() {
        let e = SessionEnv::from_parts(Path::new("/r"), FILE, "XDG_SESSION_TYPE=wayland");
        assert!(e.unwrap_err().contains("private XDG"));
        assert!(SessionEnv::from_parts(Path::new("/r"), "WAYLAND_DISPLAY=x", UNIT_ENV).is_err());
        assert!(
            SessionEnv::from_parts(Path::new("/r"), "DBUS_SESSION_BUS_ADDRESS=x", UNIT_ENV)
                .is_err()
        );
    }

    #[test]
    fn session_vars_carry_bus_display_folders_and_wayland_hints() {
        let v = env().vars();
        let get = |k: &str| v.iter().find(|(a, _)| a == k).map(|(_, b)| b.as_str());
        assert_eq!(get("XDG_RUNTIME_DIR"), Some("/run/user/1000"));
        assert_eq!(get("WAYLAND_DISPLAY"), Some("familiar-test-0"));
        assert_eq!(
            get("XDG_CONFIG_HOME"),
            Some("/home/u/familiar-spikes/xdg/config")
        );
        assert_eq!(get("GDK_BACKEND"), Some("wayland"));
        assert_eq!(get("DISPLAY"), None);
    }

    #[test]
    fn transient_units_are_part_of_the_session_and_carry_its_environment() {
        let a = env().systemd_run_args(
            "fixture",
            Path::new("/r/fixture.out"),
            &["python3".into(), "fixture.py".into()],
        );
        let s = a.join(" ");
        assert!(s.starts_with("--user --quiet --collect --unit fam-app-fixture "));
        assert!(s.contains("-p PartOf=familiar-test-session.service"));
        assert!(s.contains("-p StandardOutput=append:/r/fixture.out"));
        assert!(s.contains("--setenv=DBUS_SESSION_BUS_ADDRESS=unix:path=/tmp/dbus-AbC,guid=12"));
        assert!(s.ends_with("-- python3 fixture.py"));
        assert!(!a.iter().any(|x| x == "--enable" || x.contains("WantedBy")));
    }
}
