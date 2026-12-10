//! Which app a process is (package 1, LINUX-VIABILITY 4.7): the desktop app
//! id from the process's Flatpak info or its systemd unit (`app-<id>-...`),
//! else the well-known name it owns on the session bus (a GApplication owns
//! its app id, LINUX-SPIKES spike 4); and the toolkit the app reports
//! (`ToolkitName`), which package 2's action table keys on. The executable
//! path and the AT-SPI application name are the fallbacks the platform
//! keeps beside the id (`RunningApp::path` and `name`).
//!
//! The parsers are plain functions so they are tested on every system; the
//! `/proc` reads find nothing off Linux.

use std::collections::HashMap;

use fm_ax_api::Pid;

use crate::tree::APPLICATION;
use crate::{Conn, El};

/// The desktop app id of `pid` (for example `org.gnome.TextEditor`), from
/// its Flatpak info or its systemd unit.
pub fn app_id(pid: Pid) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    if let Ok(info) = std::fs::read_to_string(format!("/proc/{pid}/root/.flatpak-info"))
        && let Some(id) = flatpak_app_id(&info)
    {
        return Some(id);
    }
    let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    cgroup_app_id(&cgroup)
}

/// App ids from the session bus, by pid: the well-known names with a dot
/// that each process owns (GApplication's rule: the bus name is the app
/// id). An app may own helper names too (`org.gnome.Nautilus.Tracker...`),
/// so the shortest name wins. Empty without a session bus. One `ListNames`
/// plus one pid lookup per candidate name, so callers ask once per listing.
pub fn app_ids_on_bus(c: &Conn) -> HashMap<Pid, String> {
    const DBUS: &str = "org.freedesktop.DBus";
    const DBUS_PATH: &str = "/org/freedesktop/DBus";
    let mut out: HashMap<Pid, String> = HashMap::new();
    let Ok(names) = c.call_session::<_, Vec<String>>(DBUS, DBUS_PATH, DBUS, "ListNames", &())
    else {
        return out;
    };
    for n in names.into_iter().filter(|n| plausible_app_id(n)) {
        let owner: Result<u32, _> = c.call_session(
            DBUS,
            DBUS_PATH,
            DBUS,
            "GetConnectionUnixProcessID",
            &(n.as_str(),),
        );
        let Some(pid) = owner.ok().and_then(|p| Pid::try_from(p).ok()) else {
            continue;
        };
        let better = out
            .get(&pid)
            .is_none_or(|cur| (n.len(), &n) < (cur.len(), cur));
        if better {
            out.insert(pid, n);
        }
    }
    out
}

/// The folders that hold desktop entries, most specific first:
/// `$XDG_DATA_HOME/applications` (default `~/.local/share`), then each of
/// `$XDG_DATA_DIRS` (default `/usr/local/share:/usr/share`), then the
/// Flatpak exports.
pub fn desktop_dirs() -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let mut v: Vec<PathBuf> = Vec::new();
    match env("XDG_DATA_HOME") {
        Some(d) => v.push(PathBuf::from(d)),
        None => {
            if let Some(h) = env("HOME") {
                v.push(PathBuf::from(h).join(".local/share"));
            }
        }
    }
    let dirs = env("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    v.extend(dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
    v.push(PathBuf::from("/var/lib/flatpak/exports/share"));
    v.into_iter().map(|d| d.join("applications")).collect()
}

/// The unlocalized `Name=` of the `[Desktop Entry]` group of a desktop
/// file's text.
pub fn desktop_entry_name(text: &str) -> Option<String> {
    let mut in_entry = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if in_entry
            && let Some(v) = line.strip_prefix("Name=")
            && !v.trim().is_empty()
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

/// The name a person knows the app by ("Text Editor" for
/// `org.gnome.TextEditor`, "Files" for `org.gnome.Nautilus`), from its
/// desktop entry. `None` when no entry is found.
pub fn desktop_name(app_id: &str) -> Option<String> {
    if app_id.is_empty() || app_id.contains('/') {
        return None;
    }
    desktop_dirs().into_iter().find_map(|d| {
        std::fs::read_to_string(d.join(format!("{app_id}.desktop")))
            .ok()
            .and_then(|t| desktop_entry_name(&t))
    })
}

/// The program an `Exec=` line starts: the first word's file name, after
/// `env VAR=value` words. `None` for an entry that runs through Flatpak.
pub fn exec_program(exec: &str) -> Option<String> {
    let mut words = exec.split_whitespace();
    let mut w = words.next()?;
    if w.rsplit('/').next() == Some("env") {
        w = words.find(|x| !x.contains('='))?;
    }
    let name = w.rsplit('/').next()?.trim_matches('"');
    // An interpreter or launcher says nothing about which app it runs.
    const NOT_AN_APP: &[&str] = &[
        "flatpak", "sh", "bash", "python", "python3", "perl", "ruby", "node", "gjs", "java", "env",
    ];
    (!name.is_empty() && !NOT_AN_APP.contains(&name)).then(|| name.to_string())
}

/// The desktop app id whose entry starts the program `exe_name`
/// (`gnome-calculator` gives `org.gnome.Calculator`), for an app that runs
/// under no app unit and owns no name on the bus. Entries with
/// `NoDisplay=true` are skipped. The scan of the entry folders is kept for
/// the life of the process.
pub fn desktop_id_for_exe(exe_name: &str) -> Option<String> {
    use std::sync::{Mutex, OnceLock};
    static MAP: OnceLock<Mutex<Option<HashMap<String, String>>>> = OnceLock::new();
    let mut guard = MAP.get_or_init(|| Mutex::new(None)).lock().ok()?;
    let map = guard.get_or_insert_with(|| {
        let mut m: HashMap<String, String> = HashMap::new();
        for d in desktop_dirs() {
            let Ok(rd) = std::fs::read_dir(&d) else {
                continue;
            };
            for e in rd.flatten() {
                let p = e.path();
                let Some(id) = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_suffix(".desktop"))
                else {
                    continue;
                };
                let Ok(text) = std::fs::read_to_string(&p) else {
                    continue;
                };
                if let Some(prog) = desktop_entry_program(&text) {
                    m.entry(prog).or_insert_with(|| id.to_string());
                }
            }
        }
        m
    });
    map.get(exe_name).cloned()
}

/// The program of a shown desktop entry (see [`exec_program`]).
pub fn desktop_entry_program(text: &str) -> Option<String> {
    let mut in_entry = false;
    let mut exec = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if line == "NoDisplay=true" || line == "Hidden=true" {
            return None;
        }
        if exec.is_none()
            && let Some(v) = line.strip_prefix("Exec=")
        {
            exec = exec_program(v);
        }
    }
    exec
}

/// A bus name that could be an app id: not unique, reverse-DNS, and not
/// one of the shared services every session has.
fn plausible_app_id(name: &str) -> bool {
    !name.starts_with(':')
        && name.contains('.')
        && !name.starts_with("org.freedesktop.")
        && !name.starts_with("org.a11y.")
        && !name.starts_with("org.gtk.")
        && !name.starts_with("ca.desrt.")
        && !name.starts_with("org.gnome.Shell")
        && !name.starts_with("org.gnome.Mutter")
        && !name.starts_with("org.gnome.SessionManager")
        && !name.starts_with("org.gnome.SettingsDaemon")
        && !name.starts_with("org.gnome.ScreenSaver")
}

/// The `name=` of the `[Application]` group of a `.flatpak-info` file.
pub fn flatpak_app_id(info: &str) -> Option<String> {
    let mut in_app = false;
    for line in info.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_app = line == "[Application]";
            continue;
        }
        if in_app && let Some(v) = line.strip_prefix("name=") {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// The app id in a process's cgroup file, from the systemd unit names of
/// the XDG desktop convention: `app[-<launcher>]-<id>-<random>.scope` and
/// `app[-<launcher>]-<id>[@<random>].service`, with `-` inside the id
/// escaped as `\x2d`. Flatpak units are `app-flatpak-<id>-<n>.scope`.
pub fn cgroup_app_id(cgroup: &str) -> Option<String> {
    for line in cgroup.lines() {
        // The unified hierarchy line is `0::<path>`; take every path.
        let path = line.rsplit_once(':').map(|(_, p)| p).unwrap_or(line);
        for part in path.split('/').rev() {
            if let Some(id) = unit_app_id(part) {
                return Some(id);
            }
        }
    }
    None
}

fn unit_app_id(unit: &str) -> Option<String> {
    let rest = unit.strip_prefix("app-")?;
    let body = if let Some(b) = rest.strip_suffix(".scope") {
        // The last `-` part is the random suffix.
        b.rsplit_once('-').map(|(x, _)| x)?
    } else {
        let b = rest.strip_suffix(".service")?;
        b.split_once('@').map(|(x, _)| x).unwrap_or(b)
    };
    // An optional launcher comes first (`gnome`, `flatpak`, `dbus`); it has
    // no dot, and an app id with a dot never starts the body without one.
    let id = match body.split_once('-') {
        Some((launcher, id)) if !launcher.contains('.') && !launcher.contains("\\x2d") => id,
        _ => body,
    };
    let id = unescape(id);
    if id.is_empty() || id.contains('/') {
        None
    } else {
        Some(id)
    }
}

/// systemd's `\xNN` escapes.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1] == b'x'
            && let Ok(v) = u8::from_str_radix(&s[i + 2..i + 4], 16)
        {
            out.push(v as char);
            i += 4;
            continue;
        }
        out.push(b[i] as char);
        i += 1;
    }
    out
}

/// The toolkit name the app's root reports (`GTK`, `Gecko`, `LibreOffice`,
/// `Qt`).
pub fn toolkit(c: &Conn, app: &El) -> Option<String> {
    if app.is_none() {
        return None;
    }
    let v = c
        .prop(&app.bus, El::ROOT, APPLICATION, "ToolkitName")
        .ok()?;
    let s = String::try_from(v).ok()?;
    let s = s.trim().to_string();
    (!s.is_empty()).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_entries_give_the_unlocalized_name() {
        let text = "[Desktop Entry]\nName[de]=Texteditor\nName=Text Editor\nExec=x\n\n[Desktop Action new-window]\nName=New Window\n";
        assert_eq!(desktop_entry_name(text).as_deref(), Some("Text Editor"));
        let action_first = "[Desktop Action a]\nName=New Window\n[Desktop Entry]\nName=Files\n";
        assert_eq!(desktop_entry_name(action_first).as_deref(), Some("Files"));
        assert_eq!(desktop_entry_name("[Desktop Entry]\nName=\n"), None);
        assert_eq!(desktop_name("../etc/passwd"), None);
    }

    #[test]
    fn desktop_entries_name_their_program() {
        assert_eq!(
            exec_program("gnome-calculator").as_deref(),
            Some("gnome-calculator")
        );
        assert_eq!(
            exec_program("/usr/bin/nautilus --new-window %U").as_deref(),
            Some("nautilus")
        );
        assert_eq!(
            exec_program("env GDK_BACKEND=x11 /usr/bin/foo %F").as_deref(),
            Some("foo")
        );
        assert_eq!(exec_program("flatpak run org.x.Y"), None);
        assert_eq!(exec_program("python3 /usr/bin/tool.py"), None);
        let shown = "[Desktop Entry]\nName=Calculator\nExec=gnome-calculator\n";
        assert_eq!(
            desktop_entry_program(shown).as_deref(),
            Some("gnome-calculator")
        );
        let hidden = "[Desktop Entry]\nExec=helper\nNoDisplay=true\n";
        assert_eq!(desktop_entry_program(hidden), None);
    }

    #[test]
    fn cgroup_units_give_app_ids() {
        let gnome = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-gnome-org.gnome.TextEditor-12345.scope\n";
        assert_eq!(
            cgroup_app_id(gnome).as_deref(),
            Some("org.gnome.TextEditor")
        );
        let svc = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.gnome.Nautilus@a1b2.service\n";
        assert_eq!(cgroup_app_id(svc).as_deref(), Some("org.gnome.Nautilus"));
        let bare = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.gnome.Settings.service\n";
        assert_eq!(cgroup_app_id(bare).as_deref(), Some("org.gnome.Settings"));
        let flatpak = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-org.mozilla.firefox-4242.scope\n";
        assert_eq!(
            cgroup_app_id(flatpak).as_deref(),
            Some("org.mozilla.firefox")
        );
        let escaped = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-gnome-my\\x2dapp-77.scope\n";
        assert_eq!(cgroup_app_id(escaped).as_deref(), Some("my-app"));
        let firefox = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-gnome-firefox-9.scope\n";
        assert_eq!(cgroup_app_id(firefox).as_deref(), Some("firefox"));
        // A terminal session or a plain service has no app unit.
        let shell = "0::/user.slice/user-1000.slice/session-3.scope\n";
        assert_eq!(cgroup_app_id(shell), None);
        let svc2 = "0::/user.slice/user-1000.slice/user@1000.service/session.slice/org.gnome.Shell@wayland.service\n";
        assert_eq!(cgroup_app_id(svc2), None);
    }

    #[test]
    fn flatpak_info_names_the_app() {
        let info = "[Application]\nname=org.gnome.Calculator\nruntime=runtime/org.gnome.Platform/x86_64/50\n\n[Instance]\nname=nope\n";
        assert_eq!(
            flatpak_app_id(info).as_deref(),
            Some("org.gnome.Calculator")
        );
        assert_eq!(flatpak_app_id("[Instance]\nname=x\n"), None);
    }

    #[test]
    fn shared_services_are_not_app_ids() {
        assert!(plausible_app_id("org.gnome.TextEditor"));
        assert!(!plausible_app_id(":1.42"));
        assert!(!plausible_app_id("org.freedesktop.portal.Desktop"));
        assert!(!plausible_app_id("org.a11y.Bus"));
        assert!(!plausible_app_id("org.gnome.Shell.Screencast"));
        assert!(!plausible_app_id("firefox"));
    }

    #[test]
    fn no_pid_no_id() {
        assert_eq!(app_id(0), None);
        assert_eq!(app_id(-3), None);
    }
}
