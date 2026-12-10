//! The Linux suite (package 5 owns everything under `src/linux/`,
//! LINUX-PACKAGES.md), run on the test machine from the deployed layout:
//!
//! ```text
//! ~/familiar-desktop/bin/          familiar-desktop, familiar-desktop-app,
//!                                  fm-atspi-record, fm-livetest
//! ~/familiar-desktop/linux-test/         packaging/linux-test (env.sh, drivers)
//! ~/familiar-desktop/fixture-gtk/  the GTK fixture
//! ~/familiar-desktop/runs/<time>/  one folder per run: logs, recordings,
//!                                  report.txt, scratch files
//! ```
//!
//! `fm-livetest linux` starts the private test session unit, starts the GTK
//! fixture in it, runs the reference drive of the fixture through AT-SPI
//! directly (no Familiar), records trees, runs the Familiar path (the real
//! daemon and helper; skipped while they are stubs), optionally starts
//! Text Editor, Files, Settings and Firefox (`--apps`) and the focus test
//! (`--focus`), then stops the session and compares listening ports and
//! processes with the state before the run.

mod drivers;
mod env;
mod familiar;
mod session;
mod sys;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::proc::{run as run_cmd, wait_until};
use crate::report::{Outcome, Report, Verdict, expect};
use env::SessionEnv;

const USAGE: &str =
    "usage: fm-livetest linux [run] [--apps] [--record] [--focus] [--root <dir>] [-v]
       fm-livetest linux session start|stop|status
  run       the suite (default): session, fixture, reference drive, recordings,
            the Familiar path, the Linux M1 sentence with --apps, then stop and
            compare ports and processes with the state before
  --apps    also start Text Editor, Files (scratch folder), Settings,
            Calculator and Firefox (scratch profile, the fixture page)
  --record  record raw AT-SPI trees (and fm_ax_api snapshots once
            fm-atspi-record is built) of every app started
  --focus   the focus test: where the keyboard goes after background actions
            (holds one Mutter RemoteDesktop keyboard; starts Text Editor)
  --root    the deployed folder (default: the folder above bin/, else
            ~/familiar-desktop)
  session   start or stop the test session by hand, or show its state";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Args {
    session: Option<String>,
    apps: bool,
    record: bool,
    focus: bool,
    root: Option<PathBuf>,
    verbose: bool,
    help: bool,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.iter().enumerate();
    while let Some((i, arg)) = it.next() {
        match arg.as_str() {
            "run" if i == 0 => {}
            "session" if i == 0 => {
                let what = it
                    .next()
                    .map(|(_, s)| s.clone())
                    .ok_or("session needs start, stop or status")?;
                if !matches!(what.as_str(), "start" | "stop" | "status") {
                    return Err(format!("session {what:?}: use start, stop or status"));
                }
                a.session = Some(what);
            }
            "--apps" => a.apps = true,
            "--record" => a.record = true,
            "--focus" => a.focus = true,
            "--root" => {
                a.root = Some(PathBuf::from(
                    it.next()
                        .map(|(_, s)| s.clone())
                        .ok_or("--root needs a folder")?,
                ))
            }
            "-v" | "--verbose" => a.verbose = true,
            "-h" | "--help" => a.help = true,
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    if a.session.is_some() && (a.apps || a.record || a.focus) {
        return Err("--apps, --record and --focus belong to a run".into());
    }
    Ok(a)
}

pub fn run(args: &[String]) -> ExitCode {
    let a = match parse_args(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("fm-livetest linux: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    if a.help {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if !cfg!(target_os = "linux") {
        println!(
            "linux: skipped: the Linux suite runs on the test machine (cross-build with scripts/build-linux.sh)"
        );
        return ExitCode::from(crate::EXIT_SKIPPED);
    }
    if let Some(what) = &a.session {
        return session_cmd(what);
    }
    let root = match find_root(a.root.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("fm-livetest linux: {e}");
            return ExitCode::from(2);
        }
    };
    let mut r = Report::new(true);
    suite(&root, &a, &mut r);
    println!("{}", r.summary("linux"));
    match r.verdict() {
        Verdict::Ok => ExitCode::SUCCESS,
        Verdict::Failed => ExitCode::from(1),
    }
}

fn session_cmd(what: &str) -> ExitCode {
    match what {
        "start" => match session::start(&mut |m| eprintln!("{m}")) {
            Ok(env) => {
                println!("started; source linux-test/env.sh, or use these variables:");
                for (k, v) in env.vars() {
                    println!("{k}={v}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("fm-livetest linux session start: {e}");
                let _ = session::stop();
                ExitCode::from(1)
            }
        },
        "stop" => match session::stop() {
            Ok(()) => {
                println!("stopped");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("fm-livetest linux session stop: {e}");
                ExitCode::from(1)
            }
        },
        _ => {
            println!(
                "{} {}; app units: {:?}; address file: {}",
                env::UNIT,
                session::state(),
                session::app_units(),
                session::env_file().display()
            );
            ExitCode::SUCCESS
        }
    }
}

/// The deployed folder: `--root`, else the folder above this binary's
/// `bin/`, else `~/familiar-desktop`; it must hold `linux-test/` and
/// `fixture-gtk/`.
fn find_root(given: Option<&Path>) -> Result<PathBuf, String> {
    let candidates: Vec<PathBuf> = match given {
        Some(p) => vec![p.to_path_buf()],
        None => {
            let mut v = Vec::new();
            if let Ok(exe) = std::env::current_exe()
                && let Some(root) = exe.parent().and_then(Path::parent)
            {
                v.push(root.to_path_buf());
            }
            if let Some(h) = std::env::var_os("HOME") {
                v.push(PathBuf::from(h).join("familiar-desktop"));
            }
            v
        }
    };
    candidates
        .iter()
        .find(|p| {
            p.join("linux-test/atspi.py").is_file() && p.join("fixture-gtk/fixture.py").is_file()
        })
        .cloned()
        .ok_or_else(|| {
            format!("no deployed folder with linux-test/ and fixture-gtk/ in {candidates:?}")
        })
}

/// `2026-12-08T231405Z` for a Unix time.
fn stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}{:02}{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// The folders of one run.
struct RunDir {
    dir: PathBuf,
}

impl RunDir {
    fn new(root: &Path) -> Result<RunDir, String> {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let dir = root.join("runs").join(stamp(secs));
        for sub in ["", "raw", "snapshots", "scratch", "home"] {
            std::fs::create_dir_all(dir.join(sub))
                .map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        Ok(RunDir { dir })
    }

    fn p(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

/// Stops the session when the run ends, whatever happened.
struct SessionGuard {
    started: bool,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if self.started {
            let _ = session::stop();
        }
    }
}

fn python(env: &SessionEnv, script: &Path, args: &[String], timeout_s: u64) -> crate::proc::Output {
    let mut c = Command::new("python3");
    env.apply(&mut c);
    c.arg(script).args(args);
    if let Some(dir) = script.parent() {
        c.current_dir(dir);
    }
    run_cmd(&mut c, Duration::from_secs(timeout_s))
}

fn add_driver(r: &mut Report, what: &str, o: &crate::proc::Output) {
    let results = drivers::parse_results(&o.stdout);
    for (t, out) in &results {
        r.add(t, out.clone());
    }
    if !o.ok() || results.is_empty() {
        r.fail(
            what,
            format!(
                "exit {:?}{}: {}",
                o.code,
                if o.timed_out { " (timed out)" } else { "" },
                drivers::stderr_tail(&o.stderr, 4)
            ),
        );
    }
}

fn s(x: impl AsRef<std::ffi::OsStr>) -> String {
    x.as_ref().to_string_lossy().into_owned()
}

/// The fixture's pid from its `ready` line, waiting up to 20 s.
fn fixture_ready(log: &Path, out: &Path) -> Result<i64, String> {
    let mut pid = None;
    wait_until(Duration::from_secs(20), || {
        pid = crate::ctx::read_log(log)
            .iter()
            .find(|l| l.get("event").and_then(Value::as_str) == Some("ready"))
            .and_then(|l| l.pointer("/value/pid").and_then(Value::as_i64));
        pid.is_some()
    });
    pid.ok_or_else(|| {
        format!(
            "no ready line in 20 s: {}",
            crate::ctx::tail(&std::fs::read_to_string(out).unwrap_or_default(), 4)
        )
    })
}

fn start_fixture(env: &SessionEnv, root: &Path, rd: &RunDir, log: &Path) -> Result<i64, String> {
    std::fs::remove_file(log).ok();
    session::launch(
        env,
        "fixture",
        &rd.p("fixture.out"),
        &[
            "python3".into(),
            s(root.join("fixture-gtk/fixture.py")),
            "--log".into(),
            s(log),
        ],
    )?;
    fixture_ready(log, &rd.p("fixture.out"))
}

fn suite(root: &Path, a: &Args, r: &mut Report) {
    let harness = root.join("linux-test");
    let bin = root.join("bin");
    // SAFETY: getuid never fails.
    let uid = unsafe { libc::getuid() };
    if !session::installed() {
        r.fail(
            "linux: the test session unit is installed",
            format!("systemctl --user cat {} failed", env::UNIT),
        );
        return;
    }
    let state = session::state();
    if state == "active" || state == "activating" {
        r.fail(
            "linux: the test session is stopped before the run",
            format!("it is {state}; stop it first: fm-livetest linux session stop"),
        );
        return;
    }
    let rd = match RunDir::new(root) {
        Ok(d) => d,
        Err(e) => {
            r.fail("linux: run folder", e);
            return;
        }
    };
    println!("run folder: {}", rd.dir.display());
    let ports_before = sys::listeners();
    let procs_before = sys::processes(uid);

    let mut guard = SessionGuard { started: true };
    let env = match session::start(&mut |m| println!("note: {m}")) {
        Ok(e) => {
            r.pass("linux: the test session starts");
            e
        }
        Err(e) => {
            r.fail("linux: the test session starts", e);
            drop(guard);
            after(r, uid, &ports_before, &procs_before);
            return;
        }
    };

    prepare_profile(r, &env);

    let fixture_log = rd.p("fixture.jsonl");
    match start_fixture(&env, root, &rd, &fixture_log) {
        Ok(pid) => {
            r.add(
                "linux: the GTK fixture starts in the session",
                Outcome::Pass(format!("pid {pid}")),
            );
            let o = python(
                &env,
                &harness.join("drive_fixture.py"),
                &[
                    "--pid".into(),
                    pid.to_string(),
                    "--log".into(),
                    s(&fixture_log),
                ],
                240,
            );
            std::fs::write(rd.p("drive_fixture.out"), o.all()).ok();
            if a.verbose {
                eprintln!("{}", o.stderr);
            }
            add_driver(r, "linux: reference drive of the fixture", &o);
            if a.record {
                record(r, &env, &harness, &bin, &rd, "fixture", &pid.to_string());
            }
            // The Familiar path starts from a fresh fixture form.
            session::stop_app("fixture");
            std::fs::rename(&fixture_log, rd.p("fixture-reference.jsonl")).ok();
            let fresh = start_fixture(&env, root, &rd, &fixture_log);
            // Closing the first fixture left no window, which sends the
            // shell back to its overview.
            session::overview_off(&env);
            let apps = if a.apps {
                start_apps(r, &env, root, &harness, &bin, &rd, a.record)
            } else {
                None
            };
            match fresh {
                Ok(_) => {
                    let c = familiar::Ctx {
                        helper: bin.join("familiar-desktop"),
                        daemon: bin.join("familiar-desktop-app"),
                        vars: familiar::familiar_env(&env, &rd.p("home"), &rd.p("desktop.sock")),
                        sock: rd.p("desktop.sock"),
                        daemon_log: rd.p("daemon.log"),
                        fixture_log: &fixture_log,
                        apps,
                    };
                    familiar::run_suite(&c, r);
                }
                Err(e) => r.fail("linux: the fixture restarts for the Familiar path", e),
            }
        }
        Err(e) => r.fail("linux: the GTK fixture starts in the session", e),
    }

    if a.focus {
        let o = python(
            &env,
            &harness.join("focus_test.py"),
            &["--scratch".into(), s(rd.p("scratch"))],
            300,
        );
        std::fs::write(rd.p("focus_test.out"), o.all()).ok();
        add_driver(r, "linux: focus test", &o);
    }

    let during = sys::listeners();
    let opened: Vec<&String> = during.difference(&ports_before).collect();
    r.add(
        "linux: no listening port opened during the run",
        expect(opened.is_empty(), format!("new listeners: {opened:?}")),
    );

    let stopped = session::stop();
    guard.started = false;
    r.add(
        "linux: the test session stops with its apps",
        match stopped {
            Ok(()) => Outcome::pass(),
            Err(e) => Outcome::Fail(e),
        },
    );
    after(r, uid, &ports_before, &procs_before);
    std::fs::write(rd.p("report.txt"), format!("{r}{}\n", r.summary("linux"))).ok();
}

/// Settings the test profile needs, written only into the session's private
/// dconf (its own `XDG_CONFIG_HOME`): network discovery off, so Files does
/// not start `wsdd`, which joins LAN multicast on UDP 3702. The real
/// profile's value is read before and after and must not change.
/// Settings of the test profile only (the session's private dconf), each
/// checked to leave the real profile alone:
/// - network discovery (wsdd) off;
/// - animations off: a GTK4 switch toggles through an animation that only
///   ends on a frame, and a window covered by another one (Firefox covers
///   the fixture) gets no frames, so the toggle would wait until the window
///   is drawn again (seen on the test machine 2026-12-09).
fn prepare_profile(r: &mut Report, env: &SessionEnv) {
    const KEYS: &[(&str, &str, &str, &str)] = &[
        (
            "linux: network discovery (wsdd) is off in the test profile only",
            "org.gnome.system.wsdd",
            "display-mode",
            "disabled",
        ),
        (
            "linux: animations are off in the test profile only",
            "org.gnome.desktop.interface",
            "enable-animations",
            "false",
        ),
    ];
    for (test, schema, key, value) in KEYS {
        let real = || {
            run_cmd(
                Command::new("gsettings").args(["get", schema, key]),
                Duration::from_secs(10),
            )
            .stdout
            .trim()
            .to_string()
        };
        let before = real();
        let mut set = Command::new("gsettings");
        env.apply(&mut set);
        set.args(["set", schema, key, value]);
        let o = run_cmd(&mut set, Duration::from_secs(15));
        let mut get = Command::new("gsettings");
        env.apply(&mut get);
        get.args(["get", schema, key]);
        let private = run_cmd(&mut get, Duration::from_secs(10))
            .stdout
            .trim()
            .trim_matches('\'')
            .to_string();
        let after = real();
        r.add(
            test,
            expect(
                o.ok() && private == *value && before == after,
                format!(
                    "set: {}; test profile {private}; real profile {before} before, {after} after",
                    o.all().trim()
                ),
            ),
        );
    }
}

/// Ports and processes after the session stopped, against the state before.
fn after(
    r: &mut Report,
    uid: u32,
    ports_before: &std::collections::BTreeSet<String>,
    procs_before: &[sys::Proc],
) {
    let me = std::process::id() as i32;
    let mut left = Vec::new();
    wait_until(Duration::from_secs(6), || {
        left = sys::leftovers(procs_before, &sys::processes(uid), &[me]).0;
        left.is_empty()
    });
    let (_, other) = sys::leftovers(procs_before, &sys::processes(uid), &[me]);
    let mut ports_after = sys::listeners();
    if ports_after != *ports_before {
        std::thread::sleep(Duration::from_secs(2));
        ports_after = sys::listeners();
    }
    let added: Vec<&String> = ports_after.difference(ports_before).collect();
    let gone: Vec<&String> = ports_before.difference(&ports_after).collect();
    r.add(
        "linux: listening ports after the run equal those before",
        expect(
            added.is_empty(),
            format!("new: {added:?}; gone (not the test's doing): {gone:?}"),
        ),
    );
    r.add(
        "linux: nothing of the test is left running",
        expect(
            left.is_empty(),
            format!(
                "{:?}",
                left.iter()
                    .map(|p| format!("{} {}", p.pid, p.cmd))
                    .collect::<Vec<_>>()
            ),
        ),
    );
    if !other.is_empty() {
        println!(
            "note: other new processes of this user during the run (not the test's): {:?}",
            other
                .iter()
                .map(|p| format!("{} {}", p.pid, p.comm))
                .collect::<Vec<_>>()
        );
    }
}

/// Raw AT-SPI tree, and the fm_ax_api snapshot once fm-atspi-record is built.
fn record(
    r: &mut Report,
    env: &SessionEnv,
    harness: &Path,
    bin: &Path,
    rd: &RunDir,
    name: &str,
    who: &str,
) {
    let out = rd.p(&format!("raw/{name}.json"));
    let o = python(
        env,
        &harness.join("record_raw.py"),
        &[who.to_string(), s(&out)],
        120,
    );
    let nodes = drivers::last_json(&o.stdout).and_then(|v| v.get("nodes").and_then(Value::as_u64));
    r.add(
        &format!("linux: raw AT-SPI tree of {name}"),
        match nodes {
            Some(n) if o.ok() => Outcome::Pass(format!("{n} nodes in {}", out.display())),
            _ => Outcome::Fail(drivers::stderr_tail(&o.stderr, 3)),
        },
    );
    let snap = rd.p(&format!("snapshots/{name}.json"));
    let mut c = Command::new(bin.join("fm-atspi-record"));
    env.apply(&mut c);
    c.arg(who).arg(&snap);
    let o = run_cmd(&mut c, Duration::from_secs(120));
    let t = format!("linux: fm_ax_api snapshot of {name}");
    if let Some(why) = familiar::stub_reason(&o.all()) {
        r.skip(&t, format!("fm-atspi-record is a scaffold stub ({why})"));
    } else {
        let parsed = std::fs::read_to_string(&snap)
            .ok()
            .and_then(|x| serde_json::from_str::<Value>(&x).ok());
        r.add(
            &t,
            expect(
                o.ok() && parsed.is_some_and(|v| v.get("root").is_some()),
                format!("exit {:?}: {}", o.code, crate::ctx::tail(&o.all(), 3)),
            ),
        );
    }
}

/// Text Editor (a note in the scratch folder), Files (the scratch folder),
/// Settings (Privacy panel), Calculator, and Firefox (scratch profile, the
/// fixture page).
fn start_apps(
    r: &mut Report,
    env: &SessionEnv,
    root: &Path,
    harness: &Path,
    bin: &Path,
    rd: &RunDir,
    rec: bool,
) -> Option<familiar::Apps> {
    let scratch = rd.p("scratch");
    let files = scratch.join("files");
    let note = scratch.join("note.txt");
    let from = files.join("rename-me.txt");
    let to = files.join("renamed-by-familiar.txt");
    let ff_profile = scratch.join("firefox-profile");
    let prep = std::fs::create_dir_all(&files)
        .and_then(|()| std::fs::write(&note, "Draft\n"))
        .and_then(|()| std::fs::write(&from, "rename me\n"))
        .and_then(|()| std::fs::write(files.join("keep.txt"), "keep\n"))
        .and_then(|()| std::fs::create_dir_all(&ff_profile))
        .and_then(|()| {
            std::fs::copy(harness.join("ff-user.js"), ff_profile.join("user.js")).map(|_| ())
        });
    if let Err(e) = prep {
        r.fail("linux: scratch files for the apps", e.to_string());
        return None;
    }
    let page = format!(
        "file://{}",
        root.join("fixture-gtk/web/form.html").display()
    );
    let apps: Vec<(&str, &str, Vec<String>)> = vec![
        (
            "texteditor",
            "Text Editor",
            vec!["gnome-text-editor".into(), s(&note)],
        ),
        (
            "files",
            "Files",
            vec!["nautilus".into(), "--new-window".into(), s(&files)],
        ),
        (
            "settings",
            "Settings",
            vec!["gnome-control-center".into(), "privacy".into()],
        ),
        ("calculator", "Calculator", vec!["gnome-calculator".into()]),
        (
            "firefox",
            "Firefox",
            vec![
                "env".into(),
                "GNOME_ACCESSIBILITY=1".into(),
                "firefox".into(),
                "--no-remote".into(),
                "--profile".into(),
                s(&ff_profile),
                page,
            ],
        ),
    ];
    for (unit, name, argv) in &apps {
        let t = format!("linux: {name} starts in the session");
        if let Err(e) = session::launch(env, unit, &rd.p(&format!("{unit}.out")), argv) {
            r.fail(&t, e);
            continue;
        }
        let o = python(
            env,
            &harness.join("wait_app.py"),
            &[unit.to_string(), "40".into()],
            50,
        );
        match drivers::last_json(&o.stdout) {
            Some(v) if o.ok() => {
                r.add(
                    &t,
                    Outcome::Pass(format!(
                        "{} pid {}",
                        v["app"].as_str().unwrap_or("?"),
                        v["pid"]
                    )),
                );
                if rec {
                    let who = v["pid"]
                        .as_i64()
                        .map(|p| p.to_string())
                        .unwrap_or_else(|| name.to_string());
                    record(r, env, harness, bin, rd, unit, &who);
                }
            }
            _ => r.fail(&t, drivers::stderr_tail(&o.all(), 3)),
        }
    }
    let o = python(
        env,
        &harness.join("drive_apps.py"),
        &["--note".into(), s(&note), "--files".into(), s(&files)],
        240,
    );
    std::fs::write(rd.p("drive_apps.out"), o.all()).ok();
    add_driver(r, "linux: reference drive of the apps", &o);
    // The reference drive saved and renamed; put the scratch files back for
    // the Familiar path.
    let reset = std::fs::write(&note, "Draft\n").and_then(|()| {
        if to.exists() {
            std::fs::rename(&to, &from)
        } else {
            Ok(())
        }
    });
    if let Err(e) = reset {
        r.fail("linux: reset the scratch files", e.to_string());
    }
    Some(familiar::Apps {
        note,
        rename_from: from,
        rename_to: to,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &[&str]) -> Result<Args, String> {
        parse_args(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn args() {
        assert_eq!(p(&[]).unwrap(), Args::default());
        let a = p(&["run", "--apps", "--record", "--focus", "--root", "/x", "-v"]).unwrap();
        assert!(a.apps && a.record && a.focus && a.verbose);
        assert_eq!(a.root, Some(PathBuf::from("/x")));
        assert_eq!(
            p(&["session", "stop"]).unwrap().session.as_deref(),
            Some("stop")
        );
        assert!(p(&["session"]).is_err());
        assert!(
            p(&["session", "enable"]).is_err(),
            "the unit is never enabled"
        );
        assert!(p(&["session", "start", "--apps"]).is_err());
        assert!(p(&["--apps", "run"]).is_err(), "run comes first");
        assert!(p(&["--root"]).is_err());
        assert!(p(&["--frobnicate"]).is_err());
    }

    #[test]
    fn run_folders_are_named_by_utc_time() {
        assert_eq!(stamp(0), "1970-01-01T000000Z");
        assert_eq!(stamp(1_796_771_645), "2026-12-08T231405Z");
        assert_eq!(stamp(951_782_400), "2000-02-29T000000Z");
    }

    #[test]
    fn the_root_needs_the_deployed_folders() {
        let dir = std::env::temp_dir().join(format!("fm-l5-root-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("linux-test")).unwrap();
        std::fs::create_dir_all(dir.join("fixture-gtk")).unwrap();
        assert!(find_root(Some(&dir)).is_err());
        std::fs::write(dir.join("linux-test/atspi.py"), "").unwrap();
        std::fs::write(dir.join("fixture-gtk/fixture.py"), "").unwrap();
        assert_eq!(find_root(Some(&dir)).unwrap(), dir);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
