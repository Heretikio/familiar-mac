//! Ref numbers (DESIGN 7): `m<n>` is never reused, not even across runs of
//! the app. An agent may keep refs from before a restart in its context, so
//! a new run must not hand the same numbers out again for other elements.
//!
//! Each run starts above every number an earlier run could have given out.
//! The app keeps a high-water mark in a small file in its state folder and
//! reserves numbers in blocks: before a number past the reserved block is
//! handed out, the file is moved forward one block. A crash therefore never
//! leaves the file below a number that was given out. Without a file (tests),
//! numbers start at 1.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// How many numbers one write of the file reserves.
const BLOCK: u64 = 10_000;

/// 2026-01-01T00:00:00Z, the start of the clock-based fallback.
const EPOCH_2026: u64 = 1_767_225_600;

pub(crate) struct RefCounter {
    next: AtomicU64,
    /// The first number of this run; anything below came from an earlier run.
    base: u64,
    /// The file and the end of the reserved block (exclusive).
    file: Option<(PathBuf, Mutex<u64>)>,
}

impl RefCounter {
    /// Numbers from 1, with nothing kept between runs.
    pub fn in_memory() -> RefCounter {
        RefCounter {
            next: AtomicU64::new(1),
            base: 1,
            file: None,
        }
    }

    /// Numbers above the high-water mark kept in `path`. When the file cannot
    /// be written, the run starts from a number taken from the clock instead,
    /// so it still does not repeat an earlier run's numbers in practice.
    pub fn persisted(path: &Path) -> RefCounter {
        let mark = read_mark(path).unwrap_or(0).max(1);
        let (base, reserved) = match write_mark(path, mark + BLOCK) {
            Ok(()) => (mark, mark + BLOCK),
            Err(_) => {
                let base = mark.max(clock_base());
                // Try again from this base; if that fails too, keep trying
                // one block at a time as numbers are handed out.
                let _ = write_mark(path, base + BLOCK);
                (base, base + BLOCK)
            }
        };
        RefCounter {
            next: AtomicU64::new(base),
            base,
            file: Some((path.to_path_buf(), Mutex::new(reserved))),
        }
    }

    /// The next number, never handed out before.
    pub fn next(&self) -> u64 {
        let n = self.next.fetch_add(1, Ordering::SeqCst);
        if let Some((path, reserved)) = &self.file {
            let mut r = reserved.lock().unwrap_or_else(|p| p.into_inner());
            if n >= *r {
                let to = n + BLOCK;
                // A failed write is retried at the next block; numbers in
                // this run stay unique either way.
                let _ = write_mark(path, to);
                *r = to;
            }
        }
        n
    }

    /// The first number of this run.
    pub fn base(&self) -> u64 {
        self.base
    }

    /// The number the next call to [`RefCounter::next`] returns.
    pub fn peek(&self) -> u64 {
        self.next.load(Ordering::SeqCst)
    }
}

fn read_mark(path: &Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Writes the mark through a temp file and a rename, so a reader never sees
/// a half-written number.
fn write_mark(path: &Path, mark: u64) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, format!("{mark}\n"))?;
    std::fs::rename(&tmp, path)
}

/// Seconds since 2026 times 1000: grows faster than any run hands out refs
/// over a normal session, and keeps numbers shorter than raw epoch time.
fn clock_base() -> u64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    secs.saturating_sub(EPOCH_2026).saturating_mul(1000).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("fm-engine-counter-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("refs.next")
    }

    #[test]
    fn in_memory_starts_at_one() {
        let c = RefCounter::in_memory();
        assert_eq!(c.next(), 1);
        assert_eq!(c.next(), 2);
        assert_eq!(c.base(), 1);
    }

    #[test]
    fn a_new_run_starts_above_everything_the_last_run_gave_out() {
        let p = scratch("runs");
        let a = RefCounter::persisted(&p);
        let first: Vec<u64> = (0..5).map(|_| a.next()).collect();
        assert_eq!(first[0], 1);
        drop(a);
        let b = RefCounter::persisted(&p);
        assert!(b.base() > first[4], "{} <= {}", b.base(), first[4]);
        assert!(b.next() > first[4]);
    }

    #[test]
    fn crossing_a_block_moves_the_mark_before_the_number_is_used() {
        let p = scratch("block");
        let a = RefCounter::persisted(&p);
        let mut last = 0;
        for _ in 0..(BLOCK + 3) {
            last = a.next();
        }
        // The file is already past the last number given out, as after a crash.
        assert!(read_mark(&p).unwrap() > last);
        let b = RefCounter::persisted(&p);
        assert!(b.next() > last);
    }

    #[test]
    fn an_unwritable_file_falls_back_to_the_clock() {
        let dir = scratch("ro");
        // A file where the folder should be: create_dir_all fails.
        let parent = dir.parent().unwrap();
        std::fs::create_dir_all(parent.parent().unwrap()).unwrap();
        std::fs::write(parent, b"x").unwrap();
        let c = RefCounter::persisted(&dir);
        assert!(c.base() >= clock_base() - 1000);
        let _ = std::fs::remove_file(parent);
    }
}
