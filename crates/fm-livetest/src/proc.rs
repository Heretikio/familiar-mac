//! Subprocesses with a deadline. fm-livetest acts on the world only through
//! subprocesses (DESIGN 19.3): bundle.sh, `open`, the helper, fm-ax-probe.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// What a finished (or killed) command produced.
#[derive(Debug, Clone, Default)]
pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.code == Some(0) && !self.timed_out
    }

    /// stdout and stderr together, for messages and stub detection.
    pub fn all(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

/// Runs `cmd` to completion or until `timeout`, then kills it.
pub fn run(cmd: &mut Command, timeout: Duration) -> Output {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Output {
                code: None,
                stderr: format!("cannot start {:?}: {e}", cmd.get_program()),
                ..Output::default()
            };
        }
    };
    let mut out = child.stdout.take().expect("piped");
    let mut err = child.stderr.take().expect("piped");
    let t_out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let t_err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() >= timeout => {
                timed_out = true;
                let _ = child.kill();
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break None,
        }
    };
    Output {
        code: status.and_then(|s| s.code()),
        stdout: t_out.join().unwrap_or_default(),
        stderr: t_err.join().unwrap_or_default(),
        timed_out,
    }
}

/// Waits until `f` is true or `timeout` passes, checking every 100 ms.
pub fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if f() {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Asks a process to end (SIGTERM). Only pids this run started.
pub fn terminate(pid: i32) {
    if pid > 1 {
        // SAFETY: plain kill(2) on a pid we launched.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
}

pub fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    pid > 1 && unsafe { libc::kill(pid, 0) } == 0
}

/// `open` arguments for a background launch of a bundle as a new instance:
/// `-g` (no activation), `-j` (hidden), `-n` (never reuse a running copy).
pub fn open_args(
    bundle: &Path,
    env: &[(&str, String)],
    stdio: Option<&Path>,
    args: &[String],
) -> Vec<String> {
    let mut v = vec!["-g".to_string(), "-j".to_string(), "-n".to_string()];
    for (k, val) in env {
        v.push("--env".into());
        v.push(format!("{k}={val}"));
    }
    if let Some(f) = stdio {
        v.push("--stdout".into());
        v.push(f.display().to_string());
        v.push("--stderr".into());
        v.push(f.display().to_string());
    }
    v.push("-a".into());
    v.push(bundle.display().to_string());
    if !args.is_empty() {
        v.push("--args".into());
        v.extend(args.iter().cloned());
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_and_times_out() {
        let o = run(Command::new("/bin/echo").arg("hi"), Duration::from_secs(5));
        assert!(o.ok());
        assert_eq!(o.stdout, "hi\n");
        let o = run(
            Command::new("/bin/sleep").arg("5"),
            Duration::from_millis(200),
        );
        assert!(o.timed_out && !o.ok());
        let o = run(
            &mut Command::new("/no/such/program"),
            Duration::from_secs(1),
        );
        assert!(o.stderr.contains("cannot start"));
    }

    #[test]
    fn open_never_activates_or_reuses() {
        let a = open_args(
            Path::new("/x/Familiar Fixture.app"),
            &[("HOME", "/s/home".into())],
            Some(Path::new("/s/out.txt")),
            &["--log".into(), "/s/f.jsonl".into()],
        );
        assert_eq!(&a[..3], &["-g", "-j", "-n"]);
        assert!(a.windows(2).any(|w| w == ["--env", "HOME=/s/home"]));
        let i = a.iter().position(|x| x == "-a").unwrap();
        assert_eq!(a[i + 1], "/x/Familiar Fixture.app");
        assert_eq!(a[i + 2], "--args");
        assert!(!a.iter().any(|x| x == "--activate" || x == "-F"));
    }

    #[test]
    fn waits_and_signals() {
        assert!(wait_until(Duration::from_millis(50), || true));
        assert!(!wait_until(Duration::from_millis(150), || false));
        assert!(alive(std::process::id() as i32));
        assert!(!alive(0));
    }
}
