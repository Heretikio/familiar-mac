//! What setup and doctor look at on the desktop, read only: the session
//! (from the environment, captured once in [`Session`] so tests can give
//! their own), the accessibility bus (through `busctl`: the helper links no
//! D-Bus crate), the accessibility setting, the at-spi2-core version from
//! the package database, and which running Firefox can be read.

use std::path::{Path, PathBuf};

use crate::ctx::Ctx;
use crate::sys::Cmd;

use super::layout::{Layout, tool};

/// The at-spi2-core version Familiar for Linux was tested with (the test machine,
/// LINUX-VIABILITY 3). Older ones are untested, not refused.
pub const ATSPI_TESTED: (u32, u32, u32) = (2, 60, 1);

/// The environment variable that turns on Firefox's accessibility tree
/// without the session-wide setting (LINUX-SPIKES spike 3).
pub const GNOME_ACCESSIBILITY: &str = "GNOME_ACCESSIBILITY";

/// What the process environment says about the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// `XDG_SESSION_TYPE`: `wayland`, `x11`, `tty`, ...
    pub session_type: Option<String>,
    /// `XDG_CURRENT_DESKTOP`, for example `GNOME`.
    pub desktop: Option<String>,
    /// `XDG_RUNTIME_DIR`
    pub runtime_dir: Option<PathBuf>,
    /// This helper, resolved: the build folder setup installs from.
    pub exe: Option<PathBuf>,
    /// `/proc`, or a scratch folder in tests.
    pub proc_root: PathBuf,
    /// `x86_64` or `aarch64`: the `target/linux/<arch>` folder of a checkout.
    pub arch: String,
}

impl Session {
    pub fn from_process() -> Session {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        Session {
            session_type: var("XDG_SESSION_TYPE"),
            desktop: var("XDG_CURRENT_DESKTOP"),
            runtime_dir: var("XDG_RUNTIME_DIR").map(PathBuf::from),
            exe: std::env::current_exe()
                .ok()
                .and_then(|p| p.canonicalize().ok()),
            proc_root: PathBuf::from("/proc"),
            arch: std::env::consts::ARCH.to_string(),
        }
    }

    /// Whether `XDG_CURRENT_DESKTOP` names GNOME (it is a colon list, for
    /// example `ubuntu:GNOME`).
    pub fn is_gnome(&self) -> bool {
        self.desktop
            .as_deref()
            .is_some_and(|d| d.split(':').any(|p| p.eq_ignore_ascii_case("gnome")))
    }
}

/// The accessibility bus address from `org.a11y.Bus.GetAddress` on the
/// session bus, or why it could not be had.
pub fn a11y_bus(ctx: &Ctx) -> Result<String, String> {
    let o = ctx.run(Cmd::new(tool::BUSCTL).args([
        "--user",
        "call",
        "org.a11y.Bus",
        "/org/a11y/bus",
        "org.a11y.Bus",
        "GetAddress",
    ]));
    if !o.ok() {
        return Err(o.first_error_line());
    }
    // `s "unix:path=/run/user/1000/at-spi/bus_0,guid=..."`
    let addr = o
        .stdout
        .trim()
        .strip_prefix("s ")
        .map(|s| s.trim_matches('"').to_string())
        .unwrap_or_default();
    if addr.is_empty() {
        return Err(format!("unexpected answer {:?}", o.stdout.trim()));
    }
    Ok(addr.split(",guid=").next().unwrap_or(&addr).to_string())
}

/// `org.a11y.Status.IsEnabled` on the bus (what toolkits read), else the
/// gsettings key it mirrors on GNOME; `None` when neither answers.
pub fn a11y_enabled(ctx: &Ctx) -> Option<bool> {
    let o = ctx.run(Cmd::new(tool::BUSCTL).args([
        "--user",
        "get-property",
        "org.a11y.Bus",
        "/org/a11y/bus",
        "org.a11y.Status",
        "IsEnabled",
    ]));
    match o.stdout.trim() {
        "b true" if o.ok() => return Some(true),
        "b false" if o.ok() => return Some(false),
        _ => {}
    }
    toolkit_accessibility(ctx)
}

/// `gsettings get org.gnome.desktop.interface toolkit-accessibility`.
pub fn toolkit_accessibility(ctx: &Ctx) -> Option<bool> {
    let o = ctx.run(Cmd::new(tool::GSETTINGS).args([
        "get",
        "org.gnome.desktop.interface",
        "toolkit-accessibility",
    ]));
    match o.stdout.trim() {
        "true" if o.ok() => Some(true),
        "false" if o.ok() => Some(false),
        _ => None,
    }
}

/// The installed at-spi2-core version, from rpm, else dpkg; `None` when
/// neither knows the package.
pub fn atspi_version(ctx: &Ctx) -> Option<String> {
    let rpm = ctx.run(Cmd::new(tool::RPM).args(["-q", "--qf", "%{VERSION}\\n", "at-spi2-core"]));
    if rpm.ok()
        && let Some(v) = leading_version(&rpm.stdout)
    {
        return Some(v);
    }
    let dpkg =
        ctx.run(Cmd::new(tool::DPKG_QUERY).args(["-W", "-f", "${Version}\\n", "at-spi2-core"]));
    if dpkg.ok() {
        return leading_version(&dpkg.stdout);
    }
    None
}

/// `2.60.1` from `2.60.1`, `2.50.0-1ubuntu1` or `1:2.46.0-5`.
fn leading_version(s: &str) -> Option<String> {
    let line = s.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.split_once(':').map_or(line, |(_, v)| v);
    let v: String = line
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let v = v.trim_end_matches('.').to_string();
    (v.contains('.')).then_some(v)
}

/// `2.60.1` as numbers; missing parts are zero.
pub fn parse_version(v: &str) -> Option<(u32, u32, u32)> {
    let mut it = v.split('.').map(|p| p.parse::<u32>());
    let major = it.next()?.ok()?;
    let minor = it.next().unwrap_or(Ok(0)).ok()?;
    let patch = it.next().unwrap_or(Ok(0)).ok()?;
    Some((major, minor, patch))
}

/// A running Firefox main process and whether its tree can be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Firefox {
    pub pid: u32,
    /// `GNOME_ACCESSIBILITY=1` is in its environment.
    pub accessible: bool,
}

/// Firefox processes of this user (`comm` is `firefox` or `firefox-bin`;
/// content processes have other names). A process whose environment cannot
/// be read (another user's) is left out.
pub fn firefoxes(ctx: &Ctx, proc_root: &Path) -> Vec<Firefox> {
    let mut found = Vec::new();
    for dir in ctx.fs.read_dir(proc_root).unwrap_or_default() {
        let Some(pid) = dir
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let comm = ctx.read_string(&dir.join("comm")).unwrap_or_default();
        if !matches!(comm.trim(), "firefox" | "firefox-bin") {
            continue;
        }
        let Ok(environ) = ctx.fs.read(&dir.join("environ")) else {
            continue;
        };
        let want = format!("{GNOME_ACCESSIBILITY}=1");
        let accessible = environ.split(|b| *b == 0).any(|kv| kv == want.as_bytes());
        found.push(Firefox { pid, accessible });
    }
    found
}

/// The `environment.d` file that sets `GNOME_ACCESSIBILITY=1` for the whole
/// session, if one does.
pub fn environment_d_setting(ctx: &Ctx, l: &Layout) -> Option<PathBuf> {
    let want = format!("{GNOME_ACCESSIBILITY}=1");
    ctx.fs
        .read_dir(&l.environment_d)
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "conf"))
        .find(|p| {
            ctx.read_string(p).is_some_and(|t| {
                t.lines()
                    .map(|l| l.trim().trim_matches('"'))
                    .any(|l| l == want || l == format!("{GNOME_ACCESSIBILITY}=\"1\""))
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_package_versions() {
        assert_eq!(leading_version("2.60.1\n"), Some("2.60.1".into()));
        assert_eq!(leading_version("2.50.0-1ubuntu1"), Some("2.50.0".into()));
        assert_eq!(leading_version("1:2.46.0-5"), Some("2.46.0".into()));
        assert_eq!(
            leading_version("package at-spi2-core is not installed"),
            None
        );
        assert_eq!(parse_version("2.60.1"), Some((2, 60, 1)));
        assert_eq!(parse_version("2.46"), Some((2, 46, 0)));
        assert!(parse_version("2.46.0") < Some(ATSPI_TESTED));
    }

    #[test]
    fn gnome_is_found_in_the_desktop_list() {
        let mut s = Session {
            session_type: None,
            desktop: Some("ubuntu:GNOME".into()),
            runtime_dir: None,
            exe: None,
            proc_root: "/proc".into(),
            arch: "x86_64".into(),
        };
        assert!(s.is_gnome());
        s.desktop = Some("KDE".into());
        assert!(!s.is_gnome());
        s.desktop = None;
        assert!(!s.is_gnome());
    }
}
