//! `fm-eval live`: the scripted fixture tasks through the helper's `call`
//! subcommand against the real Familiar Fixture, checked in the fixture's
//! JSONL log. It drives the running Familiar for Mac (dev) app, which needs
//! its Accessibility grant, so it refuses to start unless `FM_EVAL_LIVE=1`.
//!
//! Each task gets its own fixture, targeted as `pid:<n>` (the script's
//! `$app`), never by name, so another Familiar Fixture on the Mac is never
//! touched. It acts only through subprocesses: `open -g -j -n` for the fixture and
//! `familiar-mac call <tool> <json>` with a fixed `FAMILIAR_SESSION`, so
//! refs carry from one call to the next (the app keeps a session's state
//! for 5 minutes after its connection closes). It never clicks, types,
//! moves the mouse or activates an app; the app's background AX path does
//! the work. Everything it writes goes under `$FM_TEST_SCRATCH/fm-eval`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::cli::{Opts, repo_root};
use crate::run::{Caller, TaskRun, ThisBuild, missing, run_script};
use crate::task::{Group, Task};

/// The variable that allows a live run.
pub const ENABLE: &str = "FM_EVAL_LIVE";

pub const REFUSAL: &str = "fm-eval live: refused. A live run drives Familiar Fixture through the running Familiar for Mac (dev) app and needs that app's Accessibility grant. Start it on purpose with FM_EVAL_LIVE=1 (see docs/EVALS.md).";

pub fn enabled() -> bool {
    std::env::var(ENABLE).as_deref() == Ok("1")
}

/// How long a checker may wait for the fixture's log to catch up.
const SETTLE: Duration = Duration::from_secs(4);
/// One `call` subprocess at most (mac_wait_for allows 30 s).
const CALL_TIMEOUT: Duration = Duration::from_secs(60);

pub fn read_log(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// Runs a command with a time limit; returns (stdout, exit code or None on timeout).
fn run_with_timeout(cmd: &mut Command, limit: Duration) -> (String, Option<i32>) {
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return (format!("cannot start: {e}"), Some(127)),
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                return (String::new(), None);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return (format!("wait failed: {e}"), Some(127)),
        }
    }
    match child.wait_with_output() {
        Ok(o) => {
            let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
            if !o.status.success() && s.trim().is_empty() {
                s = String::from_utf8_lossy(&o.stderr).into_owned();
            }
            (s, o.status.code())
        }
        Err(e) => (format!("no output: {e}"), Some(127)),
    }
}

/// The fixture, launched for this run.
pub struct Fixture {
    pub pid: i32,
    pub log: PathBuf,
}

impl Fixture {
    /// `open -g -j -n -a <app> --args --log <log> --menu-bar`, then waits
    /// for the ready line.
    pub fn launch(app: &Path, log: PathBuf) -> Result<Fixture, String> {
        let (out, code) = run_with_timeout(
            Command::new("/usr/bin/open")
                .args(["-g", "-j", "-n", "-a"])
                .arg(app)
                .arg("--args")
                .arg("--log")
                .arg(&log)
                .arg("--menu-bar"),
            Duration::from_secs(30),
        );
        if code != Some(0) {
            return Err(format!("open failed: {}", out.trim()));
        }
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(20) {
            if let Some(pid) = read_log(&log)
                .iter()
                .find(|l| l.get("event").and_then(Value::as_str) == Some("ready"))
                .and_then(|l| l.pointer("/value/pid").and_then(Value::as_i64))
            {
                return Ok(Fixture {
                    pid: pid as i32,
                    log,
                });
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err(format!(
            "the fixture wrote no ready line to {} within 20 s",
            log.display()
        ))
    }

    /// The app spec that names this instance and no other.
    pub fn app(&self) -> String {
        format!("pid:{}", self.pid)
    }

    /// SIGTERM, then waits (up to 5 s, then SIGKILL) for the process to
    /// go, so the next task's fixture never overlaps this one.
    pub fn stop(&self) {
        if self.pid <= 1 {
            return;
        }
        // SAFETY: plain signals to the fixture process this run started;
        // signal 0 only asks whether it still exists.
        let alive = || unsafe { libc::kill(self.pid, 0) == 0 };
        unsafe {
            libc::kill(self.pid, libc::SIGTERM);
        }
        let start = Instant::now();
        while alive() {
            if start.elapsed() > Duration::from_secs(5) {
                unsafe {
                    libc::kill(self.pid, libc::SIGKILL);
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Calls through `familiar-mac call` in one fixed session.
pub struct LiveCaller {
    pub helper: PathBuf,
    /// This run's fixture as `pid:N`.
    pub app: String,
    pub session: String,
    pub log: PathBuf,
    /// Lines before this task started are not the task's.
    pub from: usize,
    pub started: Instant,
}

impl LiveCaller {
    fn lines(&self) -> Vec<Value> {
        read_log(&self.log).into_iter().skip(self.from).collect()
    }

    /// Waits up to 5 s until mac_context lists the fixture's form window:
    /// the ready line can come before `open -j`'s hide is undone, and a
    /// hidden app lists no windows. Not counted in the task's metrics.
    fn wait_for_windows(&mut self) {
        let start = Instant::now();
        let args = serde_json::json!({ "app": self.app });
        while start.elapsed() < Duration::from_secs(5) {
            let (text, err) = self.call("mac_context", &args);
            if !err && text.contains("\"Fixture Form\"") {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

impl Caller for LiveCaller {
    fn app(&self) -> String {
        self.app.clone()
    }

    fn call(&mut self, tool: &str, args: &Value) -> (String, bool) {
        let (out, code) = run_with_timeout(
            Command::new(&self.helper)
                .arg("call")
                .arg(tool)
                .arg(args.to_string())
                .env("FAMILIAR_SESSION", &self.session)
                .env("FAMILIAR_SESSION_NAME", "fm-eval live"),
            CALL_TIMEOUT,
        );
        match code {
            None => (
                format!(
                    "Error [harness]: familiar-mac call {tool} took over {} s\nNext step: none",
                    CALL_TIMEOUT.as_secs()
                ),
                true,
            ),
            Some(c) => (out.trim_end().to_string(), c != 0),
        }
    }

    fn log_lines(&self) -> Vec<Value> {
        self.lines()
    }

    fn elapsed_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn settle(&mut self, check: &dyn Fn(&[Value]) -> bool) {
        let start = Instant::now();
        while start.elapsed() < SETTLE {
            if check(&self.lines()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Where a live run keeps its files.
pub fn scratch() -> PathBuf {
    crate::report::scratch_dir().unwrap_or_else(|| std::env::temp_dir().join("fm-eval"))
}

pub fn run(tasks: &[Task], o: &Opts) -> Result<Vec<TaskRun>, String> {
    let repo = repo_root();
    // The signed app accepts only its own bundled helper (DESIGN 4.3), so
    // the default is the dev bundle's, not target/debug.
    let helper = o.helper.clone().unwrap_or_else(|| {
        repo.join("target/bundle/dev/Familiar for Mac (dev).app/Contents/Helpers/familiar-mac")
    });
    if !helper.is_file() {
        return Err(format!(
            "no helper at {} (scripts/bundle.sh --variant dev, or pass --helper)",
            helper.display()
        ));
    }
    let app = o
        .fixture
        .clone()
        .unwrap_or_else(|| repo.join("target/bundle/dev/Familiar Fixture.app"));
    if !app.is_dir() {
        return Err(format!(
            "no fixture bundle at {} (scripts/bundle.sh --variant dev, or pass --fixture)",
            app.display()
        ));
    }
    // Like fm-livetest: without the app's own Accessibility grant every
    // task skips with one clear reason instead of failing at its first step.
    let (status, _) = run_with_timeout(
        Command::new(&helper).args(["status", "--json"]),
        Duration::from_secs(20),
    );
    if let Some(why) = no_grant(&status) {
        return Ok(tasks
            .iter()
            .map(|t| match not_scripted(t) {
                Some(own) => TaskRun::skipped(t, own),
                None => TaskRun::skipped(t, why.clone()),
            })
            .collect());
    }
    let dir = scratch().join("live");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut launch = |log: PathBuf| Fixture::launch(&app, log);
    Ok(run_tasks(
        tasks,
        &helper,
        &dir,
        stamp,
        o.verbose,
        &mut launch,
    ))
}

/// Why a live run cannot act, read from `familiar-mac status --json`: the
/// app is not running, or it reports no Accessibility grant of its own.
pub fn no_grant(status_json: &str) -> Option<String> {
    let v: Value = match serde_json::from_str(status_json) {
        Ok(v) => v,
        Err(_) => {
            return Some(format!(
                "the helper's status --json gave no JSON ({}): is the app built and running?",
                status_json.trim().lines().next().unwrap_or("no output")
            ));
        }
    };
    let app = v
        .get("app")
        .and_then(Value::as_str)
        .unwrap_or("Familiar for Mac (dev)");
    if v.get("running").and_then(Value::as_bool) == Some(false) {
        return Some(format!("{app} is not running: open it, then rerun"));
    }
    match v.pointer("/grants/accessibility").and_then(Value::as_bool) {
        Some(true) => None,
        _ => Some(format!(
            "{app} has no Accessibility grant: grant it from its menu bar onboarding, then rerun"
        )),
    }
}

/// Why a task has no live script: only scripted fixture tasks run here.
fn not_scripted(t: &Task) -> Option<String> {
    (t.group != Group::Fixture || t.script.is_none()).then(|| {
        format!(
            "{} is not scripted against the fixture (agent runs only)",
            t.app
        )
    })
}

/// The task loop of [`run`], with the fixture launcher passed in. Every
/// task gets a run: a fixture that does not start fails that task only, so
/// the runs before and after it still reach the report.
pub fn run_tasks(
    tasks: &[Task],
    helper: &Path,
    dir: &Path,
    stamp: u64,
    verbose: bool,
    launch: &mut dyn FnMut(PathBuf) -> Result<Fixture, String>,
) -> Vec<TaskRun> {
    let mut runs = Vec::new();
    for t in tasks {
        if let Some(why) = not_scripted(t) {
            runs.push(TaskRun::skipped(t, why));
            continue;
        }
        if let Some(why) = missing(t, &ThisBuild) {
            runs.push(TaskRun::skipped(t, why));
            continue;
        }
        // A fresh fixture per task, so no task sees another's state.
        let fixture = match launch(dir.join(format!("{}-{stamp}.jsonl", t.id))) {
            Ok(f) => f,
            Err(e) => {
                runs.push(TaskRun::failed(
                    t,
                    format!("the fixture did not start: {e}"),
                ));
                continue;
            }
        };
        if verbose {
            println!(
                "live: {} on fixture pid {}, log {}",
                t.id,
                fixture.pid,
                fixture.log.display()
            );
        }
        let mut c = LiveCaller {
            helper: helper.to_path_buf(),
            app: fixture.app(),
            session: format!("eval-{}-{stamp}", t.id),
            log: fixture.log.clone(),
            from: 0,
            started: Instant::now(),
        };
        c.wait_for_windows();
        c.started = Instant::now();
        runs.push(run_script(t, &mut c, false));
        fixture.stop();
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::Status;

    #[test]
    fn a_live_run_needs_the_apps_own_grant() {
        let granted = r#"{"app":"Familiar for Mac (dev)","running":true,"grants":{"accessibility":true,"screen_recording":false}}"#;
        assert_eq!(no_grant(granted), None);
        let missing =
            r#"{"app":"Familiar for Mac (dev)","running":true,"grants":{"accessibility":false}}"#;
        let why = no_grant(missing).unwrap();
        assert!(why.contains("has no Accessibility grant"), "{why}");
        let down = r#"{"app":"Familiar for Mac (dev)","running":false}"#;
        assert!(no_grant(down).unwrap().contains("is not running"));
        assert!(no_grant("error: no socket").unwrap().contains("no JSON"));
    }

    #[test]
    fn a_fixture_that_does_not_start_fails_only_its_task() {
        let tasks = crate::task::load_all(&crate::task::tasks_dir()).unwrap();
        let mut launches = 0;
        let mut launch = |_log: PathBuf| -> Result<Fixture, String> {
            launches += 1;
            Err("open failed: no such app".into())
        };
        let runs = run_tasks(
            &tasks,
            Path::new("/nonexistent/familiar-mac"),
            Path::new("/nonexistent/live"),
            1,
            false,
            &mut launch,
        );
        assert_eq!(runs.len(), tasks.len(), "every task is reported");
        let failed: Vec<_> = runs.iter().filter(|r| r.status == Status::Fail).collect();
        assert_eq!(failed.len(), launches);
        assert!(launches >= 12, "{launches} launches");
        assert!(failed.iter().all(|r| {
            r.reason
                .as_deref()
                .unwrap()
                .starts_with("the fixture did not start: open failed")
        }));
    }

    #[test]
    fn the_fixture_is_named_by_pid() {
        let f = Fixture {
            pid: 4242,
            log: PathBuf::from("/x.jsonl"),
        };
        assert_eq!(f.app(), "pid:4242");
    }
}
