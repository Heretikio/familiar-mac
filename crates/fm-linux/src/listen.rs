//! The socket systemd hands over (`sd_listen_fds`, socket activation): with
//! `familiar-desktop.socket` listening on `$XDG_RUNTIME_DIR/familiar/
//! desktop.sock`, the first connection starts the service with the
//! listening socket as fd 3, `LISTEN_FDS=1` and `LISTEN_PID` set to the
//! daemon's pid. Without them (a dev run) the daemon binds the socket
//! itself.

use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;

/// The first passed descriptor (`SD_LISTEN_FDS_START`).
pub const SD_LISTEN_FDS_START: RawFd = 3;

/// What the environment says was passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passed {
    /// How many descriptors, from fd 3 on. The daemon uses the first.
    pub count: usize,
}

/// The `sd_listen_fds` rules on the variables' values: nothing passed when
/// `LISTEN_FDS` is missing or 0, or `LISTEN_PID` is missing or names another
/// process (the variables leaked from a parent).
pub fn parse(
    listen_pid: Option<&str>,
    listen_fds: Option<&str>,
    own_pid: u32,
) -> Result<Option<Passed>, String> {
    let Some(fds) = listen_fds else {
        return Ok(None);
    };
    let Some(pid) = listen_pid else {
        return Ok(None);
    };
    let pid: u32 = pid
        .trim()
        .parse()
        .map_err(|_| format!("LISTEN_PID is not a pid: {pid:?}"))?;
    if pid != own_pid {
        return Ok(None);
    }
    let count: usize = fds
        .trim()
        .parse()
        .map_err(|_| format!("LISTEN_FDS is not a number: {fds:?}"))?;
    Ok((count > 0).then_some(Passed { count }))
}

fn sockopt_int(fd: RawFd, opt: libc::c_int) -> std::io::Result<libc::c_int> {
    let mut v: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `v` is valid for `len` bytes and getsockopt writes at most that many.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            opt,
            (&mut v as *mut libc::c_int).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(v)
}

/// Whether the socket listens: `SO_ACCEPTCONN` (Linux). Where Unix sockets
/// do not answer it (macOS, for the tests), a socket with a peer is taken
/// as not listening.
fn listens(fd: RawFd) -> std::io::Result<bool> {
    match sockopt_int(fd, libc::SO_ACCEPTCONN) {
        Ok(v) => Ok(v != 0),
        Err(e) if e.raw_os_error() == Some(libc::ENOPROTOOPT) => {
            // SAFETY: sockaddr_storage is plain data; all zeroes is valid.
            let mut addr: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
            let mut len = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
            // SAFETY: `addr` is valid for `len` bytes.
            let rc = unsafe {
                libc::getpeername(
                    fd,
                    (&mut addr as *mut libc::sockaddr_storage).cast(),
                    &mut len,
                )
            };
            Ok(rc != 0)
        }
        Err(e) => Err(e),
    }
}

/// Takes `fd` as the listening socket, after checking it is a Unix stream
/// socket that listens, and marks it close-on-exec so apps the daemon
/// starts do not inherit it.
pub fn take(fd: RawFd) -> Result<UnixListener, String> {
    // SAFETY: stat is plain data; all zeroes is valid.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `st` is valid for writing.
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(format!(
            "fd {fd} is not open: {}",
            std::io::Error::last_os_error()
        ));
    }
    if st.st_mode & libc::S_IFMT != libc::S_IFSOCK {
        return Err(format!("fd {fd} is not a socket"));
    }
    let ty = sockopt_int(fd, libc::SO_TYPE).map_err(|e| format!("fd {fd}: {e}"))?;
    if ty != libc::SOCK_STREAM {
        return Err(format!("fd {fd} is not a stream socket"));
    }
    if !listens(fd).map_err(|e| format!("fd {fd}: {e}"))? {
        return Err(format!("fd {fd} does not listen"));
    }
    // SAFETY: fcntl on a descriptor we checked is open.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    // SAFETY: as above.
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(format!(
            "fd {fd}: cannot set close-on-exec: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: the descriptor is an open listening socket that systemd gave
    // this process; nothing else in the process owns it.
    let l = unsafe { UnixListener::from_raw_fd(fd) };
    match l.local_addr() {
        Ok(_) => Ok(l),
        Err(e) => {
            // Not AF_UNIX: give the descriptor back without closing it.
            std::mem::forget(l);
            Err(format!("fd {fd} is not a Unix socket: {e}"))
        }
    }
}

/// The path a listener is bound to, when it has one.
pub fn bound_path(l: &UnixListener) -> Option<PathBuf> {
    l.local_addr()
        .ok()
        .and_then(|a| a.as_pathname().map(PathBuf::from))
}

/// The passed listener of this process, if systemd passed one. Clears the
/// `LISTEN_*` variables so the processes the daemon starts do not see
/// them.
///
/// # Safety
///
/// Changes the environment: call it before any other thread exists.
pub unsafe fn from_process() -> Result<Option<UnixListener>, String> {
    let pid = std::env::var("LISTEN_PID").ok();
    let fds = std::env::var("LISTEN_FDS").ok();
    let passed = parse(pid.as_deref(), fds.as_deref(), std::process::id())?;
    for k in ["LISTEN_PID", "LISTEN_FDS", "LISTEN_FDNAMES"] {
        // SAFETY: the caller guarantees no other thread runs yet.
        unsafe { std::env::remove_var(k) };
    }
    match passed {
        None => Ok(None),
        Some(_) => take(SD_LISTEN_FDS_START).map(Some),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::{AsRawFd, IntoRawFd};
    use std::os::unix::net::UnixStream;

    #[test]
    fn the_sd_listen_fds_rules() {
        assert_eq!(parse(None, None, 7).unwrap(), None);
        assert_eq!(parse(Some("7"), None, 7).unwrap(), None);
        assert_eq!(parse(None, Some("1"), 7).unwrap(), None);
        // Leaked from a parent: another pid.
        assert_eq!(parse(Some("8"), Some("1"), 7).unwrap(), None);
        assert_eq!(parse(Some("7"), Some("0"), 7).unwrap(), None);
        assert_eq!(
            parse(Some("7"), Some("1"), 7).unwrap(),
            Some(Passed { count: 1 })
        );
        assert_eq!(
            parse(Some(" 7 "), Some("2"), 7).unwrap(),
            Some(Passed { count: 2 })
        );
        assert!(parse(Some("x"), Some("1"), 7).is_err());
        assert!(parse(Some("7"), Some("one"), 7).is_err());
    }

    fn scratch_sock(name: &str) -> PathBuf {
        let base = std::env::var_os("FM_TEST_SCRATCH")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("fll");
        std::fs::create_dir_all(&base).unwrap();
        let p = base.join(format!("{name}-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn takes_a_listening_unix_socket_and_nothing_else() {
        let path = scratch_sock("take");
        let l = UnixListener::bind(&path).unwrap();
        let fd = l.into_raw_fd();
        let taken = take(fd).unwrap();
        assert_eq!(bound_path(&taken).as_deref(), Some(path.as_path()));
        // SAFETY: fcntl on an open descriptor.
        let flags = unsafe { libc::fcntl(taken.as_raw_fd(), libc::F_GETFD) };
        assert_ne!(flags & libc::FD_CLOEXEC, 0);
        let _c = UnixStream::connect(&path).unwrap();
        assert!(taken.accept().is_ok());
        drop(taken);
        let _ = std::fs::remove_file(&path);

        // A connected (not listening) socket, a pipe, no descriptor.
        let (a, _b) = UnixStream::pair().unwrap();
        assert!(take(a.as_raw_fd()).unwrap_err().contains("does not listen"));
        let mut p = [0; 2];
        // SAFETY: two ints for pipe to fill.
        assert_eq!(unsafe { libc::pipe(p.as_mut_ptr()) }, 0);
        assert!(take(p[0]).unwrap_err().contains("not a socket"));
        // SAFETY: closing the pipe we made.
        unsafe {
            libc::close(p[0]);
            libc::close(p[1]);
        }
        // Never a valid descriptor (a closed one could be reused by another test).
        assert!(take(-1).unwrap_err().contains("not open"));
    }
}
