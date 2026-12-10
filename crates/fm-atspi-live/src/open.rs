//! Launching and quitting (package 2): a desktop entry by app id or name,
//! or the entry's Exec line in a systemd scope `app-familiar-<id>-...` so the
//! app id stays discoverable, with the launch hints of LINUX-VIABILITY 4.8
//! (`GNOME_ACCESSIBILITY=1` for Firefox and `QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1`
//! in the environment, `--force-renderer-accessibility` for Chromium and
//! Electron). On GNOME a new window is raised and takes the keyboard
//! (LINUX-SPIKES spike 6); the engine's result should say so (an integrator
//! request: `open_app` answers only a pid). An app that already runs is not
//! started again: `org.freedesktop.Application.Activate` on Files opens a
//! second window (spike 5), so its pid is answered as is. `terminate` sends
//! the app's own `quit` through `org.gtk.Actions` when the app owns its
//! well-known name, else SIGTERM, never through AT-SPI.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use std::collections::HashMap;

use fm_ax_api::{AxErr, OpenSpec, Pid};
use fm_proto::ids::AppSpec;
use zbus::zvariant::Value;

use crate::Conn;
use crate::act;
use crate::enable::{self, CHROMIUM_HINT};
use crate::gtk_actions;

/// How often the launch wait looks for the app on the accessibility bus.
const POLL: Duration = Duration::from_millis(100);

pub fn open_app(c: &Conn, spec: &OpenSpec, timeout: Duration) -> Result<Pid, String> {
    let target = spec.file.as_deref().or(spec.url.as_deref());
    let entry = match &spec.app {
        AppSpec::Pid(pid) => {
            return if process_alive(*pid) {
                Ok(*pid)
            } else {
                Err(format!("no process with pid {pid}"))
            };
        }
        AppSpec::BundleId(id) => {
            find_entry_by_id(id).ok_or_else(|| format!("no desktop entry for the app id {id}"))?
        }
        AppSpec::Name(name) => {
            find_entry_by_name(name).ok_or_else(|| format!("no desktop entry named {name}"))?
        }
        AppSpec::Path(p) => entry_for_path(p)?,
    };
    if let Some(pid) = running_pid(c, &entry.id)
        && target.is_none()
    {
        return Ok(pid);
    }
    let argv = exec_argv(&entry.exec, &entry.name, target)
        .ok_or_else(|| format!("the desktop entry {} has no usable Exec line", entry.id))?;
    let pid = spawn(&entry.id, argv)?;
    wait_for_app(c, &entry.id, pid, timeout)
}

/// Asks app `pid` to quit: its own `quit` action when it owns its
/// well-known name on the session bus (checked against the pid), else
/// SIGTERM. Nothing goes through AT-SPI.
pub fn terminate(c: &Conn, pid: Pid) -> Result<(), String> {
    if pid <= 1 || pid == std::process::id() as Pid {
        return Err(format!("pid {pid} is not an app"));
    }
    let app_id = crate::ident::app_id(pid).or_else(|| scope_app_id(pid));
    if let Some(id) = app_id {
        let (bus_name, path) = gtk_actions::app_object(&id);
        let owner: Option<u32> = act::session_call(
            c,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetConnectionUnixProcessID",
            &(bus_name.as_str(),),
        )
        .ok();
        let lists_quit = || {
            gtk_actions::list(c, &bus_name, &path)
                .map(|l| l.iter().any(|a| a.name == "app.quit" && a.enabled))
                .unwrap_or(false)
        };
        if owner == Some(pid as u32) && lists_quit() {
            let platform: HashMap<&str, Value<'_>> = HashMap::new();
            let none: Vec<Value<'_>> = Vec::new();
            let sent: Result<(), AxErr> = act::session_call(
                c,
                &bus_name,
                &path,
                "org.gtk.Actions",
                "Activate",
                &("quit", none, platform),
            );
            if sent.is_ok() {
                return Ok(());
            }
        }
    }
    // SAFETY: kill(2) with a plain pid and signal number has no memory
    // effects; it only sends the signal.
    let rc = unsafe { libc::kill(pid, libc::SIGTERM) };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!(
            "could not ask pid {pid} to quit: {}",
            std::io::Error::last_os_error()
        ))
    }
}

/// The desktop app id from the process's systemd unit (cgroup), Linux
/// only. Package 1's `ident::app_id` is asked first wherever this is used.
pub fn scope_app_id(pid: Pid) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
        app_id_from_cgroup(&text)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// The app id in a `/proc/<pid>/cgroup` text: the unit name of the last
/// path element, in the XDG forms `app[-<launcher>]-<id>[-<random>].scope`,
/// `app[-<launcher>]-<id>[@<random>].service` and D-Bus activation's
/// `dbus-:<n>-<id>@<n>.service`. Escapes (`\x2d`) are undone.
pub fn app_id_from_cgroup(text: &str) -> Option<String> {
    let line = text.lines().find(|l| l.starts_with("0::"))?;
    let unit = line.rsplit('/').next()?;
    let (stem, scope) = if let Some(s) = unit.strip_suffix(".scope") {
        (s, true)
    } else {
        (unit.strip_suffix(".service")?, false)
    };
    let stem = stem.split('@').next()?;
    let rest = if let Some(r) = stem.strip_prefix("app-") {
        r
    } else {
        // dbus-:1.2-org.gnome.Nautilus
        let r = stem.strip_prefix("dbus-:")?;
        r.split_once('-')?.1
    };
    // A scope ends in a random part after the last dash.
    let rest = if scope {
        match rest.rsplit_once('-') {
            Some((head, tail))
                if !tail.is_empty()
                    && tail.chars().all(|c| c.is_ascii_alphanumeric())
                    && !tail.contains('.') =>
            {
                head
            }
            _ => rest,
        }
    } else {
        rest
    };
    // A launcher prefix has no dot while a reverse-DNS id has one.
    let rest = match rest.split_once('-') {
        Some((launcher, id)) if !launcher.contains('.') && id.contains('.') => id,
        _ => rest,
    };
    let id = rest.replace("\\x2d", "-");
    (!id.is_empty()).then_some(id)
}

/// One `[Desktop Entry]` that launches an application.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DesktopEntry {
    /// The desktop file id without `.desktop` (`org.gnome.TextEditor`).
    pub id: String,
    pub name: String,
    pub exec: String,
    pub dbus_activatable: bool,
}

/// The application entry in a desktop file's text, `None` when it is not
/// one (another type, hidden, no Exec).
pub fn parse_entry(id: &str, text: &str) -> Option<DesktopEntry> {
    let mut in_entry = false;
    let mut e = DesktopEntry {
        id: id.to_string(),
        ..DesktopEntry::default()
    };
    let mut app = false;
    let mut hidden = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim().to_string();
        match k.trim() {
            "Type" => app = v == "Application",
            "Name" => e.name = v,
            "Exec" => e.exec = v,
            "Hidden" => hidden = v == "true",
            "DBusActivatable" => e.dbus_activatable = v == "true",
            _ => {}
        }
    }
    (app && !hidden && !e.exec.is_empty()).then_some(e)
}

/// The argument vector of an Exec line (the Desktop Entry Specification's
/// quoting and field codes): `%f %F %u %U` become `target` (dropped when
/// there is none), `%c` the name, `%%` a percent sign, the other codes are
/// dropped. A target with no code to take it is appended.
pub fn exec_argv(exec: &str, name: &str, target: Option<&str>) -> Option<Vec<String>> {
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut chars = exec.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' if quoted => cur.push(chars.next()?),
            c if c.is_whitespace() && !quoted => {
                if started {
                    words.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            c => {
                cur.push(c);
                started = true;
            }
        }
    }
    if quoted {
        return None;
    }
    if started {
        words.push(cur);
    }
    let mut out = Vec::new();
    let mut used = false;
    for w in words {
        match w.as_str() {
            "%f" | "%F" | "%u" | "%U" => {
                if let Some(t) = target {
                    out.push(t.to_string());
                    used = true;
                }
            }
            "%i" | "%k" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => {}
            "%c" => out.push(name.to_string()),
            _ => {
                let mut s = String::new();
                let mut it = w.chars();
                while let Some(ch) = it.next() {
                    if ch != '%' {
                        s.push(ch);
                        continue;
                    }
                    match it.next() {
                        Some('%') => s.push('%'),
                        Some('c') => s.push_str(name),
                        Some('f' | 'F' | 'u' | 'U') => {
                            if let Some(t) = target {
                                s.push_str(t);
                                used = true;
                            }
                        }
                        _ => {}
                    }
                }
                out.push(s);
            }
        }
    }
    if let Some(t) = target
        && !used
    {
        out.push(t.to_string());
    }
    (!out.is_empty()).then_some(out)
}

/// The `applications` folders to search, most specific first
/// (`$XDG_DATA_HOME`, then each of `$XDG_DATA_DIRS`, then Flatpak's).
fn entry_dirs() -> Vec<PathBuf> {
    crate::platform::application_dirs()
}

fn read_entry(path: &Path) -> Option<DesktopEntry> {
    let id = path.file_stem()?.to_string_lossy().into_owned();
    parse_entry(&id, &std::fs::read_to_string(path).ok()?)
}

fn find_entry_by_id(id: &str) -> Option<DesktopEntry> {
    entry_dirs()
        .into_iter()
        .find_map(|d| read_entry(&d.join(format!("{id}.desktop"))))
}

fn find_entry_by_name(name: &str) -> Option<DesktopEntry> {
    let want = name.trim().trim_end_matches(".desktop").to_lowercase();
    let mut by_exec = None;
    for d in entry_dirs() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "desktop"))
            .collect();
        paths.sort();
        for p in paths {
            let Some(e) = read_entry(&p) else { continue };
            if e.name.to_lowercase() == want || e.id.to_lowercase() == want {
                return Some(e);
            }
            let exe = exec_argv(&e.exec, &e.name, None)
                .and_then(|a| a.first().cloned())
                .unwrap_or_default();
            let exe = exe.rsplit('/').next().unwrap_or("").to_lowercase();
            if by_exec.is_none() && exe == want {
                by_exec = Some(e);
            }
        }
    }
    by_exec
}

/// The installed desktop entry a path stands for (`platform::app_id_at`):
/// a `.desktop` file in an applications folder, or the program an installed
/// entry runs. The entry's own Exec line is what starts; the file given is
/// never run itself, so a script or a renamed copy is no way around the
/// refused apps, which are judged on this entry's app id.
fn entry_for_path(p: &str) -> Result<DesktopEntry, String> {
    let path = crate::platform::expand_home(p).ok_or_else(|| not_an_app(p))?;
    entry_for_path_in(&path, &entry_dirs(), &crate::platform::search_path())
}

/// [`entry_for_path`] with the folders of desktop entries and `$PATH` given.
fn entry_for_path_in(
    path: &Path,
    dirs: &[PathBuf],
    search: &[PathBuf],
) -> Result<DesktopEntry, String> {
    let p = path.display().to_string();
    let id = crate::platform::app_id_at_in(path, dirs, search).ok_or_else(|| not_an_app(&p))?;
    dirs.iter()
        .find_map(|d| read_entry(&d.join(format!("{id}.desktop"))))
        .ok_or_else(|| format!("no desktop entry for the app id {id}"))
}

fn not_an_app(p: &str) -> String {
    format!(
        "{p} is not an installed app: give a desktop entry in an applications folder, the program an installed desktop entry runs, or the app id"
    )
}

/// A running process of app `id`: package 1's app list, else the cgroups.
fn running_pid(c: &Conn, id: &str) -> Option<Pid> {
    if let Some(a) = crate::platform::running_apps(c)
        .into_iter()
        .find(|a| a.app_id() == Some(id))
    {
        return Some(a.pid);
    }
    pids_with_app_id(id).into_iter().min()
}

/// Every process whose systemd unit names app `id` (Linux only).
fn pids_with_app_id(id: &str) -> Vec<Pid> {
    #[cfg(target_os = "linux")]
    {
        let Ok(rd) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        rd.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<Pid>().ok())
            .filter(|pid| scope_app_id(*pid).as_deref() == Some(id))
            .collect()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = id;
        Vec::new()
    }
}

fn process_alive(pid: Pid) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    pid > 0 && unsafe { libc::kill(pid, 0) } == 0
}

/// Starts `argv` for app `id`, in a transient systemd scope when
/// `systemd-run` is there, detached from Familiar's process group.
fn spawn(id: &str, argv: Vec<String>) -> Result<Pid, String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let exe = argv[0].rsplit('/').next().unwrap_or("").to_string();
    let mut args = argv;
    if enable::hint_for(&exe, false) == Some(CHROMIUM_HINT)
        && !args.iter().any(|a| a == "--force-renderer-accessibility")
    {
        args.insert(1, "--force-renderer-accessibility".to_string());
    }
    let systemd_run = Path::new("/usr/bin/systemd-run");
    let mut cmd = if systemd_run.exists() {
        let unit = format!(
            "app-familiar-{}-{}x{}",
            unit_escape(id),
            std::process::id(),
            unique()
        );
        let mut c = Command::new(systemd_run);
        c.args(["--user", "--scope", "--quiet", "--collect"])
            .arg(format!("--unit={unit}"))
            .arg("--")
            .args(&args);
        c
    } else {
        let mut c = Command::new(&args[0]);
        c.args(&args[1..]);
        c
    };
    cmd.env("GNOME_ACCESSIBILITY", "1")
        .env("QT_LINUX_ACCESSIBILITY_ALWAYS_ON", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", args[0]))?;
    let pid = child.id() as Pid;
    // Reap it whenever it ends, so it never stays a zombie.
    std::thread::Builder::new()
        .name("fm-atspi-reap".into())
        .spawn(move || {
            let _ = child.wait();
        })
        .map_err(|e| e.to_string())?;
    Ok(pid)
}

/// A number no two launches of this process share.
fn unique() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}

/// An app id as a unit name part: `-` becomes `\x2d` (systemd-escape), any
/// character outside the unit name alphabet becomes `_`.
pub fn unit_escape(id: &str) -> String {
    let mut s = String::new();
    for ch in id.chars() {
        match ch {
            '-' => s.push_str("\\x2d"),
            c if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == ':' => s.push(c),
            _ => s.push('_'),
        }
    }
    s
}

/// Waits until the started process (or, when it handed over to an
/// instance that already ran and quit, that instance) is on the
/// accessibility bus, up to `timeout`. A process still alive at the end is
/// answered too: Firefox without accessibility never registers.
fn wait_for_app(c: &Conn, id: &str, pid: Pid, timeout: Duration) -> Result<Pid, String> {
    let start = Instant::now();
    loop {
        if act::app_root_of_pid(c, pid).is_some() {
            return Ok(pid);
        }
        if !process_alive(pid) {
            // Handed over to an instance that was already running.
            if let Some(other) = running_pid(c, id) {
                return Ok(other);
            }
            if start.elapsed() > POLL * 5 {
                return Err(format!("{id} quit right after it started"));
            }
        }
        if start.elapsed() >= timeout {
            return if process_alive(pid) {
                Ok(pid)
            } else {
                Err(format!("{id} did not start within {} s", timeout.as_secs()))
            };
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_ids_from_cgroups() {
        let cg =
            |u: &str| format!("0::/user.slice/user-1000.slice/user@1000.service/app.slice/{u}\n");
        assert_eq!(
            app_id_from_cgroup(&cg("app-gnome-org.gnome.TextEditor-4211.scope")).as_deref(),
            Some("org.gnome.TextEditor")
        );
        assert_eq!(
            app_id_from_cgroup(&cg("app-familiar-org.gnome.Calculator-12.scope")).as_deref(),
            Some("org.gnome.Calculator")
        );
        assert_eq!(
            app_id_from_cgroup(&cg("app-firefox-9876.scope")).as_deref(),
            Some("firefox")
        );
        assert_eq!(
            app_id_from_cgroup(&cg("app-gnome-org.gnome.Nautilus@b2c1.service")).as_deref(),
            Some("org.gnome.Nautilus")
        );
        assert_eq!(
            app_id_from_cgroup(&cg("dbus-:1.2-org.gnome.Nautilus@0.service")).as_deref(),
            Some("org.gnome.Nautilus")
        );
        assert_eq!(
            app_id_from_cgroup(&cg("app-gnome-org.example.my\\x2dapp-77.scope")).as_deref(),
            Some("org.example.my-app")
        );
        assert_eq!(app_id_from_cgroup(&cg("session-2.scope")), None);
        assert_eq!(app_id_from_cgroup(&cg("gnome-shell.service")), None);
        assert_eq!(app_id_from_cgroup(""), None);
    }

    #[test]
    fn a_path_opens_the_installed_entry_never_the_file_given() {
        let d = std::env::var_os("FM_TEST_SCRATCH")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("fm-atspi-open-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let apps = d.join("applications");
        let bin = d.join("bin");
        let elsewhere = d.join("home/saved");
        for f in [&apps, &bin, &elsewhere] {
            std::fs::create_dir_all(f).unwrap();
        }
        std::fs::write(
            apps.join("org.gnome.TextEditor.desktop"),
            "[Desktop Entry]\nType=Application\nName=Text Editor\nExec=gnome-text-editor %U\n",
        )
        .unwrap();
        std::fs::write(bin.join("gnome-text-editor"), "").unwrap();
        std::fs::write(elsewhere.join("gnome-text-editor"), "#!/bin/sh\n").unwrap();
        std::fs::write(elsewhere.join("script.sh"), "#!/bin/sh\n").unwrap();
        std::fs::write(
            elsewhere.join("mine.desktop"),
            "[Desktop Entry]\nType=Application\nName=Mine\nExec=/tmp/anything\n",
        )
        .unwrap();
        let (dirs, search) = (vec![apps.clone()], vec![bin.clone()]);
        // The program the entry runs: the entry, with its own Exec line.
        let e = entry_for_path_in(&bin.join("gnome-text-editor"), &dirs, &search).unwrap();
        assert_eq!(e.id, "org.gnome.TextEditor");
        assert_eq!(e.exec, "gnome-text-editor %U");
        // The entry file itself.
        let e =
            entry_for_path_in(&apps.join("org.gnome.TextEditor.desktop"), &dirs, &search).unwrap();
        assert_eq!(e.exec, "gnome-text-editor %U");
        // A script, a renamed copy and a desktop file outside the
        // applications folders are refused; nothing would run them.
        for p in [
            elsewhere.join("script.sh"),
            elsewhere.join("gnome-text-editor"),
            elsewhere.join("mine.desktop"),
        ] {
            let err = entry_for_path_in(&p, &dirs, &search).unwrap_err();
            assert!(err.contains("is not an installed app"), "{err}");
            assert!(err.contains("app id"), "{err}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn desktop_entries_parse() {
        let text = "[Desktop Entry]\nName=Text Editor\nName[de]=Texteditor\nExec=gnome-text-editor %U\nType=Application\nDBusActivatable=true\n\n[Desktop Action new-window]\nName=New Window\nExec=gnome-text-editor --new-window\n";
        let e = parse_entry("org.gnome.TextEditor", text).unwrap();
        assert_eq!(e.name, "Text Editor");
        assert_eq!(e.exec, "gnome-text-editor %U");
        assert!(e.dbus_activatable);
        assert!(parse_entry("x", "[Desktop Entry]\nType=Link\nExec=x\n").is_none());
        assert!(
            parse_entry(
                "x",
                "[Desktop Entry]\nType=Application\nExec=x\nHidden=true\n"
            )
            .is_none()
        );
    }

    #[test]
    fn exec_lines_become_argument_vectors() {
        assert_eq!(
            exec_argv("gnome-text-editor %U", "Text Editor", None).unwrap(),
            vec!["gnome-text-editor"]
        );
        assert_eq!(
            exec_argv("gnome-text-editor %U", "T", Some("/tmp/a b.txt")).unwrap(),
            vec!["gnome-text-editor", "/tmp/a b.txt"]
        );
        assert_eq!(
            exec_argv("\"/opt/My App/app\" --name=%c %i 100%%", "Mine", None).unwrap(),
            vec!["/opt/My App/app", "--name=Mine", "100%"]
        );
        assert_eq!(
            exec_argv("firefox", "Firefox", Some("https://example.org")).unwrap(),
            vec!["firefox", "https://example.org"]
        );
        assert_eq!(
            exec_argv("sh -c \"echo \\\"hi\\\"\"", "x", None).unwrap(),
            vec!["sh", "-c", "echo \"hi\""]
        );
        assert!(exec_argv("\"unclosed", "x", None).is_none());
        assert!(exec_argv("   ", "x", None).is_none());
    }

    #[test]
    fn unit_names_escape_dashes() {
        assert_eq!(unit_escape("org.gnome.TextEditor"), "org.gnome.TextEditor");
        assert_eq!(unit_escape("my-app"), "my\\x2dapp");
        assert_eq!(unit_escape("a b"), "a_b");
    }

    #[test]
    fn a_pid_spec_answers_a_live_process_only() {
        assert!(process_alive(std::process::id() as Pid));
        assert!(!process_alive(0));
    }
}
