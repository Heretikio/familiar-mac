//! Shared test rig: a scratch HOME under FM_SCRATCH or FM_TEST_SCRATCH (or the
//! system temp folder when that does not exist) and the fakes, wired into a
//! `Ctx`. Nothing here reads or writes the real home folder.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use fm_install::ctx::Ctx;
use fm_install::fake::{BufConsole, FakeClock, FakeRunner, FakeTrash, RecordingFs};
use fm_proto::paths::Env;

/// 2026-12-08T12:00:00Z
pub const NOW: u64 = 1_796_731_200;

pub const IDENTITY: &str = "Apple Development: Sam Example (AAAA111111)";
pub const HASH: &str = "0123456789ABCDEF0123456789ABCDEF01234567";
pub const DR_A: &str = "designated => identifier \"io.heretik.familiar-mac\" and anchor apple generic and certificate leaf[subject.CN] = \"Apple Development: Sam Example (AAAA111111)\" and certificate 1[field.1.2.840.113635.100.6.2.1] /* exists */";

static N: AtomicU32 = AtomicU32::new(0);

/// A fresh scratch folder for one test.
pub fn scratch(name: &str) -> PathBuf {
    let base = std::env::var_os("FM_SCRATCH")
        .or_else(|| std::env::var_os("FM_TEST_SCRATCH"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("fm-install-tests").join(format!(
        "{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    if dir.exists() {
        std::fs::remove_dir_all(&dir).unwrap();
    }
    std::fs::create_dir_all(&dir).unwrap();
    // Resolve /tmp to /private/tmp so path comparisons hold.
    std::fs::canonicalize(&dir).unwrap()
}

pub struct Rig {
    pub root: PathBuf,
    pub home: PathBuf,
    pub runner: FakeRunner,
    pub fs: RecordingFs,
    pub trash: FakeTrash,
    pub clock: FakeClock,
    pub con: BufConsole,
    pub claude: Option<PathBuf>,
    pub cargo: Option<PathBuf>,
}

impl Rig {
    pub fn new(name: &str, runner: FakeRunner) -> Rig {
        let root = scratch(name);
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        Rig {
            fs: RecordingFs::new(&[&root]),
            trash: FakeTrash::new(root.join("Trash")),
            clock: FakeClock::at(NOW),
            con: BufConsole::new(),
            claude: None,
            cargo: None,
            runner,
            home,
            root,
        }
    }

    pub fn env(&self) -> Env {
        Env {
            home: self.home.clone(),
            sock_override: Some(self.root.join("mac.sock")),
            user_temp: self.root.join("tmp"),
        }
    }

    pub fn ctx(&self) -> Ctx<'_> {
        let mut c = Ctx::new(
            self.env(),
            &self.runner,
            &self.fs,
            &self.trash,
            &self.clock,
            &self.con,
        );
        c.claude = self.claude.clone();
        c.cargo = self.cargo.clone();
        c
    }

    pub fn installed_app(&self) -> PathBuf {
        self.home.join("Applications").join("Familiar for Mac.app")
    }

    pub fn installed_helper(&self) -> PathBuf {
        self.installed_app()
            .join("Contents")
            .join("Helpers")
            .join("familiar-mac")
    }

    /// Makes a bundle folder with a helper file and a marker file.
    pub fn make_bundle(&self, at: &Path, marker: &str) {
        let helpers = at.join("Contents").join("Helpers");
        std::fs::create_dir_all(&helpers).unwrap();
        std::fs::write(helpers.join("familiar-mac"), "#!/bin/sh\n").unwrap();
        std::fs::write(at.join("Contents").join("marker"), marker).unwrap();
    }

    pub fn write(&self, rel: &str, text: &str) -> PathBuf {
        let p = self.home.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        p
    }

    pub fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.home.join(rel)).unwrap()
    }

    /// Files in HOME whose name starts with `prefix`, recursively.
    pub fn files_starting(&self, dir: &str, prefix: &str) -> Vec<PathBuf> {
        let d = self.home.join(dir);
        let mut v: Vec<PathBuf> = std::fs::read_dir(&d)
            .map(|it| {
                it.filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| {
                        p.file_name()
                            .is_some_and(|n| n.to_string_lossy().starts_with(prefix))
                    })
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    pub fn text(&self) -> String {
        self.con.text()
    }
}

/// `security find-identity -v -p codesigning` with one Apple Development identity.
pub fn one_identity() -> String {
    format!("  1) {HASH} \"{IDENTITY}\"\n     1 valid identities found\n")
}
