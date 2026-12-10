//! `Platform` on Linux (package 1, except `open_app` and `terminate`, which
//! are package 2's `open.rs`): running apps from the registry's children,
//! process start times from `/proc/<pid>/stat`, windows with the ids
//! `tree::window_id` gives, app ids of desktop entries.
//!
//! What Wayland and a headless session cannot tell is not guessed:
//! `frontmost_pid` is `None` (LINUX-SPIKES spike 2 finding 8), window
//! bounds are window-relative (every origin is 0, 0), and the front-to-back
//! order of `windows` is the registry's order, not the stacking order.

use std::path::{Path, PathBuf};

use fm_ax_api::{ActivationPolicy, CgWindow, Pid, RunningApp};

use crate::tree::{self, Node};
use crate::{Conn, ident};

/// The apps on the accessibility bus. An app whose pid cannot be learned
/// is left out (it cannot be targeted).
pub fn running_apps(c: &Conn) -> Vec<RunningApp> {
    let Ok(roots) = tree::apps(c) else {
        return Vec::new();
    };
    let mut out: Vec<RunningApp> = Vec::new();
    // Asked only when an app has no id from Flatpak or its systemd unit.
    let mut on_bus: Option<std::collections::HashMap<Pid, String>> = None;
    for root in roots {
        let Ok(pid) = c.pid_of_bus(&root.bus) else {
            continue;
        };
        if out.iter().any(|a| a.pid == pid) {
            continue;
        }
        let atspi_name = tree::name(c, &root).ok().flatten().unwrap_or_default();
        // The shell owns many names on the bus (the keyring prompter among
        // them) but never its own: say what it is.
        let path = exe_path(pid);
        let bundle_id = if atspi_name == "gnome-shell" {
            Some("org.gnome.Shell".to_string())
        } else {
            // The desktop entry that starts this program.
            let from_exe = || {
                let exe = path.as_deref()?.rsplit('/').next()?;
                ident::desktop_id_for_exe(exe)
            };
            ident::app_id(pid).or_else(|| {
                let on = on_bus
                    .get_or_insert_with(|| ident::app_ids_on_bus(c))
                    .get(&pid)
                    .cloned();
                match on {
                    // A bus name that is a desktop entry is the app id.
                    Some(id) if ident::desktop_name(&id).is_some() => Some(id),
                    // Else (Firefox owns org.mozilla.firefox.SearchProvider)
                    // the program's entry is the better answer.
                    other => from_exe().or(other),
                }
            })
        };
        // The name people know the app by, from its desktop entry ("Text
        // Editor", not gnome-text-editor), else the name on the bus.
        let name = bundle_id
            .as_deref()
            .and_then(ident::desktop_name)
            .unwrap_or(atspi_name);
        out.push(RunningApp {
            pid,
            start_time: process_start(pid).unwrap_or(0),
            bundle_id,
            name,
            path,
            frontmost: false,
            hidden: false,
            policy: ActivationPolicy::Regular,
        });
    }
    out
}

/// `None` unless proven: AT-SPI's ACTIVE state is not trustworthy in a
/// headless session (LINUX-SPIKES spike 2 finding 8).
pub fn frontmost_pid(_c: &Conn) -> Option<Pid> {
    None
}

/// The process start time in clock ticks since boot (`/proc/<pid>/stat`
/// field 22), which changes when a pid is reused.
pub fn process_start(pid: Pid) -> Option<u64> {
    if pid <= 0 {
        return None;
    }
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat_start_time(&stat)
}

/// Field 22 of a `/proc/<pid>/stat` line. The command name (field 2) is in
/// parentheses and may hold spaces and parentheses, so fields are counted
/// after the last `)`.
pub fn stat_start_time(stat: &str) -> Option<u64> {
    let after = &stat[stat.rfind(')')? + 1..];
    // After the name come field 3 (state) onwards; field 22 is the 20th.
    after.split_whitespace().nth(19)?.parse().ok()
}

fn exe_path(pid: Pid) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

/// Every app's top-level windows, with the ids `tree::window_id` gives and
/// window-relative bounds. `on_screen` is the SHOWING state (a minimized
/// GTK4 window keeps it, spike 5).
pub fn windows(c: &Conn) -> Vec<CgWindow> {
    let Ok(roots) = tree::apps(c) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for root in roots {
        let Ok(pid) = c.pid_of_bus(&root.bus) else {
            continue;
        };
        let Ok(kids) = tree::children(c, &root) else {
            continue;
        };
        for w in kids {
            let n = Node::new(c, &w);
            let Ok(Some(bounds)) = tree::extents(c, &w) else {
                continue;
            };
            let showing = n
                .states()
                .map(|s| s.contains(atspi::State::Showing))
                .unwrap_or(false);
            out.push(CgWindow {
                id: tree::window_id_of(&w),
                pid,
                bounds,
                layer: 0,
                on_screen: showing,
                order: out.len() as u32,
            });
        }
    }
    out
}

/// The app id of the desktop entry or executable at `path` (`~/` allowed):
/// a `.desktop` file directly inside an applications folder (its name
/// without the extension), or the installed desktop entry whose `Exec` or
/// `TryExec` program is that very file. A bare program name in the entry
/// counts only for the file `$PATH` finds first under that name, so a copy
/// or a script elsewhere that merely shares the name is no app. `open`
/// starts the entry found, never the file given.
pub fn app_id_at(path: &str) -> Option<String> {
    let path = expand_home(path)?;
    let dirs = application_dirs();
    app_id_at_in(&path, &dirs, &search_path())
}

/// The folders of `$PATH`.
pub(crate) fn search_path() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default()
}

/// Whether two paths name the same file: compared after resolving links
/// when both exist, else as written.
fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        (Err(_), Err(_)) => a == b,
        _ => false,
    }
}

/// The file `$PATH` (`search`) runs for a bare program `name`.
fn which_in(name: &str, search: &[PathBuf]) -> Option<PathBuf> {
    search
        .iter()
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// [`app_id_at`] with the folders of desktop entries and of `$PATH` given.
pub fn app_id_at_in(path: &Path, dirs: &[PathBuf], search: &[PathBuf]) -> Option<String> {
    if path.extension().is_some_and(|e| e == "desktop") {
        if !path.is_file() {
            return None;
        }
        let parent = path.parent()?;
        if !dirs.iter().any(|d| same_file(d, parent)) {
            return None;
        }
        return path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty());
    }
    let target = path.file_name()?.to_string_lossy().into_owned();
    // A bare Exec name stands for this file only when $PATH finds it first.
    let bare_ok = which_in(&target, search).is_some_and(|w| same_file(&w, path));
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "desktop"))
            .collect();
        entries.sort();
        for e in entries {
            let Ok(text) = std::fs::read_to_string(&e) else {
                continue;
            };
            if entry_runs(&text, path, &target, bare_ok) {
                return e.file_stem().map(|s| s.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// Whether a desktop entry's `Exec` or `TryExec` names the executable:
/// `path` itself, or its file name `target` as a bare name when `bare_ok`
/// (`$PATH` finds `path` first under that name).
fn entry_runs(text: &str, path: &Path, target: &str, bare_ok: bool) -> bool {
    let mut in_entry = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let value = line
            .strip_prefix("TryExec=")
            .or_else(|| line.strip_prefix("Exec="));
        let Some(v) = value else {
            continue;
        };
        let Some(first) = v.split_whitespace().next() else {
            continue;
        };
        let first = first.trim_matches('"');
        if first.starts_with('/') && same_file(Path::new(first), path) {
            return true;
        }
        if bare_ok && !first.contains('/') && first == target {
            return true;
        }
    }
    false
}

pub(crate) fn expand_home(path: &str) -> Option<PathBuf> {
    if let Some(rest) = path.strip_prefix("~/") {
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join(rest))
    } else {
        Some(PathBuf::from(path))
    }
}

/// `$XDG_DATA_HOME/applications` and each `$XDG_DATA_DIRS/applications`,
/// with the XDG defaults, then Flatpak's exports.
pub(crate) fn application_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    match std::env::var_os("XDG_DATA_HOME") {
        Some(d) if !d.is_empty() => out.push(PathBuf::from(d).join("applications")),
        _ => {
            if let Some(h) = std::env::var_os("HOME") {
                out.push(PathBuf::from(h).join(".local/share/applications"));
            }
        }
    }
    let dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
    for d in dirs.split(':').filter(|d| !d.is_empty()) {
        out.push(PathBuf::from(d).join("applications"));
    }
    out.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
    out
}

/// Whether the session is locked (`org.gnome.ScreenSaver` `GetActive` on
/// the session bus). `None` when nothing answers.
pub fn screen_locked(c: &Conn) -> Option<bool> {
    c.call_session::<_, bool>(
        "org.gnome.ScreenSaver",
        "/org/gnome/ScreenSaver",
        "org.gnome.ScreenSaver",
        "GetActive",
        &(),
    )
    .ok()
}

/// The running app a user named: a pid, or an app name or app id (case
/// ignored, exact before prefix). For `fm-atspi-record`.
pub fn find_app<'a>(apps: &'a [RunningApp], query: &str) -> Option<&'a RunningApp> {
    let q = query.trim();
    if let Ok(pid) = q.parse::<Pid>() {
        return apps.iter().find(|a| a.pid == pid);
    }
    let ql = q.to_lowercase();
    let exact = |a: &&RunningApp| {
        a.name.to_lowercase() == ql || a.app_id().is_some_and(|id| id.to_lowercase() == ql)
    };
    let prefix = |a: &&RunningApp| {
        a.name.to_lowercase().starts_with(&ql)
            || a.app_id()
                .is_some_and(|id| id.to_lowercase().rsplit('.').next() == Some(ql.as_str()))
    };
    apps.iter().find(exact).or_else(|| apps.iter().find(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_start_time_counts_after_the_name() {
        let stat = "4242 (gnome-text-editor) S 1 4242 4242 0 -1 4194560 2000 0 0 0 10 5 0 0 20 0 4 0 987654 123456789 3000 18446744073709551615";
        assert_eq!(stat_start_time(stat), Some(987654));
        // A name with spaces and a parenthesis.
        let odd = "77 (a (b) c) R 1 77 77 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 555 0 0";
        assert_eq!(stat_start_time(odd), Some(555));
        assert_eq!(stat_start_time("garbage"), None);
        assert_eq!(process_start(0), None);
    }

    fn app(pid: Pid, name: &str, id: Option<&str>) -> RunningApp {
        RunningApp {
            pid,
            start_time: 0,
            bundle_id: id.map(String::from),
            name: name.into(),
            path: None,
            frontmost: false,
            hidden: false,
            policy: ActivationPolicy::Regular,
        }
    }

    #[test]
    fn apps_are_found_by_pid_name_or_id() {
        let apps = vec![
            app(10, "Text Editor", Some("org.gnome.TextEditor")),
            app(11, "Files", Some("org.gnome.Nautilus")),
            app(12, "Firefox", None),
        ];
        assert_eq!(find_app(&apps, "11").map(|a| a.pid), Some(11));
        assert_eq!(find_app(&apps, "files").map(|a| a.pid), Some(11));
        assert_eq!(
            find_app(&apps, "org.gnome.TextEditor").map(|a| a.pid),
            Some(10)
        );
        assert_eq!(find_app(&apps, "nautilus").map(|a| a.pid), Some(11));
        assert_eq!(find_app(&apps, "Fire").map(|a| a.pid), Some(12));
        assert!(find_app(&apps, "Calculator").is_none());
        assert!(find_app(&apps, "99").is_none());
    }

    fn scratch(name: &str) -> PathBuf {
        let base = std::env::var_os("FM_TEST_SCRATCH")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let d = base.join(format!("fm-atspi-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn desktop_entries_give_app_ids() {
        let d = scratch("apps");
        let apps = d.join("applications");
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::write(
            apps.join("org.gnome.TextEditor.desktop"),
            "[Desktop Entry]\nName=Text Editor\nExec=gnome-text-editor %U\nTryExec=gnome-text-editor\n",
        )
        .unwrap();
        std::fs::write(
            apps.join("firefox.desktop"),
            "[Desktop Entry]\nName=Firefox\nExec=/usr/lib64/firefox/firefox %u\n[Desktop Action new-window]\nExec=other\n",
        )
        .unwrap();
        let dirs = vec![apps.clone()];
        // A $PATH folder holding the program the bare Exec name runs.
        let bin = d.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("gnome-text-editor"), "").unwrap();
        let search = vec![bin.clone()];
        assert_eq!(
            app_id_at_in(&apps.join("org.gnome.TextEditor.desktop"), &dirs, &search).as_deref(),
            Some("org.gnome.TextEditor")
        );
        assert_eq!(
            app_id_at_in(&bin.join("gnome-text-editor"), &dirs, &search).as_deref(),
            Some("org.gnome.TextEditor")
        );
        assert_eq!(
            app_id_at_in(Path::new("/usr/lib64/firefox/firefox"), &dirs, &search).as_deref(),
            Some("firefox")
        );
        assert_eq!(
            app_id_at_in(Path::new("/usr/bin/other"), &dirs, &search),
            None
        );
        assert_eq!(
            app_id_at_in(&apps.join("missing.desktop"), &dirs, &search),
            None
        );
        // A file elsewhere that only shares the program's name is no app.
        let elsewhere = d.join("home/anything");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("gnome-text-editor"), "#!/bin/sh\n").unwrap();
        std::fs::write(elsewhere.join("firefox"), "#!/bin/sh\n").unwrap();
        assert_eq!(
            app_id_at_in(&elsewhere.join("gnome-text-editor"), &dirs, &search),
            None
        );
        assert_eq!(
            app_id_at_in(&elsewhere.join("firefox"), &dirs, &search),
            None
        );
        // A missing program under the bare name: nothing.
        assert_eq!(
            app_id_at_in(Path::new("/usr/bin/gnome-text-editor"), &dirs, &[]),
            None
        );
        // A desktop file outside the applications folders is no app.
        std::fs::write(
            elsewhere.join("org.gnome.TextEditor.desktop"),
            "[Desktop Entry]\nType=Application\nName=Mine\nExec=/tmp/x\n",
        )
        .unwrap();
        assert_eq!(
            app_id_at_in(
                &elsewhere.join("org.gnome.TextEditor.desktop"),
                &dirs,
                &search
            ),
            None
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
