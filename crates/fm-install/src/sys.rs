//! Every effect setup, update, doctor and uninstall have on the world sits
//! behind one of these small traits, so tests run the same code with fakes
//! (see [`crate::fake`]): [`Runner`] for subprocesses, [`Fs`] for files,
//! [`Trash`] for moving things to the Trash, [`Clock`] for time and waits,
//! and [`Console`] for what a person sees and answers.

use std::ffi::CString;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// One subprocess to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Extra environment for the child.
    pub env: Vec<(String, String)>,
    /// Bytes fed to the child's stdin.
    pub stdin: Option<Vec<u8>>,
    /// Let the child write to our stderr (long builds) instead of capturing.
    pub show_output: bool,
    /// Hand the child our terminal (stdin, stdout, stderr): for another
    /// product's setup, which talks to the person itself. Nothing is captured.
    pub interactive: bool,
}

impl Cmd {
    pub fn new(program: impl Into<String>) -> Cmd {
        Cmd {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            stdin: None,
            show_output: false,
            interactive: false,
        }
    }

    pub fn arg(mut self, a: impl AsRef<std::ffi::OsStr>) -> Cmd {
        self.args.push(a.as_ref().to_string_lossy().into_owned());
        self
    }

    pub fn args<I, S>(mut self, it: I) -> Cmd
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        for a in it {
            self = self.arg(a);
        }
        self
    }

    pub fn cwd(mut self, p: impl Into<PathBuf>) -> Cmd {
        self.cwd = Some(p.into());
        self
    }

    pub fn env(mut self, k: &str, v: impl Into<String>) -> Cmd {
        self.env.push((k.to_string(), v.into()));
        self
    }

    pub fn stdin(mut self, data: Vec<u8>) -> Cmd {
        self.stdin = Some(data);
        self
    }

    pub fn show_output(mut self) -> Cmd {
        self.show_output = true;
        self
    }

    pub fn interactive(mut self) -> Cmd {
        self.interactive = true;
        self
    }

    /// `basename args...`, the form fakes match against and messages show.
    pub fn line(&self) -> String {
        let base = Path::new(&self.program)
            .file_name()
            .map(|b| b.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.program.clone());
        let mut s = base;
        for a in &self.args {
            s.push(' ');
            s.push_str(a);
        }
        s
    }
}

/// What a finished subprocess gave back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    /// Exit code; -1 when killed by a signal.
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.code == 0
    }

    pub fn ok_with(stdout: &str) -> Output {
        Output {
            code: 0,
            stdout: stdout.to_string(),
            stderr: String::new(),
        }
    }

    pub fn fail(code: i32, stderr: &str) -> Output {
        Output {
            code,
            stdout: String::new(),
            stderr: stderr.to_string(),
        }
    }

    /// The first non-empty line of stderr, else of stdout, for messages.
    pub fn first_error_line(&self) -> String {
        self.stderr
            .lines()
            .chain(self.stdout.lines())
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("no output")
            .to_string()
    }
}

/// Runs subprocesses.
pub trait Runner {
    /// `Err` only when the program could not be started.
    fn run(&self, cmd: &Cmd) -> io::Result<Output>;
}

/// Files and folders.
pub trait Fs {
    fn read(&self, p: &Path) -> io::Result<Vec<u8>>;
    fn exists(&self, p: &Path) -> bool;
    fn is_dir(&self, p: &Path) -> bool;
    /// Whether this user may create files in folder `p` (no write is made).
    fn writable(&self, p: &Path) -> bool;
    fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>>;
    /// Writes the whole file through a temporary file in the same folder and
    /// a rename, creating the folder when needed.
    fn write(&self, p: &Path, data: &[u8]) -> io::Result<()>;
    fn copy(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn create_dir_all(&self, p: &Path) -> io::Result<()>;
    /// Removes `p` only when it is an empty folder.
    fn remove_empty_dir(&self, p: &Path) -> io::Result<()>;
    /// Exchanges two folders in one step (`renamex_np` with `RENAME_SWAP`,
    /// atomic on APFS).
    fn swap(&self, a: &Path, b: &Path) -> io::Result<()>;
}

/// The Trash (the owner's rule: nothing of theirs is deleted).
pub trait Trash {
    /// Moves `p` to the Trash and returns where it went, when known.
    fn trash(&self, p: &Path) -> io::Result<Option<PathBuf>>;
}

/// Wall clock and waits.
pub trait Clock {
    /// Seconds since 1970-01-01 UTC.
    fn now(&self) -> u64;
    fn sleep(&self, d: Duration);
}

/// What a person sees and answers.
pub trait Console {
    /// One line on stdout.
    fn out(&self, line: &str);
    /// Whether stdin and stdout are a terminal (someone can answer).
    fn interactive(&self) -> bool;
    /// Asks a yes or no question; Enter means yes.
    fn ask_yes(&self, question: &str) -> bool;
}

// --- the real implementations -------------------------------------------------

/// Spawns real processes.
#[derive(Debug, Default, Clone, Copy)]
pub struct RealRunner;

impl Runner for RealRunner {
    fn run(&self, cmd: &Cmd) -> io::Result<Output> {
        let mut c = Command::new(&cmd.program);
        c.args(&cmd.args);
        if let Some(d) = &cmd.cwd {
            c.current_dir(d);
        }
        for (k, v) in &cmd.env {
            c.env(k, v);
        }
        if cmd.interactive {
            let status = c
                .stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .status()?;
            return Ok(Output {
                code: status.code().unwrap_or(-1),
                ..Output::default()
            });
        }
        c.stdin(if cmd.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        if cmd.show_output {
            // The child's output goes to our stderr, so our stdout keeps
            // only setup's own lines.
            let err = io::stderr().as_fd().try_clone_to_owned()?;
            let err2 = err.try_clone()?;
            c.stdout(Stdio::from(err)).stderr(Stdio::from(err2));
        } else {
            c.stdout(Stdio::piped()).stderr(Stdio::piped());
        }
        let mut child = c.spawn()?;
        // Feed stdin from its own thread so a child that writes before it
        // has read everything cannot block on a full pipe.
        let feeder = match (&cmd.stdin, child.stdin.take()) {
            (Some(data), Some(mut sin)) => {
                let data = data.clone();
                // A child that exits without reading gives a broken pipe;
                // its exit code says what happened.
                Some(std::thread::spawn(move || {
                    let _ = sin.write_all(&data);
                }))
            }
            _ => None,
        };
        let out = child.wait_with_output()?;
        if let Some(f) = feeder {
            let _ = f.join();
        }
        Ok(Output {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// The real file system.
#[derive(Debug, Default, Clone, Copy)]
pub struct RealFs;

fn cpath(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))
}

impl Fs for RealFs {
    fn read(&self, p: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(p)
    }

    fn exists(&self, p: &Path) -> bool {
        std::fs::symlink_metadata(p).is_ok()
    }

    fn is_dir(&self, p: &Path) -> bool {
        p.is_dir()
    }

    fn writable(&self, p: &Path) -> bool {
        let Ok(c) = cpath(p) else { return false };
        // SAFETY: `c` is a valid NUL-terminated path for the call.
        unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
    }

    fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        let mut v = Vec::new();
        for e in std::fs::read_dir(p)? {
            v.push(e?.path());
        }
        v.sort();
        Ok(v)
    }

    fn write(&self, p: &Path, data: &[u8]) -> io::Result<()> {
        let dir = p
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no parent folder"))?;
        std::fs::create_dir_all(dir)?;
        let name = p
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
        let tmp = dir.join(format!(
            ".{}.tmp-{}",
            name.to_string_lossy(),
            std::process::id()
        ));
        // The temporary file is created with the old file's mode (a 0600
        // ~/.claude.json stays 0600), or 0600 for a new file, before any data
        // is written, so a config holding secrets is never readable by others,
        // not even for the moment before the rename. A leftover from a crash
        // is removed first: opening it would keep its old mode.
        let mode = std::fs::metadata(p)
            .map(|m| m.permissions().mode() & 0o7777)
            .unwrap_or(0o600);
        let _ = std::fs::remove_file(&tmp);
        let written = (|| {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(mode)
                .open(&tmp)?;
            // The umask may have taken bits off the requested mode.
            f.set_permissions(std::fs::Permissions::from_mode(mode))?;
            f.write_all(data)?;
            f.sync_all()
        })();
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        std::fs::rename(&tmp, p)
    }

    fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::copy(from, to).map(|_| ())
    }

    fn create_dir_all(&self, p: &Path) -> io::Result<()> {
        std::fs::create_dir_all(p)
    }

    fn remove_empty_dir(&self, p: &Path) -> io::Result<()> {
        std::fs::remove_dir(p)
    }

    fn swap(&self, a: &Path, b: &Path) -> io::Result<()> {
        swap_dirs(a, b)
    }
}

/// `renamex_np` with `RENAME_SWAP` (Linux: `crate::linux::sys::swap_dirs`).
#[cfg(target_os = "macos")]
fn swap_dirs(a: &Path, b: &Path) -> io::Result<()> {
    let (ca, cb) = (cpath(a)?, cpath(b)?);
    // SAFETY: both are valid NUL-terminated paths for the call.
    let rc = unsafe { libc::renamex_np(ca.as_ptr(), cb.as_ptr(), libc::RENAME_SWAP) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
use crate::linux::sys::{swap_dirs, trash_item};

/// The real Trash, through `NSFileManager trashItemAtURL`.
#[derive(Debug, Default, Clone, Copy)]
pub struct RealTrash;

impl Trash for RealTrash {
    fn trash(&self, p: &Path) -> io::Result<Option<PathBuf>> {
        trash_item(p)
    }
}

/// `NSFileManager trashItemAtURL` (Linux: `crate::linux::sys::trash_item`).
#[cfg(target_os = "macos")]
fn trash_item(p: &Path) -> io::Result<Option<PathBuf>> {
    use objc2_foundation::{NSFileManager, NSString, NSURL};
    let s = p
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path is not UTF-8"))?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(s));
    let fm = NSFileManager::defaultManager();
    let mut went = None;
    fm.trashItemAtURL_resultingItemURL_error(&url, Some(&mut went))
        .map_err(|e| io::Error::other(e.localizedDescription().to_string()))?;
    Ok(went
        .and_then(|u| u.path())
        .map(|s| PathBuf::from(s.to_string())))
}

/// The system clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct RealClock;

impl Clock for RealClock {
    fn now(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// stdout and stdin.
#[derive(Debug, Default, Clone, Copy)]
pub struct RealConsole;

impl Console for RealConsole {
    fn out(&self, line: &str) {
        let mut o = io::stdout().lock();
        let _ = writeln!(o, "{line}");
        let _ = o.flush();
    }

    fn interactive(&self) -> bool {
        // SAFETY: isatty only inspects the descriptors.
        unsafe { libc::isatty(0) == 1 && libc::isatty(1) == 1 }
    }

    fn ask_yes(&self, question: &str) -> bool {
        let mut o = io::stdout().lock();
        let _ = write!(o, "{question}");
        let _ = o.flush();
        drop(o);
        let mut line = String::new();
        if io::stdin().read_line(&mut line).is_err() {
            return false;
        }
        let a = line.trim().to_ascii_lowercase();
        a.is_empty() || a == "y" || a == "yes"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmd_line_uses_the_basename() {
        let c = Cmd::new("/usr/bin/codesign").args(["-d", "-r-", "/x y.app"]);
        assert_eq!(c.line(), "codesign -d -r- /x y.app");
    }

    #[test]
    fn real_runner_captures_and_feeds_stdin() {
        let o = RealRunner
            .run(&Cmd::new("/bin/cat").stdin(b"hello".to_vec()))
            .unwrap();
        assert_eq!(o.code, 0);
        assert_eq!(o.stdout, "hello");
        let f = RealRunner
            .run(&Cmd::new("/bin/sh").args(["-c", "echo nope >&2; exit 3"]))
            .unwrap();
        assert_eq!(f.code, 3);
        assert_eq!(f.first_error_line(), "nope");
    }

    #[test]
    fn real_runner_interactive_keeps_the_exit_code() {
        let o = RealRunner
            .run(&Cmd::new("/bin/sh").args(["-c", "exit 4"]).interactive())
            .unwrap();
        assert_eq!(o.code, 4);
        assert!(o.stdout.is_empty());
    }
}
