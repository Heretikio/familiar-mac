//! The two file operations `crate::sys` cannot do portably (package 4):
//! exchanging two folders in one step (`renameat2` with `RENAME_EXCHANGE`)
//! and the freedesktop.org Trash (Trash specification 1.0: `files/` and
//! `info/<name>.trashinfo` in `$XDG_DATA_HOME/Trash`, or `.Trash-<uid>` at
//! the top of another file system).
//!
//! The Trash code is plain Unix (`rename`, `open` with `O_EXCL`), so its
//! tests run on the Mac against scratch folders; only the exchange is Linux
//! only.

use std::ffi::OsStr;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

/// Exchanges two folders in one step: `renameat2(a, b, RENAME_EXCHANGE)`.
/// Both must exist; afterwards each name holds the other's content.
#[cfg(target_os = "linux")]
pub fn swap_dirs(a: &Path, b: &Path) -> io::Result<()> {
    use std::ffi::CString;
    /// From `<linux/fs.h>`; not every libc target exports it.
    const RENAME_EXCHANGE: libc::c_uint = 1 << 1;
    let c = |p: &Path| {
        CString::new(p.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))
    };
    let (ca, cb) = (c(a)?, c(b)?);
    // SAFETY: both are valid NUL-terminated paths for the call; the syscall
    // takes (olddirfd, oldpath, newdirfd, newpath, flags). Called through
    // syscall() because musl's renameat2 wrapper is newer than some targets.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            ca.as_ptr(),
            libc::AT_FDCWD,
            cb.as_ptr(),
            RENAME_EXCHANGE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Elsewhere only so the module builds (the Mac uses `renamex_np`).
#[cfg(not(target_os = "linux"))]
pub fn swap_dirs(_a: &Path, _b: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "renameat2 exists only on Linux",
    ))
}

/// Moves `p` to the Trash and returns where it went: the home Trash
/// (`$XDG_DATA_HOME/Trash`, else `~/.local/share/Trash`) when `p` is on the
/// same file system, else `.Trash-<uid>` at the top of `p`'s file system.
pub fn trash_item(p: &Path) -> io::Result<Option<PathBuf>> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // SAFETY: getuid has no failure mode.
    let uid = unsafe { libc::getuid() };
    trash_to(p, &home_trash()?, uid, &local_stamp(now)).map(Some)
}

/// `$XDG_DATA_HOME/Trash` (absolute only, per the base directory spec),
/// else `$HOME/.local/share/Trash`.
pub fn home_trash() -> io::Result<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(|h| PathBuf::from(h).join(".local").join("share"))
        })
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "neither XDG_DATA_HOME nor HOME is set",
            )
        })?;
    Ok(data.join("Trash"))
}

/// [`trash_item`] with the home Trash, uid and deletion time given.
pub fn trash_to(p: &Path, home_trash: &Path, uid: u32, stamp: &str) -> io::Result<PathBuf> {
    let p = absolute(p)?;
    let meta = std::fs::symlink_metadata(&p)?;
    if p.parent().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to move / to the Trash",
        ));
    }
    if dev_of_nearest(home_trash)? == meta.dev() {
        return move_into(&p, home_trash, &encode_path(&p), stamp);
    }
    let top = mount_top(&p, meta.dev())?;
    let trash = top.join(format!(".Trash-{uid}"));
    let rel = p.strip_prefix(&top).unwrap_or(&p).to_path_buf();
    move_into(&p, &trash, &encode_path(&rel), stamp)
}

/// Absolute without resolving the last component (a link is trashed as a
/// link, never its target).
fn absolute(p: &Path) -> io::Result<PathBuf> {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()?.join(p)
    };
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    Ok(out)
}

/// The device of `p`, or of its nearest existing ancestor.
fn dev_of_nearest(p: &Path) -> io::Result<u64> {
    let mut cur = Some(p);
    while let Some(c) = cur {
        if let Ok(m) = std::fs::metadata(c) {
            return Ok(m.dev());
        }
        cur = c.parent();
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no existing folder above the Trash",
    ))
}

/// The top folder of the file system `p` lives on (device `dev`).
fn mount_top(p: &Path, dev: u64) -> io::Result<PathBuf> {
    let mut top = p.parent().unwrap_or(p).to_path_buf();
    while let Some(up) = top.parent() {
        if std::fs::metadata(up)?.dev() != dev {
            break;
        }
        top = up.to_path_buf();
    }
    Ok(top)
}

fn mkdir_private(p: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(p)
}

/// Reserves a name with its `.trashinfo` (created with `O_EXCL`, so two
/// trashings never pick the same name), then renames `p` into `files/`.
fn move_into(p: &Path, trash: &Path, path_field: &str, stamp: &str) -> io::Result<PathBuf> {
    let files = trash.join("files");
    let info = trash.join("info");
    mkdir_private(&files)?;
    mkdir_private(&info)?;
    let name = p
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    let body = format!("[Trash Info]\nPath={path_field}\nDeletionDate={stamp}\n");
    for n in 1..10_000u32 {
        let cand = candidate(name, n);
        let mut info_name = cand.clone();
        info_name.push(".trashinfo");
        let info_path = info.join(&info_name);
        let dest = files.join(&cand);
        let f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&info_path);
        let mut f = match f {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        if std::fs::symlink_metadata(&dest).is_ok() {
            // An item without its info file: leave both alone.
            drop(f);
            let _ = std::fs::remove_file(&info_path);
            continue;
        }
        let written = f.write_all(body.as_bytes()).and_then(|_| f.sync_all());
        drop(f);
        if let Err(e) = written.and_then(|_| std::fs::rename(p, &dest)) {
            let _ = std::fs::remove_file(&info_path);
            return Err(e);
        }
        return Ok(dest);
    }
    Err(io::Error::other("the Trash has no free name for this item"))
}

/// `name`, then `name.2`, `name.3`, ...
fn candidate(name: &OsStr, n: u32) -> std::ffi::OsString {
    let mut s = name.to_os_string();
    if n > 1 {
        s.push(format!(".{n}"));
    }
    s
}

/// The `Path=` value: percent-encoded bytes, `/` kept (RFC 2396 as the
/// Trash specification asks).
pub fn encode_path(p: &Path) -> String {
    let mut out = String::new();
    for &b in p.as_os_str().as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'/' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `YYYY-MM-DDThh:mm:ss` in local time, as the specification asks.
// libc marks `time_t` deprecated on musl (its width changed in musl 1.2);
// it is the type localtime_r takes, and 64 bits on both Linux targets.
#[allow(deprecated)]
pub fn local_stamp(secs: u64) -> String {
    let t = secs as libc::time_t;
    // SAFETY: an all-zero tm is a valid value for localtime_r to fill.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the call.
    let ok = unsafe { !libc::localtime_r(&t, &mut tm).is_null() };
    if !ok {
        return crate::time::iso(secs).trim_end_matches('Z').to_string();
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        crate::linux::tests::scratch(name)
    }

    #[test]
    fn trashes_into_files_and_info_with_unique_names() {
        let d = scratch("trash");
        let trash = d.join("home/.local/share/Trash");
        let a = d.join("work/a dir");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(a.join("f"), "x").unwrap();
        let went = trash_to(&a, &trash, 1000, "2026-12-08T12:00:00").unwrap();
        assert_eq!(went, trash.join("files/a dir"));
        assert!(went.join("f").exists() && !a.exists());
        let info = std::fs::read_to_string(trash.join("info/a dir.trashinfo")).unwrap();
        assert_eq!(
            info,
            format!(
                "[Trash Info]\nPath={}\nDeletionDate=2026-12-08T12:00:00\n",
                encode_path(&a)
            )
        );
        assert!(info.contains("/a%20dir\n"), "{info}");

        // The same name again gets `.2`.
        std::fs::create_dir_all(&a).unwrap();
        let second = trash_to(&a, &trash, 1000, "2026-12-08T12:00:01").unwrap();
        assert_eq!(second, trash.join("files/a dir.2"));
        assert!(trash.join("info/a dir.2.trashinfo").exists());

        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(trash.join("files"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn a_link_goes_as_a_link() {
        let d = scratch("trash-link");
        let trash = d.join("Trash");
        let target = d.join("target");
        std::fs::write(&target, "keep").unwrap();
        let link = d.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let went = trash_to(&link, &trash, 1000, "2026-12-08T12:00:00").unwrap();
        assert!(
            std::fs::symlink_metadata(&went)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
    }

    #[test]
    fn a_missing_item_is_an_error_and_leaves_no_info() {
        let d = scratch("trash-missing");
        let trash = d.join("Trash");
        assert!(trash_to(&d.join("nope"), &trash, 1000, "x").is_err());
        assert!(!trash.join("info").exists());
    }

    #[test]
    fn encodes_like_the_specification() {
        assert_eq!(
            encode_path(Path::new("/home/u/a b/é")),
            "/home/u/a%20b/%C3%A9"
        );
        assert_eq!(encode_path(Path::new("rel/x_y-z.txt")), "rel/x_y-z.txt");
    }

    #[test]
    fn stamps_look_like_the_specification() {
        let s = local_stamp(1_796_731_200);
        assert_eq!(s.len(), 19, "{s}");
        assert_eq!(&s[4..5], "-");
        assert_eq!(&s[10..11], "T");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn swaps_two_folders() {
        let d = scratch("swap");
        let (a, b) = (d.join("a"), d.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("m"), "a").unwrap();
        std::fs::write(b.join("m"), "b").unwrap();
        swap_dirs(&a, &b).unwrap();
        assert_eq!(std::fs::read_to_string(a.join("m")).unwrap(), "b");
        assert_eq!(std::fs::read_to_string(b.join("m")).unwrap(), "a");
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn swap_is_linux_only() {
        let e = swap_dirs(Path::new("/a"), Path::new("/b")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Unsupported);
    }
}
