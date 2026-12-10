//! Where things are for one run, and the launches every mode shares: the dev
//! bundle, a scratch HOME and socket, the dev app and the fixture started
//! through LaunchServices, and fm-ax-probe for the frontmost app, the cursor
//! and the window list.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fm_proto::paths::{FIXTURE_BUNDLE_NAME, HELPER_NAME, SOCK_ENV, Variant};
use serde_json::Value;

use crate::parse::stub_crate;
use crate::proc::{self, Output};

pub struct Ctx {
    pub repo: PathBuf,
    /// This run's scratch folder (removed at the end unless `--keep`).
    pub run: PathBuf,
    pub home: PathBuf,
    pub sock: PathBuf,
    pub app: PathBuf,
    pub fixture: PathBuf,
    pub bundled_helper: PathBuf,
    /// A copy of the signed helper outside the bundle: it cannot start the
    /// app by itself (it only does that from inside a bundle), so a test
    /// decides when the app runs and with which environment.
    pub helper: PathBuf,
    pub probe: PathBuf,
    pub verbose: bool,
}

/// Microseconds since 1970, comparable with proc_pidinfo start times.
pub fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

impl Ctx {
    pub fn new(verbose: bool) -> Result<Ctx, String> {
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .map_err(|e| format!("cannot find the checkout: {e}"))?;
        let root = std::env::var_os("FM_SCRATCH")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        static RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = RUNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let name = format!("fm-livetest-{}-{n}", std::process::id());
        let mut run = root.join(&name);
        // Unix socket paths are limited to 104 bytes.
        if run.join("mac.sock").as_os_str().len() > 100 {
            run = PathBuf::from("/private/tmp").join(&name);
        }
        std::fs::create_dir_all(run.join("home"))
            .map_err(|e| format!("cannot create {}: {e}", run.display()))?;
        let dest = repo.join("target/bundle/dev");
        let app = dest.join(Variant::Dev.bundle_name());
        Ok(Ctx {
            home: run.join("home"),
            sock: run.join("mac.sock"),
            fixture: dest.join(FIXTURE_BUNDLE_NAME),
            bundled_helper: app.join("Contents/Helpers").join(HELPER_NAME),
            helper: run.join("bin").join(HELPER_NAME),
            probe: repo.join("target/release/fm-ax-probe"),
            app,
            repo,
            run,
            verbose,
        })
    }

    pub fn note(&self, s: &str) {
        if self.verbose {
            eprintln!("fm-livetest: {s}");
        }
    }

    /// Environment for the helper and the app: scratch HOME and socket, no
    /// onboarding window.
    pub fn env(&self) -> Vec<(&'static str, String)> {
        vec![
            ("HOME", self.home.display().to_string()),
            (SOCK_ENV, self.sock.display().to_string()),
            ("FAMILIAR_MAC_NO_ONBOARDING", "1".to_string()),
        ]
    }

    pub fn cleanup(&self, keep: bool) {
        if keep {
            eprintln!("fm-livetest: kept {}", self.run.display());
        } else {
            let _ = std::fs::remove_dir_all(&self.run);
        }
    }

    /// Builds and signs the dev bundle with scripts/bundle.sh.
    pub fn build_bundle(&self, build: bool) -> Result<(), String> {
        let mut cmd = Command::new("/bin/zsh");
        cmd.arg(self.repo.join("scripts/bundle.sh"))
            .args(["--variant", "dev"])
            .current_dir(&self.repo);
        if !build {
            cmd.arg("--no-build");
        }
        self.note("scripts/bundle.sh --variant dev");
        let o = proc::run(&mut cmd, Duration::from_secs(1200));
        if !o.ok() {
            return Err(format!("scripts/bundle.sh failed: {}", tail(&o.all(), 12)));
        }
        if !self.app.is_dir() || !self.fixture.is_dir() {
            return Err("scripts/bundle.sh did not produce both bundles".into());
        }
        let bin = self.helper.parent().expect("bin folder");
        std::fs::create_dir_all(bin).map_err(|e| e.to_string())?;
        // A plain copy keeps the helper's embedded signature.
        std::fs::copy(&self.bundled_helper, &self.helper)
            .map_err(|e| format!("cannot copy the helper: {e}"))?;
        Ok(())
    }

    /// Runs the helper (the copy outside the bundle) with the scratch environment.
    pub fn helper(&self, args: &[&str], timeout: Duration) -> Output {
        let mut cmd = Command::new(&self.helper);
        cmd.args(args);
        for (k, v) in self.env() {
            cmd.env(k, v);
        }
        proc::run(&mut cmd, timeout)
    }

    pub fn probe(&self, args: &[&str]) -> Option<Value> {
        if !self.probe.is_file() {
            return None;
        }
        let o = proc::run(
            Command::new(&self.probe).args(args),
            Duration::from_secs(10),
        );
        o.ok()
            .then(|| serde_json::from_str(o.stdout.trim()).ok())
            .flatten()
    }

    /// The frontmost app's pid and bundle id.
    pub fn front(&self) -> Option<(i64, String)> {
        let v = self.probe(&["front"])?;
        Some((
            v.get("pid")?.as_i64()?,
            v.get("bundle_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ))
    }

    /// Seconds since the last HID input, as the system reports it.
    pub fn idle(&self) -> Option<f64> {
        self.probe(&["idle"])?.get("seconds")?.as_f64()
    }

    pub fn cursor(&self) -> Option<(f64, f64)> {
        let v = self.probe(&["cursor"])?;
        Some((v.get("x")?.as_f64()?, v.get("y")?.as_f64()?))
    }

    /// Pids of running apps with `bundle_id` that started at or after `since_us`.
    pub fn pids_since(&self, bundle_id: &str, since_us: u64) -> Vec<i32> {
        let Some(Value::Array(apps)) = self.probe(&["apps"]) else {
            return Vec::new();
        };
        apps.iter()
            .filter(|a| a.get("bundle_id").and_then(Value::as_str) == Some(bundle_id))
            .filter(|a| {
                a.get("start_time").and_then(Value::as_u64).unwrap_or(0) + 2_000_000 >= since_us
            })
            .filter_map(|a| a.get("pid").and_then(Value::as_i64).map(|p| p as i32))
            .collect()
    }

    /// Starts the dev app through LaunchServices with the scratch
    /// environment, in fake-backend mode when `snapshot` is given, and waits
    /// for its socket.
    pub fn launch_app(&self, snapshot: Option<&Path>) -> Result<AppRun, Launch> {
        self.launch_app_env(snapshot, &[])
    }

    /// [`Ctx::launch_app`] with more environment variables.
    pub fn launch_app_env(
        &self,
        snapshot: Option<&Path>,
        extra: &[(&'static str, String)],
    ) -> Result<AppRun, Launch> {
        let out = self.run.join(format!("app-{}.out", now_us()));
        let args: Vec<String> = match snapshot {
            Some(s) => vec!["--fake-backend".into(), s.display().to_string()],
            None => Vec::new(),
        };
        let mut env = self.env();
        env.extend(extra.iter().cloned());
        let since = now_us();
        let o = proc::run(
            Command::new("/usr/bin/open").args(proc::open_args(&self.app, &env, Some(&out), &args)),
            Duration::from_secs(30),
        );
        if !o.ok() {
            return Err(Launch::Failed(format!("open failed: {}", o.all().trim())));
        }
        let sock = self.sock.clone();
        let up = proc::wait_until(Duration::from_secs(20), || {
            sock.exists() || std::fs::read_to_string(&out).is_ok_and(|s| stub_crate(&s).is_some())
        });
        let printed = std::fs::read_to_string(&out).unwrap_or_default();
        let pids = self.pids_since(Variant::Dev.bundle_id(), since);
        if let Some(c) = stub_crate(&printed) {
            return Err(Launch::Stub(c));
        }
        if !up {
            for p in &pids {
                proc::terminate(*p);
            }
            return Err(Launch::Failed(format!(
                "the dev app did not bind {} within 20 s{}",
                self.sock.display(),
                if printed.trim().is_empty() {
                    String::new()
                } else {
                    format!(": {}", tail(&printed, 6))
                }
            )));
        }
        Ok(AppRun { pids })
    }

    /// Asks the app to quit through the helper, then makes sure every pid
    /// this run started is gone.
    pub fn stop_app(&self, run: &AppRun) {
        let _ = self.helper(&["quit"], Duration::from_secs(15));
        let pids = run.pids.clone();
        if !proc::wait_until(Duration::from_secs(5), || {
            pids.iter().all(|p| !proc::alive(*p))
        }) {
            for p in &pids {
                proc::terminate(*p);
            }
        }
        let _ = std::fs::remove_file(&self.sock);
    }

    /// Starts the fixture through LaunchServices and waits for its ready line.
    pub fn launch_fixture(&self, extra: &[&str]) -> Result<Fixture, String> {
        let log = self.run.join(format!("fixture-{}.jsonl", now_us()));
        let mut args = vec!["--log".to_string(), log.display().to_string()];
        args.extend(extra.iter().map(|s| s.to_string()));
        let o = proc::run(
            Command::new("/usr/bin/open").args(proc::open_args(&self.fixture, &[], None, &args)),
            Duration::from_secs(30),
        );
        if !o.ok() {
            return Err(format!("open failed: {}", o.all().trim()));
        }
        let mut ready = None;
        proc::wait_until(Duration::from_secs(20), || {
            ready = read_log(&log)
                .into_iter()
                .find(|l| l.get("event").and_then(Value::as_str) == Some("ready"));
            ready.is_some()
        });
        let ready = ready.ok_or_else(|| {
            format!(
                "the fixture wrote no ready line to {} within 20 s",
                log.display()
            )
        })?;
        let pid = ready
            .pointer("/value/pid")
            .and_then(Value::as_i64)
            .ok_or("the ready line has no pid")? as i32;
        Ok(Fixture { pid, log, ready })
    }
}

/// Why the app did not come up.
#[derive(Debug)]
pub enum Launch {
    /// It is still the scaffold stub (names the crate).
    Stub(String),
    Failed(String),
}

pub struct AppRun {
    pub pids: Vec<i32>,
}

pub struct Fixture {
    pub pid: i32,
    pub log: PathBuf,
    pub ready: Value,
}

impl Fixture {
    pub fn lines(&self) -> Vec<Value> {
        read_log(&self.log)
    }

    /// True when a line with this event and control (and value, if given) is
    /// in the log.
    pub fn has(&self, event: &str, control: &str, value: Option<&Value>) -> bool {
        self.lines().iter().any(|l| {
            l.get("event").and_then(Value::as_str) == Some(event)
                && l.get("control").and_then(Value::as_str) == Some(control)
                && value.is_none_or(|v| l.get("value") == Some(v))
        })
    }

    /// The `w<id>` of one fixture window (`form`, `list`, `dialogs`,
    /// `timing`, ...) from the ready line: a window number is its
    /// CGWindowID.
    pub fn window(&self, name: &str) -> Option<String> {
        self.ready
            .pointer("/value/windows")
            .and_then(Value::as_array)?
            .iter()
            .find(|w| w.get("name").and_then(Value::as_str) == Some(name))
            .and_then(|w| w.get("number").and_then(Value::as_i64))
            .map(|n| format!("w{n}"))
    }

    /// Waits up to `d` for such a line.
    pub fn wait_for(&self, d: Duration, event: &str, control: &str, value: Option<&Value>) -> bool {
        proc::wait_until(d, || self.has(event, control, value))
    }

    pub fn stop(&self) {
        proc::terminate(self.pid);
    }
}

pub fn read_log(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// The last `n` lines of a text.
pub fn tail(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.trim_end().lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// True when this Mac has an Apple Development signing identity (names only).
pub fn signing_identity_available() -> bool {
    let o = proc::run(
        Command::new("/usr/bin/security").args(["find-identity", "-v", "-p", "codesigning"]),
        Duration::from_secs(20),
    );
    o.stdout.contains("\"Apple Development: ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_keeps_the_end() {
        assert_eq!(tail("a\nb\nc\n", 2), "b\nc");
        assert_eq!(tail("a", 5), "a");
    }

    #[test]
    fn the_context_uses_scratch_paths() {
        let c = Ctx::new(false).unwrap();
        assert!(c.repo.join("Cargo.toml").is_file());
        assert!(c.sock.as_os_str().len() <= 104);
        assert!(c.home.starts_with(&c.run));
        assert!(
            !c.helper.starts_with(&c.app),
            "the helper copy is outside the bundle"
        );
        let env = c.env();
        assert!(
            env.iter()
                .any(|(k, v)| *k == "HOME" && v.starts_with(&*c.run.to_string_lossy()))
        );
        c.cleanup(false);
        assert!(!c.run.exists());
    }

    #[test]
    fn fixture_log_queries() {
        let c = Ctx::new(false).unwrap();
        let log = c.run.join("f.jsonl");
        std::fs::write(
            &log,
            "{\"seq\":1,\"t_ms\":0,\"event\":\"ready\",\"value\":{\"pid\":7}}\n{\"seq\":2,\"t_ms\":5,\"event\":\"value\",\"control\":\"form.name\",\"value\":\"Ada\"}\nnot json\n",
        )
        .unwrap();
        let f = Fixture {
            pid: 7,
            log: log.clone(),
            ready: serde_json::json!({"event": "ready", "value": {"pid": 7, "windows": [
                {"name": "form", "number": 41, "title": "Fixture Form"},
                {"name": "list", "number": 42, "title": "Fixture List"},
            ]}}),
        };
        assert_eq!(f.window("list").as_deref(), Some("w42"));
        assert_eq!(f.window("web"), None);
        assert_eq!(f.lines().len(), 2);
        assert!(f.has("value", "form.name", Some(&serde_json::json!("Ada"))));
        assert!(!f.has("value", "form.name", Some(&serde_json::json!("Bob"))));
        assert!(f.wait_for(Duration::from_millis(10), "value", "form.name", None));
        c.cleanup(false);
    }
}
