//! Tree switching on Linux (package 2, LINUX-SPIKES spike 3). GTK4 and
//! LibreOffice are on the bus with `toolkit-accessibility` off. A running
//! Firefox never picks the setting up: it answers `NeedsRestart` with the
//! hint `GNOME_ACCESSIBILITY=1` (Chromium and Electron:
//! `--force-renderer-accessibility`; Qt: `QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1`).
//! Nothing here writes the user's gsettings.
//!
//! An app on the accessibility bus already has its tree, so it answers
//! `Enabled` (nothing to switch). An app that is not on the bus is told
//! apart by its executable: the browsers and Qt get `NeedsRestart` with the
//! way to start them, anything else `Unsupported`, which the engine records
//! like a refused set (asked once).

use fm_ax_api::{AxErr, Pid, TreeMode, TreeSwitch};

use crate::Conn;
use crate::act;

/// The hint for Firefox and other Gecko apps (spike 3: works with the
/// setting off).
pub const GECKO_HINT: &str = "start Firefox with GNOME_ACCESSIBILITY=1";
/// The hint for Chromium, Chrome and Electron apps (untested on the test machine).
pub const CHROMIUM_HINT: &str = "start it with --force-renderer-accessibility";
/// The hint for Qt apps (untested on the test machine).
pub const QT_HINT: &str = "start it with QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1";

pub fn enable_tree(c: &Conn, pid: Pid, _mode: TreeMode) -> Result<TreeSwitch, AxErr> {
    if act::app_root_of_pid(c, pid).is_some() {
        return Ok(TreeSwitch::Enabled);
    }
    let exe = exe_name(pid).unwrap_or_default();
    let qt = links_qt(pid);
    Ok(match hint_for(&exe, qt) {
        Some(h) => TreeSwitch::NeedsRestart(h.to_string()),
        None => TreeSwitch::Unsupported,
    })
}

/// On when the app is on the bus; `None` for a process that is gone or
/// cannot be told (the engine then asks `enable_tree`).
pub fn tree_on(c: &Conn, pid: Pid, _mode: TreeMode) -> Result<Option<bool>, AxErr> {
    if act::app_root_of_pid(c, pid).is_some() {
        return Ok(Some(true));
    }
    Ok(exe_name(pid).map(|_| false))
}

/// Nothing to undo: Familiar never switched anything on.
pub fn disable_tree(_c: &Conn, _pid: Pid, _mode: TreeMode) -> Result<(), AxErr> {
    Ok(())
}

/// The restart hint for an app whose executable is named `exe` (file
/// name, lower case or not) and which links Qt or not.
pub fn hint_for(exe: &str, qt: bool) -> Option<&'static str> {
    let e = exe.to_ascii_lowercase();
    let e = e.rsplit('/').next().unwrap_or(&e);
    if [
        "firefox",
        "firefox-bin",
        "thunderbird",
        "librewolf",
        "floorp",
    ]
    .iter()
    .any(|x| e == *x || e.starts_with(&format!("{x}-")))
    {
        return Some(GECKO_HINT);
    }
    if e.contains("chrom") || e.contains("electron") || e == "code" || e.ends_with("-electron") {
        return Some(CHROMIUM_HINT);
    }
    if qt {
        return Some(QT_HINT);
    }
    None
}

/// The executable's file name (`/proc/<pid>/exe`), Linux only.
fn exe_name(pid: Pid) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let p = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
        p.file_name().map(|s| s.to_string_lossy().into_owned())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// Whether the process maps a Qt library (`/proc/<pid>/maps`), Linux only.
fn links_qt(pid: Pid) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string(format!("/proc/{pid}/maps"))
            .map(|m| m.contains("libQt5Gui") || m.contains("libQt6Gui"))
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_by_executable() {
        assert_eq!(hint_for("firefox", false), Some(GECKO_HINT));
        assert_eq!(
            hint_for("/usr/lib64/firefox/firefox", false),
            Some(GECKO_HINT)
        );
        assert_eq!(hint_for("chromium-browser", false), Some(CHROMIUM_HINT));
        assert_eq!(hint_for("google-chrome", false), Some(CHROMIUM_HINT));
        assert_eq!(hint_for("electron", false), Some(CHROMIUM_HINT));
        assert_eq!(hint_for("okular", true), Some(QT_HINT));
        assert_eq!(hint_for("gnome-text-editor", false), None);
        assert_eq!(hint_for("", false), None);
    }
}
