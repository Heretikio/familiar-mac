//! Binding mac.sock (DESIGN 4.1): folder 0700, socket 0600, and a leftover
//! socket removed only when nothing answers on it within 500 ms.

use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

/// How long a leftover socket gets to answer before it is treated as dead.
pub const LEFTOVER_WAIT: Duration = Duration::from_millis(500);

/// What was found at the socket path before binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leftover {
    /// Nothing there.
    None,
    /// A socket nobody answered on; it was removed.
    RemovedDead,
}

/// Why the socket could not be bound.
#[derive(Debug)]
pub enum BindError {
    /// Another process answers on the path (another instance is serving).
    InUse,
    /// The folder belongs to another user, or the path is not a socket.
    Unsafe(String),
    Io(io::Error),
}

impl std::fmt::Display for BindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BindError::InUse => f.write_str("another process is already serving this socket"),
            BindError::Unsafe(s) => f.write_str(s),
            BindError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for BindError {}

impl From<io::Error> for BindError {
    fn from(e: io::Error) -> Self {
        BindError::Io(e)
    }
}

/// True when something accepts a connection on `path` within `wait`.
pub fn answers(path: &Path, wait: Duration) -> bool {
    let (tx, rx) = mpsc::channel();
    let p = path.to_path_buf();
    // connect() on a Unix socket either succeeds or fails at once in the
    // normal cases; a full backlog can block, hence the thread and the wait.
    std::thread::spawn(move || {
        let _ = tx.send(UnixStream::connect(&p).is_ok());
    });
    rx.recv_timeout(wait).unwrap_or(false)
}

/// Makes the socket folder (0700, owned by this user) and removes a dead
/// leftover, then binds and sets the socket to 0600.
pub fn bind(path: &Path) -> Result<(UnixListener, Leftover), BindError> {
    let dir = path
        .parent()
        .ok_or_else(|| BindError::Unsafe(format!("{} has no folder", path.display())))?;
    ensure_private_dir(dir)?;
    let mut leftover = Leftover::None;
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.file_type().is_socket() {
                return Err(BindError::Unsafe(format!(
                    "{} exists and is not a socket; not touching it",
                    path.display()
                )));
            }
            if answers(path, LEFTOVER_WAIT) {
                return Err(BindError::InUse);
            }
            fs::remove_file(path)?;
            leftover = Leftover::RemovedDead;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok((listener, leftover))
}

/// Creates `dir` with mode 0700, or checks that an existing one belongs to
/// this user and sets it to 0700.
pub fn ensure_private_dir(dir: &Path) -> Result<(), BindError> {
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if !meta.is_dir() {
                return Err(BindError::Unsafe(format!(
                    "{} is not a folder",
                    dir.display()
                )));
            }
            if meta.uid() != uid {
                return Err(BindError::Unsafe(format!(
                    "{} belongs to another user",
                    dir.display()
                )));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dir)?;
        }
        Err(e) => return Err(e.into()),
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Removes the socket file when it is still a socket (at quit).
pub fn remove_socket(path: &Path) {
    if let Ok(m) = fs::symlink_metadata(path)
        && m.file_type().is_socket()
    {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::scratch_dir;

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn binds_with_private_modes() {
        let root = scratch_dir("sock-modes");
        let sock = root.join("d").join("m.sock");
        let (l, left) = bind(&sock).unwrap();
        assert_eq!(left, Leftover::None);
        assert_eq!(mode(sock.parent().unwrap()), 0o700);
        assert_eq!(mode(&sock), 0o600);
        assert!(fs::symlink_metadata(&sock).unwrap().file_type().is_socket());
        drop(l);
    }

    #[test]
    fn an_existing_folder_is_tightened_to_0700() {
        let root = scratch_dir("sock-tighten");
        let dir = root.join("d");
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let (_l, _) = bind(&dir.join("m.sock")).unwrap();
        assert_eq!(mode(&dir), 0o700);
    }

    #[test]
    fn an_answering_leftover_is_kept() {
        let root = scratch_dir("sock-live");
        let sock = root.join("s").join("m.sock");
        let (first, _) = bind(&sock).unwrap();
        // The first listener keeps answering (the kernel accepts into its backlog).
        match bind(&sock) {
            Err(BindError::InUse) => {}
            other => panic!("expected InUse, got {other:?}"),
        }
        assert!(sock.exists(), "the live socket must stay");
        assert!(answers(&sock, LEFTOVER_WAIT));
        drop(first);
    }

    #[test]
    fn a_dead_leftover_is_removed() {
        let root = scratch_dir("sock-dead");
        let sock = root.join("s").join("m.sock");
        {
            let (l, _) = bind(&sock).unwrap();
            drop(l); // the file stays behind, nobody listens
        }
        assert!(sock.exists());
        assert!(!answers(&sock, LEFTOVER_WAIT));
        let (_l, left) = bind(&sock).unwrap();
        assert_eq!(left, Leftover::RemovedDead);
        assert_eq!(mode(&sock), 0o600);
    }

    #[test]
    fn a_regular_file_is_never_removed() {
        let root = scratch_dir("sock-file");
        let dir = root.join("s");
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("m.sock");
        fs::write(&p, b"not a socket").unwrap();
        assert!(matches!(bind(&p), Err(BindError::Unsafe(_))));
        assert_eq!(fs::read(&p).unwrap(), b"not a socket");
    }
}
