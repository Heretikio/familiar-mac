//! Test doubles for the traits in [`crate::sys`]. Public so integration tests
//! and other crates' tests can drive setup, update, doctor and uninstall
//! without touching the real home folder, the Trash or any app.

use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use crate::sys::{Clock, Cmd, Console, Fs, Output, RealFs, RealRunner, Runner, Trash};

type Responder = Box<dyn Fn(&Cmd) -> Output + Send + Sync>;

struct Rule {
    prefix: String,
    respond: Responder,
    /// Answers given in turn before `respond` takes over.
    queue: Mutex<VecDeque<Output>>,
}

/// A [`Runner`] that answers from rules matched on [`Cmd::line`] by prefix
/// (the longest matching prefix wins) and records every command. Programs
/// named in `passthrough` (by basename) run for real.
pub struct FakeRunner {
    rules: Vec<Rule>,
    passthrough: Vec<String>,
    calls: Mutex<Vec<Cmd>>,
}

impl Default for FakeRunner {
    fn default() -> Self {
        FakeRunner::new()
    }
}

impl FakeRunner {
    pub fn new() -> FakeRunner {
        FakeRunner {
            rules: Vec::new(),
            passthrough: Vec::new(),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Commands whose line starts with `prefix` answer `out`.
    pub fn on(mut self, prefix: &str, out: Output) -> FakeRunner {
        self.rules.push(Rule {
            prefix: prefix.to_string(),
            respond: Box::new(move |_| out.clone()),
            queue: Mutex::new(VecDeque::new()),
        });
        self
    }

    /// Commands whose line starts with `prefix` answer each of `outs` in
    /// turn, then the last one forever.
    pub fn on_seq(mut self, prefix: &str, outs: Vec<Output>) -> FakeRunner {
        let last = outs.last().cloned().unwrap_or_default();
        self.rules.push(Rule {
            prefix: prefix.to_string(),
            respond: Box::new(move |_| last.clone()),
            queue: Mutex::new(outs.into()),
        });
        self
    }

    /// Commands whose line starts with `prefix` answer what `f` returns.
    pub fn on_fn(
        mut self,
        prefix: &str,
        f: impl Fn(&Cmd) -> Output + Send + Sync + 'static,
    ) -> FakeRunner {
        self.rules.push(Rule {
            prefix: prefix.to_string(),
            respond: Box::new(f),
            queue: Mutex::new(VecDeque::new()),
        });
        self
    }

    /// Runs programs with this basename for real (git, ditto in scratch
    /// folders, a recorder script).
    pub fn passthrough(mut self, basename: &str) -> FakeRunner {
        self.passthrough.push(basename.to_string());
        self
    }

    /// Every command run so far.
    pub fn calls(&self) -> Vec<Cmd> {
        self.calls.lock().unwrap().clone()
    }

    /// [`Cmd::line`] of every command run so far.
    pub fn lines(&self) -> Vec<String> {
        self.calls().iter().map(Cmd::line).collect()
    }

    /// Whether any command line starts with `prefix`.
    pub fn ran(&self, prefix: &str) -> bool {
        self.lines().iter().any(|l| l.starts_with(prefix))
    }
}

impl Runner for FakeRunner {
    fn run(&self, cmd: &Cmd) -> io::Result<Output> {
        self.calls.lock().unwrap().push(cmd.clone());
        let base = Path::new(&cmd.program)
            .file_name()
            .map(|b| b.to_string_lossy().into_owned())
            .unwrap_or_default();
        if self.passthrough.contains(&base) {
            return RealRunner.run(cmd);
        }
        let line = cmd.line();
        let rule = self
            .rules
            .iter()
            .filter(|r| line.starts_with(&r.prefix))
            .max_by_key(|r| r.prefix.len());
        match rule {
            Some(r) => {
                if let Some(o) = r.queue.lock().unwrap().pop_front() {
                    return Ok(o);
                }
                Ok((r.respond)(cmd))
            }
            None => Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("fake runner: nothing scripted for {line:?}"),
            )),
        }
    }
}

/// The real file system with every write recorded, and refused outside the
/// allowed roots (a test's scratch folder), so a bug cannot reach the real
/// home folder.
pub struct RecordingFs {
    roots: Vec<PathBuf>,
    writes: Mutex<Vec<String>>,
}

impl RecordingFs {
    /// Writes are allowed only under `roots`.
    pub fn new(roots: &[&Path]) -> RecordingFs {
        RecordingFs {
            roots: roots.iter().map(|p| p.to_path_buf()).collect(),
            writes: Mutex::new(Vec::new()),
        }
    }

    /// Every write, as `"<op> <path>"`.
    pub fn writes(&self) -> Vec<String> {
        self.writes.lock().unwrap().clone()
    }

    fn record(&self, op: &str, p: &Path) -> io::Result<()> {
        self.writes
            .lock()
            .unwrap()
            .push(format!("{op} {}", p.display()));
        if self.roots.iter().any(|r| p.starts_with(r)) {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("test fs: write outside the scratch folder: {}", p.display()),
            ))
        }
    }
}

impl Fs for RecordingFs {
    fn read(&self, p: &Path) -> io::Result<Vec<u8>> {
        RealFs.read(p)
    }
    fn exists(&self, p: &Path) -> bool {
        RealFs.exists(p)
    }
    fn is_dir(&self, p: &Path) -> bool {
        RealFs.is_dir(p)
    }
    fn writable(&self, p: &Path) -> bool {
        RealFs.writable(p)
    }
    fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        RealFs.read_dir(p)
    }
    fn write(&self, p: &Path, data: &[u8]) -> io::Result<()> {
        self.record("write", p)?;
        RealFs.write(p, data)
    }
    fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.record("copy", to)?;
        RealFs.copy(from, to)
    }
    fn create_dir_all(&self, p: &Path) -> io::Result<()> {
        self.record("mkdir", p)?;
        RealFs.create_dir_all(p)
    }
    fn remove_empty_dir(&self, p: &Path) -> io::Result<()> {
        self.record("rmdir", p)?;
        RealFs.remove_empty_dir(p)
    }
    fn swap(&self, a: &Path, b: &Path) -> io::Result<()> {
        self.record("swap", a)?;
        self.record("swap", b)?;
        RealFs.swap(a, b)
    }
}

/// A Trash that is a scratch folder: items are renamed into it and recorded.
pub struct FakeTrash {
    dir: PathBuf,
    items: Mutex<Vec<PathBuf>>,
}

impl FakeTrash {
    /// `dir` must be on the same volume as what gets trashed (a scratch folder).
    pub fn new(dir: impl Into<PathBuf>) -> FakeTrash {
        FakeTrash {
            dir: dir.into(),
            items: Mutex::new(Vec::new()),
        }
    }

    /// The original paths of everything trashed so far.
    pub fn items(&self) -> Vec<PathBuf> {
        self.items.lock().unwrap().clone()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

impl Trash for FakeTrash {
    fn trash(&self, p: &Path) -> io::Result<Option<PathBuf>> {
        std::fs::create_dir_all(&self.dir)?;
        let mut items = self.items.lock().unwrap();
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "item".into());
        let dest = self.dir.join(format!("{}-{name}", items.len() + 1));
        std::fs::rename(p, &dest)?;
        items.push(p.to_path_buf());
        Ok(Some(dest))
    }
}

/// A clock that only moves when slept on or told to.
pub struct FakeClock {
    now: Mutex<u64>,
    slept: Mutex<Duration>,
}

impl FakeClock {
    pub fn at(secs: u64) -> FakeClock {
        FakeClock {
            now: Mutex::new(secs),
            slept: Mutex::new(Duration::ZERO),
        }
    }

    pub fn advance(&self, secs: u64) {
        *self.now.lock().unwrap() += secs;
    }

    /// The total time slept.
    pub fn slept(&self) -> Duration {
        *self.slept.lock().unwrap()
    }
}

impl Clock for FakeClock {
    fn now(&self) -> u64 {
        *self.now.lock().unwrap()
    }

    fn sleep(&self, d: Duration) {
        *self.slept.lock().unwrap() += d;
        *self.now.lock().unwrap() += d.as_secs().max(1);
    }
}

/// A console that keeps the lines and gives a fixed answer.
pub struct BufConsole {
    lines: Mutex<Vec<String>>,
    interactive: bool,
    answer: bool,
    asked: Mutex<Vec<String>>,
}

impl BufConsole {
    /// Not a terminal: nobody can answer.
    pub fn new() -> BufConsole {
        BufConsole {
            lines: Mutex::new(Vec::new()),
            interactive: false,
            answer: false,
            asked: Mutex::new(Vec::new()),
        }
    }

    /// A terminal whose person answers `answer`.
    pub fn answering(answer: bool) -> BufConsole {
        BufConsole {
            interactive: true,
            answer,
            ..BufConsole::new()
        }
    }

    pub fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    pub fn text(&self) -> String {
        self.lines().join("\n")
    }

    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

impl Default for BufConsole {
    fn default() -> Self {
        BufConsole::new()
    }
}

impl Console for BufConsole {
    fn out(&self, line: &str) {
        self.lines.lock().unwrap().push(line.to_string());
    }

    fn interactive(&self) -> bool {
        self.interactive
    }

    fn ask_yes(&self, question: &str) -> bool {
        self.asked.lock().unwrap().push(question.to_string());
        self.answer
    }
}
