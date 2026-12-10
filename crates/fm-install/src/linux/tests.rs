//! setup, update, doctor and uninstall on Linux, run on the Mac against a
//! scratch `HOME` and `XDG_RUNTIME_DIR` (LINUX-PACKAGES.md package 4). The
//! build's helper is a small shell script that answers `version` and
//! `status`, run for real; systemctl, busctl, gsettings, rpm and claude are
//! fakes; `/proc` is a scratch folder. Nothing outside the scratch folder is
//! written (RecordingFs refuses it).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use fm_proto::paths::Env;
use serde_json::{Value, json};

use crate::Opts;
use crate::ctx::Ctx;
use crate::fake::{BufConsole, FakeClock, FakeRunner, FakeTrash, RecordingFs};
use crate::sys::{Cmd, Output};

use super::layout::Layout;
use super::probe::Session;

/// 2026-12-08T12:00:00Z
const NOW: u64 = 1_796_731_200;

static N: AtomicU32 = AtomicU32::new(0);

/// A fresh folder for one test, under `FM_TEST_SCRATCH` when set.
pub(crate) fn scratch(name: &str) -> PathBuf {
    let base = std::env::var_os("FM_TEST_SCRATCH")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("fm-install-linux").join(format!(
        "{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn exec(p: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A build folder like scripts/build-linux.sh makes, with a helper that
/// reports `commit`.
fn make_build(dir: &Path, commit: &str) {
    exec(
        &dir.join("familiar-desktop"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n  version) echo \"familiar-desktop 0.1.0 (commit {commit})\" ;;\n  status) echo '{{\"version\":\"0.1.0\",\"commit\":\"{commit}\"}}' ;;\n  *) exit 2 ;;\nesac\n"
        ),
    );
    exec(
        &dir.join("familiar-desktop-app"),
        &format!("#!/bin/sh\n# daemon {commit}\nexit 0\n"),
    );
}

fn inactive() -> Output {
    Output {
        code: 3,
        stdout: "inactive\n".into(),
        stderr: String::new(),
    }
}

/// The desktop as the test machine has it: GNOME on Wayland, the bus answering,
/// toolkit-accessibility off, at-spi2-core 2.60.1, units inactive.
fn desktop_runner() -> FakeRunner {
    FakeRunner::new()
        .passthrough("familiar-desktop")
        .passthrough("ln")
        .on("systemctl --user daemon-reload", Output::ok_with(""))
        .on("systemctl --user start", Output::ok_with(""))
        .on("systemctl --user stop", Output::ok_with(""))
        .on("systemctl --user is-active", inactive())
        .on(
            "busctl --user call org.a11y.Bus",
            Output::ok_with("s \"unix:path=/run/user/1000/at-spi/bus_0,guid=0123abcd\"\n"),
        )
        .on("busctl --user get-property", Output::ok_with("b false\n"))
        .on("gsettings get", Output::ok_with("false\n"))
        .on("gsettings set", Output::ok_with(""))
        .on("rpm -q", Output::ok_with("2.60.1\n"))
        .on_fn("claude mcp add-json", |c: &Cmd| {
            let file = home_of(c).join(".claude.json");
            let mut v = read_json(&file);
            let entry: Value = serde_json::from_str(&c.args[5]).unwrap();
            v["mcpServers"][c.args[4].as_str()] = entry;
            std::fs::write(&file, v.to_string()).unwrap();
            Output::ok_with("")
        })
        .on_fn("claude mcp remove", |c: &Cmd| {
            let file = home_of(c).join(".claude.json");
            let mut v = read_json(&file);
            if let Some(m) = v["mcpServers"].as_object_mut() {
                m.remove(c.args[4].as_str());
            }
            std::fs::write(&file, v.to_string()).unwrap();
            Output::ok_with("")
        })
}

fn home_of(c: &Cmd) -> PathBuf {
    PathBuf::from(&c.env.iter().find(|(k, _)| k == "HOME").unwrap().1)
}

fn read_json(p: &Path) -> Value {
    std::fs::read_to_string(p)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}))
}

struct Rig {
    root: PathBuf,
    home: PathBuf,
    build: PathBuf,
    session: Session,
    runner: FakeRunner,
    fs: RecordingFs,
    trash: FakeTrash,
    clock: FakeClock,
    con: BufConsole,
}

impl Rig {
    fn new(name: &str, runner: FakeRunner) -> Rig {
        let root = scratch(name);
        let home = root.join("home");
        // Both clients' files, each with another server that must stay.
        std::fs::create_dir_all(home.join(".pi/agent")).unwrap();
        std::fs::write(
            home.join(".pi/agent/mcp.json"),
            "{\"mcpServers\":{\"other\":{\"command\":\"/x\"}}}\n",
        )
        .unwrap();
        std::fs::write(
            home.join(".claude.json"),
            "{\"mcpServers\":{\"other\":{\"type\":\"stdio\",\"command\":\"/x\"}}}",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("run")).unwrap();
        std::fs::create_dir_all(root.join("proc")).unwrap();
        let build = root.join("familiar-build");
        make_build(&build, "abc1234");
        let session = Session {
            session_type: Some("wayland".into()),
            desktop: Some("GNOME".into()),
            runtime_dir: Some(root.join("run")),
            exe: Some(build.join("familiar-desktop")),
            proc_root: root.join("proc"),
            arch: "x86_64".into(),
        };
        Rig {
            fs: RecordingFs::new(&[&root]),
            trash: FakeTrash::new(root.join("Trash")),
            clock: FakeClock::at(NOW),
            con: BufConsole::new(),
            runner,
            session,
            build,
            home,
            root,
        }
    }

    fn env(&self) -> Env {
        Env {
            home: self.home.clone(),
            sock_override: None,
            user_temp: self.root.join("run"),
        }
    }

    fn layout(&self) -> Layout {
        Layout::of(&self.env())
    }

    fn ctx(&self) -> Ctx<'_> {
        let mut c = Ctx::new(
            self.env(),
            &self.runner,
            &self.fs,
            &self.trash,
            &self.clock,
            &self.con,
        );
        c.claude = Some(PathBuf::from("/fake/bin/claude"));
        c
    }

    fn run(&self, cmd: &str, o: &Opts) -> i32 {
        super::run(&self.ctx(), &self.session, cmd, o)
    }

    fn text(&self) -> String {
        self.con.text()
    }

    /// Every path under HOME, relative, folders with a trailing `/`.
    fn listing(&self) -> BTreeSet<String> {
        fn walk(base: &Path, dir: &Path, out: &mut BTreeSet<String>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                let rel = p.strip_prefix(base).unwrap().display().to_string();
                let m = std::fs::symlink_metadata(&p).unwrap();
                if m.is_dir() {
                    out.insert(format!("{rel}/"));
                    walk(base, &p, out);
                } else {
                    out.insert(rel);
                }
            }
        }
        let mut s = BTreeSet::new();
        walk(&self.home, &self.home, &mut s);
        s
    }
}

fn yes() -> Opts {
    Opts {
        yes: true,
        ..Opts::default()
    }
}

fn lines_starting<'a>(text: &'a str, prefix: &str) -> Vec<&'a str> {
    text.lines().filter(|l| l.starts_with(prefix)).collect()
}

// --- setup ------------------------------------------------------------------------

#[test]
fn setup_installs_writes_units_registers_and_is_clean() {
    let rig = Rig::new("setup", desktop_runner());
    let code = rig.run("setup", &yes());
    let text = rig.text();
    assert_eq!(code, 0, "{text}");
    let l = rig.layout();

    // The binaries, executable, and the link.
    for b in ["familiar-desktop", "familiar-desktop-app"] {
        use std::os::unix::fs::PermissionsExt;
        let m = std::fs::metadata(l.install_dir.join(b)).unwrap();
        assert!(m.permissions().mode() & 0o111 != 0, "{b} is executable");
    }
    assert_eq!(std::fs::read_link(&l.bin_link).unwrap(), l.helper);

    // The units, verbatim, and started but never enabled.
    assert_eq!(
        std::fs::read_to_string(l.unit("familiar-desktop.socket")).unwrap(),
        super::units::SOCKET_TEXT
    );
    assert_eq!(
        std::fs::read_to_string(l.unit("familiar-desktop.service")).unwrap(),
        super::units::SERVICE_TEXT
    );
    assert!(rig.runner.ran("systemctl --user daemon-reload"));
    assert!(
        rig.runner
            .ran("systemctl --user start familiar-desktop.socket")
    );
    assert!(
        !rig.runner.lines().iter().any(|l| l.contains("enable")),
        "never enabled"
    );
    assert!(
        !rig.runner.ran("gsettings set"),
        "the setting is left alone"
    );

    // The record.
    let rec: Value = read_json(&l.build_json);
    assert_eq!(rec["version"], "0.1.0");
    assert_eq!(rec["commit"], "abc1234");
    assert_eq!(rec["toolkit_accessibility_changed"], false);
    assert_eq!(rec["source"], rig.build.display().to_string());

    // Both clients, other entries kept.
    let helper = l.helper.display().to_string();
    let claude = read_json(&rig.home.join(".claude.json"));
    let c = &claude["mcpServers"]["familiar-desktop"];
    assert_eq!(c["command"], helper);
    assert_eq!(c["args"], json!(["mcp"]));
    assert_eq!(c["timeout"], 190_000);
    assert!(claude["mcpServers"]["other"].is_object());
    let pi = read_json(&rig.home.join(".pi/agent/mcp.json"));
    let e = &pi["mcpServers"]["familiar-desktop"];
    assert_eq!(e["command"], helper);
    assert_eq!(e["exposure"], "direct");
    assert!(
        e["description"]
            .as_str()
            .unwrap()
            .starts_with("Familiar for Linux")
    );
    assert!(pi["mcpServers"]["other"].is_object());

    // Doctor clean, and the next step.
    assert!(lines_starting(&text, "fail").is_empty(), "{text}");
    assert!(lines_starting(&text, "todo").is_empty(), "{text}");
    assert!(
        text.contains("next   In Claude Code, ask: use familiar-desktop to list my open apps"),
        "{text}"
    );
    assert!(
        !text.contains("familiar-mac") && !text.contains("Familiar for Mac"),
        "Linux text names the Linux product: {text}"
    );
}

#[test]
fn setup_again_changes_nothing() {
    let rig = Rig::new("setup-again", desktop_runner());
    assert_eq!(rig.run("setup", &yes()), 0, "{}", rig.text());
    let writes = rig.fs.writes().len();
    let calls = rig.runner.lines().len();
    assert_eq!(rig.run("setup", &yes()), 0, "{}", rig.text());
    let text = rig.text();
    assert!(text.contains("already holds this build"), "{text}");
    assert!(
        text.contains("unit familiar-desktop.socket: unchanged"),
        "{text}"
    );
    assert!(
        text.contains("Claude Code: \"familiar-desktop\" registered (unchanged)"),
        "{text}"
    );
    assert!(
        text.contains("pi: \"familiar-desktop\" in ~/.pi/agent/mcp.json (unchanged)"),
        "{text}"
    );
    // Only build.json is written again (its time), and no reload or stop.
    let new_writes = rig.fs.writes()[writes..].to_vec();
    assert!(
        new_writes.iter().all(|w| w.ends_with("build.json")),
        "{new_writes:?}"
    );
    let new_calls = rig.runner.lines()[calls..].to_vec();
    assert!(
        !new_calls
            .iter()
            .any(|c| c.contains("daemon-reload") || c.starts_with("systemctl --user stop")),
        "{new_calls:?}"
    );
}

#[test]
fn setup_dry_run_writes_nothing() {
    let rig = Rig::new("setup-dry", desktop_runner());
    let o = Opts {
        dry_run: true,
        ..Opts::default()
    };
    assert_eq!(rig.run("setup", &o), 0, "{}", rig.text());
    assert!(rig.fs.writes().is_empty(), "{:?}", rig.fs.writes());
    assert!(!rig.runner.ran("systemctl"), "{:?}", rig.runner.lines());
    assert!(!rig.runner.ran("claude"));
    assert!(!rig.runner.ran("ln"));
    let text = rig.text();
    assert!(text.contains("would copy the build"), "{text}");
    assert!(
        text.contains("unit familiar-desktop.socket: would write"),
        "{text}"
    );
    assert!(text.ends_with("dry    nothing was changed."), "{text}");
}

#[test]
fn setup_without_a_terminal_or_yes_applies_nothing() {
    let rig = Rig::new("setup-noyes", desktop_runner());
    assert_eq!(rig.run("setup", &Opts::default()), crate::EXIT_NOT_APPLIED);
    assert!(rig.fs.writes().is_empty());
    assert!(
        rig.text()
            .contains("Run familiar-desktop setup --yes to apply"),
        "{}",
        rig.text()
    );
}

#[test]
fn setup_needs_a_build() {
    let mut rig = Rig::new("setup-nobuild", desktop_runner());
    rig.session.exe = Some(rig.root.join("elsewhere/familiar-desktop"));
    assert_eq!(rig.run("setup", &yes()), 1);
    assert!(rig.text().contains("no build to install"), "{}", rig.text());
    assert!(rig.fs.writes().is_empty());

    // --repo names it: the folder itself or a checkout's target/linux/<arch>.
    let checkout = rig.root.join("checkout");
    make_build(&checkout.join("target/linux/x86_64"), "fff0001");
    let o = Opts {
        repo: Some(checkout),
        ..yes()
    };
    assert_eq!(rig.run("setup", &o), 0, "{}", rig.text());
    assert_eq!(read_json(&rig.layout().build_json)["commit"], "fff0001");
    let bad = Opts {
        repo: Some(rig.root.join("nothing-here")),
        ..yes()
    };
    assert_eq!(rig.run("setup", &bad), 1);
    assert!(
        rig.text().contains("holds no Linux build"),
        "{}",
        rig.text()
    );
}

#[test]
fn setup_from_the_installed_copy_copies_nothing() {
    let mut rig = Rig::new("setup-installed", desktop_runner());
    assert_eq!(rig.run("setup", &yes()), 0, "{}", rig.text());
    rig.session.exe = Some(rig.layout().helper);
    assert_eq!(rig.run("setup", &yes()), 0, "{}", rig.text());
    assert!(
        rig.text()
            .contains("this is the installed copy; nothing to copy")
    );
}

#[test]
fn setup_leaves_a_foreign_command_alone() {
    let rig = Rig::new("setup-foreign-link", desktop_runner());
    let l = rig.layout();
    std::fs::create_dir_all(l.bin_link.parent().unwrap()).unwrap();
    std::fs::write(&l.bin_link, "#!/bin/sh\n").unwrap();
    rig.run("setup", &yes());
    assert!(
        rig.text()
            .contains("~/.local/bin/familiar-desktop is a file, not Familiar's link: left alone"),
        "{}",
        rig.text()
    );
    assert_eq!(std::fs::read_to_string(&l.bin_link).unwrap(), "#!/bin/sh\n");
}

// --- update -----------------------------------------------------------------------

#[test]
fn update_swaps_in_the_new_build_and_keeps_settings() {
    let mut rig = Rig::new("update", desktop_runner());
    assert_eq!(rig.run("setup", &yes()), 0, "{}", rig.text());
    let l = rig.layout();
    let settings = l.config_dir.join("settings.json");
    std::fs::write(&settings, "{\"mine\":true}\n").unwrap();
    let before_calls = rig.runner.lines().len();

    let newer = rig.root.join("familiar-build-2");
    make_build(&newer, "def5678");
    rig.session.exe = Some(newer.join("familiar-desktop"));
    let code = rig.run("update", &Opts::default());
    let text = rig.text();
    assert_eq!(code, 0, "{text}");

    assert_eq!(
        std::fs::read_to_string(&settings).unwrap(),
        "{\"mine\":true}\n"
    );
    let daemon = std::fs::read_to_string(&l.daemon).unwrap();
    assert!(daemon.contains("def5678"), "the new daemon is in place");
    assert_eq!(read_json(&l.build_json)["commit"], "def5678");
    assert!(
        text.contains("updated from 0.1.0 (commit abc1234) to 0.1.0 (commit def5678)"),
        "{text}"
    );
    // The old copy went to the Trash and the staging folder is gone.
    assert!(rig.trash.items().contains(&l.staged));
    assert!(!l.staging_dir.exists());
    // Stopped (socket first) before the swap, started again after.
    let calls = rig.runner.lines()[before_calls..].to_vec();
    let stop = calls
        .iter()
        .position(|c| c == "systemctl --user stop familiar-desktop.socket familiar-desktop.service")
        .expect("stopped");
    let start = calls
        .iter()
        .rposition(|c| c == "systemctl --user start familiar-desktop.socket")
        .expect("started");
    assert!(stop < start, "{calls:?}");
    let swaps = rig
        .fs
        .writes()
        .iter()
        .filter(|w| w.starts_with("swap"))
        .count();
    assert_eq!(swaps, 2, "one exchange of two folders");

    // The same build again: nothing swapped.
    assert_eq!(rig.run("update", &Opts::default()), 0, "{}", rig.text());
    assert!(
        rig.text()
            .contains("already installed: 0.1.0 (commit def5678)")
    );
    let swaps_after = rig
        .fs
        .writes()
        .iter()
        .filter(|w| w.starts_with("swap"))
        .count();
    assert_eq!(swaps_after, swaps);
}

#[test]
fn update_refuses_without_an_install_or_from_the_installed_copy() {
    let mut rig = Rig::new("update-refuse", desktop_runner());
    assert_eq!(rig.run("update", &Opts::default()), 1);
    assert!(
        rig.text().contains("run familiar-desktop setup first"),
        "{}",
        rig.text()
    );
    assert_eq!(rig.run("setup", &yes()), 0, "{}", rig.text());
    rig.session.exe = Some(rig.layout().helper);
    assert_eq!(rig.run("update", &Opts::default()), 1);
    assert!(
        rig.text()
            .contains("this is the installed copy: run update from the new build's folder"),
        "{}",
        rig.text()
    );
}

#[test]
fn update_dry_run_writes_nothing() {
    let mut rig = Rig::new("update-dry", desktop_runner());
    assert_eq!(rig.run("setup", &yes()), 0, "{}", rig.text());
    let writes = rig.fs.writes().len();
    let newer = rig.root.join("familiar-build-2");
    make_build(&newer, "def5678");
    rig.session.exe = Some(newer.join("familiar-desktop"));
    let o = Opts {
        dry_run: true,
        ..Opts::default()
    };
    assert_eq!(rig.run("update", &o), 0, "{}", rig.text());
    assert_eq!(rig.fs.writes().len(), writes);
    assert!(
        rig.text().contains(
            "would stop familiar-desktop.socket and the daemon, swap in 0.1.0 (commit def5678)"
        ),
        "{}",
        rig.text()
    );
}

// --- uninstall --------------------------------------------------------------------

#[test]
fn uninstall_leaves_nothing_behind() {
    let rig = Rig::new("uninstall", desktop_runner());
    let before = rig.listing();
    assert_eq!(rig.run("setup", &yes()), 0, "{}", rig.text());
    let l = rig.layout();
    // What the daemon writes while it runs, and the socket folder systemd made.
    std::fs::write(l.config_dir.join("settings.json"), "{}").unwrap();
    std::fs::create_dir_all(&l.logs_dir).unwrap();
    std::fs::write(l.logs_dir.join("app.log"), "x").unwrap();
    std::fs::create_dir_all(&l.cache_dir).unwrap();
    std::fs::create_dir_all(l.socket.parent().unwrap()).unwrap();

    let code = rig.run("uninstall", &yes());
    let text = rig.text();
    assert_eq!(code, 0, "{text}");
    assert!(
        rig.runner
            .ran("systemctl --user stop familiar-desktop.socket familiar-desktop.service")
    );
    assert!(
        text.contains("toolkit-accessibility left as it is (setup did not change it)"),
        "{text}"
    );
    assert!(!rig.runner.ran("gsettings set"));

    // Only the dated backups of the two client files remain.
    let after = rig.listing();
    let added: Vec<&String> = after.difference(&before).collect();
    assert!(
        added.iter().all(|p| p.starts_with(".claude.json.bak-")
            || p.starts_with(".pi/agent/mcp.json.bak-")),
        "left behind: {added:?}\n{text}"
    );
    let removed: Vec<&String> = before.difference(&after).collect();
    assert!(removed.is_empty(), "removed: {removed:?}");
    assert!(
        !l.socket.parent().unwrap().exists(),
        "the empty socket folder is gone"
    );

    // Both entries are gone, the other servers stay.
    let claude = read_json(&rig.home.join(".claude.json"));
    assert!(claude["mcpServers"].get("familiar-desktop").is_none());
    assert!(claude["mcpServers"]["other"].is_object());
    let pi = read_json(&rig.home.join(".pi/agent/mcp.json"));
    assert!(pi["mcpServers"].get("familiar-desktop").is_none());
    assert!(pi["mcpServers"]["other"].is_object());

    // Everything went to the Trash, nothing was deleted.
    let trashed = rig.trash.items();
    for p in [
        &l.install_dir,
        &l.config_dir,
        &l.logs_dir,
        &l.cache_dir,
        &l.bin_link,
    ] {
        assert!(
            trashed.contains(p),
            "{} in the Trash: {trashed:?}",
            p.display()
        );
    }
    assert!(trashed.contains(&l.unit("familiar-desktop.socket")));
}

#[test]
fn uninstall_keeps_folders_that_were_there_before() {
    let rig = Rig::new("uninstall-existing", desktop_runner());
    for d in [".local/bin", ".local/lib", ".config/systemd/user"] {
        std::fs::create_dir_all(rig.home.join(d)).unwrap();
    }
    std::fs::write(rig.home.join(".local/bin/other-tool"), "").unwrap();
    let before = rig.listing();
    assert_eq!(rig.run("setup", &yes()), 0, "{}", rig.text());
    assert_eq!(rig.run("uninstall", &yes()), 0, "{}", rig.text());
    let after = rig.listing();
    let gone: Vec<&String> = before.difference(&after).collect();
    assert!(gone.is_empty(), "{gone:?}");
    assert!(rig.home.join(".local/lib").is_dir());
}

#[test]
fn uninstall_switches_the_setting_off_only_when_setup_switched_it_on() {
    let rig = Rig::new("uninstall-a11y", desktop_runner());
    assert_eq!(rig.run("setup", &yes()), 0, "{}", rig.text());
    let l = rig.layout();
    let mut rec = read_json(&l.build_json);
    rec["toolkit_accessibility_changed"] = json!(true);
    std::fs::write(&l.build_json, rec.to_string()).unwrap();
    assert_eq!(rig.run("uninstall", &yes()), 0, "{}", rig.text());
    assert!(
        rig.runner
            .ran("gsettings set org.gnome.desktop.interface toolkit-accessibility false")
    );
    assert!(
        rig.text()
            .contains("switched toolkit-accessibility off again, as it was before setup")
    );
}

#[test]
fn uninstall_dry_run_and_purge() {
    let rig = Rig::new("uninstall-dry", desktop_runner());
    assert_eq!(rig.run("setup", &yes()), 0, "{}", rig.text());
    let audit = rig.env().audit_root().join("s1");
    std::fs::create_dir_all(&audit).unwrap();
    std::fs::write(audit.join("mac-actions.jsonl"), "{}\n").unwrap();
    std::fs::write(audit.join("browser.jsonl"), "{}\n").unwrap();
    let writes = rig.fs.writes().len();
    let o = Opts {
        dry_run: true,
        purge: true,
        ..Opts::default()
    };
    assert_eq!(rig.run("uninstall", &o), 0, "{}", rig.text());
    assert_eq!(rig.fs.writes().len(), writes, "a dry run writes nothing");
    assert!(rig.trash.items().is_empty());
    assert!(
        rig.text().contains("audits: would move 1 audit file(s)"),
        "{}",
        rig.text()
    );

    let purge = Opts {
        purge: true,
        ..yes()
    };
    assert_eq!(rig.run("uninstall", &purge), 0, "{}", rig.text());
    assert!(!audit.join("mac-actions.jsonl").exists());
    assert!(
        audit.join("browser.jsonl").exists(),
        "the browser's files stay"
    );
}

// --- doctor -----------------------------------------------------------------------

/// Runs doctor and returns (exit code, the line of the check `name` and its
/// hint line, if any).
fn doctor_line(rig: &Rig, name: &str) -> (i32, String) {
    let before = rig.con.lines().len();
    let code = rig.run("doctor", &Opts::default());
    let lines = rig.con.lines()[before..].to_vec();
    let want = format!(" {name}: ");
    let Some(i) = lines
        .iter()
        .position(|l| !l.starts_with("       ") && l.contains(&want))
    else {
        return (code, String::new());
    };
    let mut out = vec![lines[i].clone()];
    if let Some(next) = lines.get(i + 1).filter(|l| l.starts_with("       ")) {
        out.push(next.clone());
    }
    (code, out.join("\n"))
}

fn installed(name: &str, runner: FakeRunner) -> Rig {
    let rig = Rig::new(name, runner);
    assert_eq!(rig.run("setup", &yes()), 0, "{}", rig.text());
    rig
}

#[test]
fn doctor_bus_missing() {
    let runner = desktop_runner().on(
        "busctl --user call org.a11y.Bus",
        Output::fail(
            1,
            "Call failed: The name org.a11y.Bus was not provided by any .service files\n",
        ),
    );
    let rig = installed_or_not("doctor-bus", runner);
    let (code, line) = doctor_line(&rig, "accessibility_bus");
    assert_eq!(code, 1);
    assert_eq!(
        line,
        "fail   accessibility_bus: the accessibility bus does not answer (Call failed: The name org.a11y.Bus was not provided by any .service files)\n       the bus comes with at-spi2-core, which GNOME always installs: run doctor inside the desktop session; if it still fails, check: systemctl --user status at-spi-dbus-bus.service"
    );
}

/// setup ends with doctor, which fails when the bus is missing; doctor's
/// own lines are what the test reads.
fn installed_or_not(name: &str, runner: FakeRunner) -> Rig {
    let rig = Rig::new(name, runner);
    rig.run("setup", &yes());
    rig
}

#[test]
fn doctor_accessibility_off_is_fine() {
    let rig = installed("doctor-a11y-off", desktop_runner());
    let (code, line) = doctor_line(&rig, "accessibility_setting");
    assert_eq!(code, 0, "{}", rig.text());
    assert_eq!(
        line,
        "ok     accessibility_setting: toolkit-accessibility is off, and stays off: GTK 4 and LibreOffice apps are on the bus without it, and Firefox needs GNOME_ACCESSIBILITY=1 instead (see the firefox line)"
    );
    let on = installed(
        "doctor-a11y-on",
        desktop_runner().on("busctl --user get-property", Output::ok_with("b true\n")),
    );
    assert_eq!(
        doctor_line(&on, "accessibility_setting").1,
        "ok     accessibility_setting: toolkit-accessibility is on"
    );
}

#[test]
fn doctor_x11_session() {
    let mut rig = installed("doctor-x11", desktop_runner());
    rig.session.session_type = Some("x11".into());
    let (code, line) = doctor_line(&rig, "session_type");
    assert_eq!(code, 0, "a warning, not a failure");
    assert_eq!(
        line,
        "warn   session_type: an X11 session: Familiar for Linux is built and tested on Wayland\n       reading and pressing through accessibility work the same; window positions are untested on X11. Log in with the Wayland session when you can"
    );
    rig.session.session_type = Some("tty".into());
    let (_, tty) = doctor_line(&rig, "session_type");
    assert!(
        tty.starts_with(
            "warn   session_type: not inside a desktop session (XDG_SESSION_TYPE is tty)"
        ),
        "{tty}"
    );
}

#[test]
fn doctor_non_gnome_desktop() {
    let mut rig = installed("doctor-kde", desktop_runner());
    rig.session.desktop = Some("KDE".into());
    let (code, line) = doctor_line(&rig, "desktop");
    assert_eq!(code, 0);
    assert_eq!(
        line,
        "warn   desktop: KDE is not GNOME: the first version of Familiar for Linux supports GNOME only\n       GTK and LibreOffice apps may still read and act through accessibility; menus through GTK actions and the refused list of system dialogs are written for GNOME"
    );
}

#[test]
fn doctor_old_at_spi2_core() {
    let runner = desktop_runner()
        .on(
            "rpm -q",
            Output::fail(1, "package at-spi2-core is not installed\n"),
        )
        .on("dpkg-query -W", Output::ok_with("2.50.0-1ubuntu1\n"));
    let rig = installed("doctor-old-atspi", runner);
    let (code, line) = doctor_line(&rig, "at_spi2_core");
    assert_eq!(code, 0);
    assert_eq!(
        line,
        "warn   at_spi2_core: 2.50.0 is older than 2.60.1, the version Familiar for Linux is tested with\n       it may work; if reading an app fails, update the system (at-spi2-core comes with it)"
    );
    let unknown = installed(
        "doctor-unknown-atspi",
        desktop_runner()
            .on("rpm -q", Output::fail(127, "not found"))
            .on("dpkg-query -W", Output::fail(127, "not found")),
    );
    assert!(
        doctor_line(&unknown, "at_spi2_core")
            .1
            .starts_with("ok     at_spi2_core: version unknown")
    );
}

#[test]
fn doctor_firefox_without_gnome_accessibility() {
    let rig = installed("doctor-firefox", desktop_runner());
    let proc = &rig.session.proc_root;
    let ff = proc.join("4242");
    std::fs::create_dir_all(&ff).unwrap();
    std::fs::write(ff.join("comm"), "firefox\n").unwrap();
    std::fs::write(ff.join("environ"), b"HOME=/home/u\0PATH=/usr/bin\0").unwrap();
    // A content process with another name does not count, nor does `self`.
    let child = proc.join("4243");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::write(child.join("comm"), "Isolated Web Co\n").unwrap();
    std::fs::write(proc.join("self"), "").unwrap();
    let (code, line) = doctor_line(&rig, "firefox");
    assert_eq!(code, 0);
    assert_eq!(
        line,
        "warn   firefox: Firefox is running without GNOME_ACCESSIBILITY=1 (pid 4242): Familiar cannot read its pages until it is restarted with it\n       start Firefox with GNOME_ACCESSIBILITY=1 in its environment (Familiar does that for Firefox it opens itself), or set it once for the whole session: put the line GNOME_ACCESSIBILITY=1 in ~/.config/environment.d/familiar.conf and log in again"
    );

    std::fs::write(ff.join("environ"), b"HOME=/home/u\0GNOME_ACCESSIBILITY=1\0").unwrap();
    assert_eq!(
        doctor_line(&rig, "firefox").1,
        "ok     firefox: running with GNOME_ACCESSIBILITY=1: its pages can be read"
    );
    std::fs::remove_dir_all(&ff).unwrap();
    let envd = rig.home.join(".config/environment.d");
    std::fs::create_dir_all(&envd).unwrap();
    std::fs::write(envd.join("50-a11y.conf"), "GNOME_ACCESSIBILITY=1\n").unwrap();
    assert_eq!(
        doctor_line(&rig, "firefox").1,
        "ok     firefox: not running; ~/.config/environment.d/50-a11y.conf sets GNOME_ACCESSIBILITY=1 for the session"
    );
}

#[test]
fn doctor_checks_the_install_and_the_daemon() {
    let runner = desktop_runner().on(
        "systemctl --user is-active familiar-desktop.service",
        Output::ok_with("active\n"),
    );
    let rig = installed("doctor-daemon", runner);
    assert_eq!(
        doctor_line(&rig, "daemon").1,
        "ok     daemon: running and answering (0.1.0)"
    );
    assert!(rig.runner.ran("familiar-desktop status --json"));
    assert_eq!(
        doctor_line(&rig, "installed").1,
        "ok     installed: familiar-desktop 0.1.0 (commit abc1234) in ~/.local/lib/familiar"
    );

    // A unit edited by hand.
    let l = rig.layout();
    std::fs::write(l.unit("familiar-desktop.service"), "[Service]\n").unwrap();
    let (code, units) = doctor_line(&rig, "units");
    assert_eq!(code, 1);
    assert!(
        units.starts_with("fail   units: familiar-desktop.service differs from this build's"),
        "{units}"
    );

    // Nothing installed.
    let fresh = Rig::new("doctor-none", desktop_runner());
    let (code, inst) = doctor_line(&fresh, "installed");
    assert_eq!(code, 1);
    assert!(
        inst.starts_with("fail   installed: Familiar for Linux is not installed (familiar-desktop and familiar-desktop-app missing in ~/.local/lib/familiar)"),
        "{inst}"
    );
}

#[test]
fn doctor_is_read_only() {
    let rig = installed("doctor-ro", desktop_runner());
    let writes = rig.fs.writes().len();
    let calls = rig.runner.lines().len();
    rig.run("doctor", &Opts::default());
    assert_eq!(rig.fs.writes().len(), writes);
    for c in &rig.runner.lines()[calls..] {
        assert!(
            !c.starts_with("claude")
                && !c.starts_with("systemctl --user start")
                && !c.starts_with("systemctl --user stop")
                && !c.starts_with("gsettings set")
                && !c.contains("status --json"),
            "doctor ran {c} (the daemon is not running, so it is not asked)"
        );
    }
}

#[test]
fn doctor_json_shape() {
    let rig = installed("doctor-json", desktop_runner());
    let before = rig.con.lines().len();
    let o = Opts {
        json: true,
        ..Opts::default()
    };
    assert_eq!(rig.run("doctor", &o), 0);
    let out = rig.con.lines()[before..].join("\n");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["ok"], true);
    let names: Vec<&str> = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "session_type",
            "desktop",
            "runtime_dir",
            "accessibility_bus",
            "accessibility_setting",
            "at_spi2_core",
            "firefox",
            "other_apps",
            "installed",
            "units",
            "socket",
            "daemon",
            "claude_code",
            "pi"
        ]
    );
}

#[test]
fn an_unknown_command_is_a_usage_error() {
    let rig = Rig::new("unknown", desktop_runner());
    assert_eq!(rig.run("bogus", &Opts::default()), crate::EXIT_USAGE);
}

#[test]
fn mac_only_options_are_named_and_ignored() {
    let rig = Rig::new("ignored", desktop_runner());
    let o = Opts {
        identity: Some("Apple Development: X".into()),
        accept_regrant: true,
        ..yes()
    };
    assert_eq!(rig.run("setup", &o), 0, "{}", rig.text());
    assert!(
        rig.text()
            .contains("skip   --identity: not used on Linux (nothing is signed)")
    );
}
