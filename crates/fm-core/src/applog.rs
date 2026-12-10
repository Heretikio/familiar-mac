//! The app log (DESIGN 12): `~/Library/Logs/Familiar for Mac/app.log`
//! (dev: `Familiar for Mac (dev)`), rotated at 5 MB to `app.log.1`. Lines also
//! go to stderr, which the unified log keeps for a LaunchServices launch.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// Rotation size.
pub const MAX_BYTES: u64 = 5 * 1024 * 1024;

pub struct Logger {
    path: Option<PathBuf>,
    max: u64,
    file: Mutex<Option<File>>,
}

impl Logger {
    /// A log at `dir/app.log`.
    pub fn new(dir: &Path) -> Logger {
        Logger::with_limit(dir, MAX_BYTES)
    }

    pub fn with_limit(dir: &Path, max: u64) -> Logger {
        let _ = fs::create_dir_all(dir);
        Logger {
            path: Some(dir.join("app.log")),
            max,
            file: Mutex::new(None),
        }
    }

    /// A logger that writes nowhere but stderr (tests).
    pub fn null() -> Logger {
        Logger {
            path: None,
            max: MAX_BYTES,
            file: Mutex::new(None),
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn lock(&self) -> MutexGuard<'_, Option<File>> {
        self.file.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Writes one line with a timestamp and the pid.
    pub fn log(&self, msg: &str) {
        let line = format!(
            "{} [{}] {}\n",
            fm_proto::audit::now_rfc3339(),
            std::process::id(),
            msg.replace('\n', " | ")
        );
        eprint!("{line}");
        let Some(path) = &self.path else { return };
        let mut g = self.lock();
        let too_big =
            fs::metadata(path).map(|m| m.len()).unwrap_or(0) + line.len() as u64 > self.max;
        if too_big {
            *g = None;
            let _ = fs::rename(path, path.with_extension("log.1"));
        }
        if g.is_none() {
            *g = OpenOptions::new().create(true).append(true).open(path).ok();
        }
        if let Some(f) = g.as_mut() {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::scratch_dir;

    #[test]
    fn writes_and_rotates() {
        let dir = scratch_dir("applog")
            .join("Logs")
            .join("Familiar for Mac (dev)");
        let log = Logger::with_limit(&dir, 300);
        for i in 0..10 {
            log.log(&format!("line {i} with some padding to fill the file up"));
        }
        let cur = fs::read_to_string(dir.join("app.log")).unwrap();
        let old = fs::read_to_string(dir.join("app.log.1")).unwrap();
        assert!(cur.len() <= 300);
        assert!(cur.contains("line 9"));
        assert!(old.contains("line"));
        assert!(!cur.contains("line 0 "));
        Logger::null().log("to stderr only");
    }
}
