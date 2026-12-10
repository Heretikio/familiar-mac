//! Peer checks on Linux (LINUX-VIABILITY 4.6), the twin of `macos.rs` with
//! the same public names. `SO_PEERCRED` gives the peer's uid and pid,
//! `SO_PEERPIDFD` (kernel 6.5 and later) a pidfd that rules out pid reuse,
//! and `/proc/<pid>/exe` the peer's running executable, compared by device
//! and inode with the installed copy. The decisions themselves live in
//! `linux/ident.rs` (pure, tested on every system); this file only makes
//! the system calls.
//!
//! Those socket options describe the peer truthfully only on the accepting
//! side. A client's `SO_PEERCRED` and `SO_PEERPIDFD` are copied from the
//! listening socket as it was at `listen()` time, which under socket
//! activation is systemd's user manager. So the helper checks the daemon by
//! the credentials the kernel attaches to the daemon's answer
//! (`SCM_CREDENTIALS` and `SCM_PIDFD`, asked for with `SO_PASSCRED` and
//! `SO_PASSPIDFD` before connecting): [`connect_for_sender_check`] and
//! [`check_sender`].
//!
//! The strength follows this process's own location, decided once per
//! process like the Mac's signature lookup: the installed daemon or helper
//! (`~/.local/lib/familiar/familiar-desktop[-app]`) demands the installed
//! peer; a dev build checks the uid only.

mod ident;
pub mod seal;

pub use ident::{
    APP_FILE, ExeId, HELPER_FILE, Liveness, PeerCheck, PeerError, PeerInfo, SigningInfo, decide,
    identifier_in, installed_file_for, strip_deleted,
};

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use fm_proto::os::Os;
use fm_proto::paths::Env;

/// `SO_PEERPIDFD` (asm-generic, so x86_64 and aarch64); the libc crate does
/// not name it yet.
const SO_PEERPIDFD: libc::c_int = 77;

fn peer_ucred(fd: RawFd) -> io::Result<libc::ucred> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` is valid for `len` bytes and getsockopt writes at most that many.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(cred)
}

/// The peer's effective uid (`SO_PEERCRED`).
pub fn peer_cred(fd: RawFd) -> io::Result<u32> {
    peer_ucred(fd).map(|c| c.uid)
}

/// The peer's pid (`SO_PEERCRED`), for display and the parent chain only.
pub fn peer_pid(fd: RawFd) -> io::Result<i32> {
    peer_ucred(fd).map(|c| c.pid)
}

/// The peer's pidfd, or `None` when the kernel has no `SO_PEERPIDFD`.
fn peer_pidfd(fd: RawFd) -> io::Result<Option<OwnedFd>> {
    let mut pidfd: libc::c_int = -1;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `pidfd` is valid for `len` bytes and getsockopt writes at most that many.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            SO_PEERPIDFD,
            (&mut pidfd as *mut libc::c_int).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        let e = io::Error::last_os_error();
        return match e.raw_os_error() {
            Some(libc::ENOPROTOOPT) | Some(libc::EINVAL) => Ok(None),
            _ => Err(e),
        };
    }
    if pidfd < 0 {
        return Ok(None);
    }
    // SAFETY: the kernel just gave us this descriptor and nothing else owns it.
    Ok(Some(unsafe { OwnedFd::from_raw_fd(pidfd) }))
}

/// Whether the process behind `pidfd` has exited (a pidfd polls readable
/// once its process is gone).
fn pidfd_exited(pidfd: &OwnedFd) -> io::Result<bool> {
    let mut p = libc::pollfd {
        fd: pidfd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd, no wait.
    let rc = unsafe { libc::poll(&mut p, 1, 0) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(rc > 0 && p.revents & libc::POLLIN != 0)
}

/// uid, pid, running executable and liveness of the peer. The executable
/// is read while the pidfd is held and counts only when the pidfd still
/// shows the process alive afterwards.
pub fn peer_info(fd: RawFd) -> io::Result<PeerInfo> {
    let c = peer_ucred(fd)?;
    let pidfd = peer_pidfd(fd)?;
    let exe = if c.pid > 0 {
        ExeId::of(Path::new(&format!("/proc/{}/exe", c.pid))).ok()
    } else {
        // The peer is in another pid namespace: no pid to read.
        None
    };
    let liveness = match &pidfd {
        None => Liveness::Unchecked,
        Some(p) if pidfd_exited(p)? => Liveness::Gone,
        Some(_) => Liveness::Alive,
    };
    Ok(PeerInfo {
        uid: c.uid,
        pid: c.pid,
        exe,
        liveness,
    })
}

/// The install folder, canonical when it exists (so it compares with
/// `/proc/self/exe`, which is canonical).
fn install_dir() -> PathBuf {
    let d = Env::from_process().installed_app_on(Os::Linux);
    d.canonicalize().unwrap_or(d)
}

/// The macOS requirement text; kept so shared callers build (doctor).
pub fn requirement_text(identifier: &str, cn: &str) -> String {
    format!(
        "anchor apple generic and identifier \"{identifier}\" and certificate leaf[subject.CN] = \"{cn}\""
    )
}

/// This process's identity: the prod app or helper id when it runs from
/// the install folder, else `None` (a dev build). Decided once, at the first
/// call, so a later update that replaces the file cannot change it.
pub fn own_signing() -> Option<SigningInfo> {
    static OWN: OnceLock<Option<SigningInfo>> = OnceLock::new();
    OWN.get_or_init(|| {
        let exe = std::env::current_exe().ok()?;
        let exe = PathBuf::from(strip_deleted(&exe.to_string_lossy()));
        identifier_in(&install_dir(), &exe).map(|id| SigningInfo {
            identifier: id.to_string(),
            leaf_cn: String::new(),
        })
    })
    .clone()
}

/// The identifier of the executable at `path` by the same rule (no
/// signature to read on Linux).
pub fn static_identifier(path: &Path) -> Option<String> {
    let p = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    identifier_in(&install_dir(), &p).map(str::to_string)
}

/// Checks the peer of a connected Unix socket. Only the accepting side may
/// use it: a client's `SO_PEERCRED` names whoever called `listen()`, which
/// under socket activation is systemd, not the daemon (the helper uses
/// [`connect_for_sender_check`] and [`check_sender`] instead).
pub fn check_peer(fd: RawFd, expected_identifier: &str) -> Result<PeerCheck, PeerError> {
    check_peer_info(&peer_info(fd)?, expected_identifier)
}

/// The same check on credentials already read (lets tests forge a peer).
pub fn check_peer_info(info: &PeerInfo, expected_identifier: &str) -> Result<PeerCheck, PeerError> {
    // SAFETY: getuid cannot fail.
    let own = unsafe { libc::getuid() };
    decide(info, expected_identifier, own, &install_dir())
}

/// `SO_PASSPIDFD` and `SCM_PIDFD` (asm-generic, kernel 6.5 and later); the
/// libc crate does not name them yet.
const SO_PASSPIDFD: libc::c_int = 76;
const SCM_PIDFD: libc::c_int = 4;

fn set_flag(fd: RawFd, opt: libc::c_int) -> io::Result<()> {
    let one: libc::c_int = 1;
    // SAFETY: `one` is a valid c_int for the call's duration.
    let rc = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            opt,
            (&one as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Connects to the Unix socket at `path` with `SO_PASSCRED` (and
/// `SO_PASSPIDFD` where the kernel has it) set before the connection
/// exists, so every byte the server end sends carries the credentials of
/// the process that sent it, filled in by the kernel ([`check_sender`]).
///
/// The client side of a Unix socket cannot trust `SO_PEERCRED`: the kernel
/// copies it from the listening socket as it was at `listen()` time, and
/// under socket activation systemd called `listen()`, not the daemon.
pub fn connect_for_sender_check(path: &Path) -> io::Result<UnixStream> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: sockaddr_un is plain data; all zeroes is valid.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.is_empty() || bytes.len() >= addr.sun_path.len() || bytes.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a usable socket path: {}", path.display()),
        ));
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (i, b) in bytes.iter().enumerate() {
        addr.sun_path[i] = *b as libc::c_char;
    }
    // SAFETY: plain socket call; the descriptor is owned right after.
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a fresh descriptor nothing else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    set_flag(fd.as_raw_fd(), libc::SO_PASSCRED)?;
    if let Err(e) = set_flag(fd.as_raw_fd(), SO_PASSPIDFD)
        && !matches!(
            e.raw_os_error(),
            Some(libc::ENOPROTOOPT) | Some(libc::EINVAL)
        )
    {
        return Err(e);
    }
    let len = (std::mem::size_of::<libc::sa_family_t>() + bytes.len() + 1) as libc::socklen_t;
    loop {
        // SAFETY: `addr` is a valid sockaddr_un of at least `len` bytes.
        let rc = unsafe {
            libc::connect(
                fd.as_raw_fd(),
                (&addr as *const libc::sockaddr_un).cast(),
                len,
            )
        };
        if rc == 0 {
            break;
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
    Ok(UnixStream::from(fd))
}

/// uid, pid, running executable and liveness of the process that sent the
/// next unread bytes on `fd`, from the credentials the kernel attached to
/// them (`SCM_CREDENTIALS`, and `SCM_PIDFD` where the kernel has it). The
/// bytes are peeked, not consumed. Waits for data as a read would (the
/// socket's read timeout applies); the end of the stream is
/// `UnexpectedEof`. `fd` must come from [`connect_for_sender_check`].
pub fn sender_info(fd: RawFd) -> io::Result<PeerInfo> {
    let mut byte = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: byte.len(),
    };
    // Room for one ucred and one int, each with its header (8-byte aligned).
    let mut control = [0u64; 16];
    // SAFETY: msghdr is plain data; all zeroes is valid.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = std::mem::size_of_val(&control) as _;
    let n = loop {
        // SAFETY: `msg` points at live buffers of the sizes it states.
        let n = unsafe { libc::recvmsg(fd, &mut msg, libc::MSG_PEEK | libc::MSG_CMSG_CLOEXEC) };
        if n >= 0 {
            break n;
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    };
    let mut cred: Option<libc::ucred> = None;
    let mut pidfd: Option<OwnedFd> = None;
    // SAFETY: the CMSG macros walk the control buffer the kernel filled,
    // within `msg_controllen`; each payload is read unaligned, and every
    // descriptor in it is owned once and closed when dropped.
    unsafe {
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while !c.is_null() {
            let h = &*c;
            let data = libc::CMSG_DATA(c);
            if h.cmsg_level == libc::SOL_SOCKET && h.cmsg_type == libc::SCM_CREDENTIALS {
                cred = Some(std::ptr::read_unaligned(data.cast::<libc::ucred>()));
            } else if h.cmsg_level == libc::SOL_SOCKET
                && (h.cmsg_type == SCM_PIDFD || h.cmsg_type == libc::SCM_RIGHTS)
            {
                let ints = data.cast::<libc::c_int>();
                let count = (h.cmsg_len as usize).saturating_sub(data as usize - c as usize)
                    / std::mem::size_of::<libc::c_int>();
                for i in 0..count {
                    let raw = std::ptr::read_unaligned(ints.add(i));
                    if raw < 0 {
                        continue;
                    }
                    let owned = OwnedFd::from_raw_fd(raw);
                    if h.cmsg_type == SCM_PIDFD && pidfd.is_none() {
                        pidfd = Some(owned);
                    }
                }
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
    }
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the other end closed the connection",
        ));
    }
    let Some(c) = cred else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the kernel attached no sender credentials",
        ));
    };
    let exe = if c.pid > 0 {
        ExeId::of(Path::new(&format!("/proc/{}/exe", c.pid))).ok()
    } else {
        // The sender is in another pid namespace: no pid to read.
        None
    };
    let liveness = match &pidfd {
        None => Liveness::Unchecked,
        Some(p) if pidfd_exited(p)? => Liveness::Gone,
        Some(_) => Liveness::Alive,
    };
    Ok(PeerInfo {
        uid: c.uid,
        pid: c.pid,
        exe,
        liveness,
    })
}

/// Checks the process that sent the next unread bytes on `fd` (see
/// [`sender_info`]) by the same rules as [`check_peer`]: the helper's
/// check of the daemon, right whoever called `listen()`.
pub fn check_sender(fd: RawFd, expected_identifier: &str) -> Result<PeerCheck, PeerError> {
    check_peer_info(&sender_info(fd)?, expected_identifier)
}

/// The uid alone of a connected socket's peer (`SO_PEERCRED`'s uid is
/// right on both sides: systemd's user manager runs as the user).
pub fn check_peer_uid(fd: RawFd) -> Result<(), PeerError> {
    let peer = peer_cred(fd)?;
    // SAFETY: getuid cannot fail.
    let own = unsafe { libc::getuid() };
    if peer != own {
        return Err(PeerError::WrongUser { peer, own });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::atomic::{AtomicU32, Ordering};

    fn scratch(name: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let base = std::env::var_os("FM_TEST_SCRATCH")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("fsk");
        let d = base.join(format!(
            "{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const PROD_HELPER: &str = "io.heretik.familiar-mac.helper";
    const PROD_APP: &str = "io.heretik.familiar-mac";

    #[test]
    fn a_socket_pair_names_this_process_and_its_executable() {
        let (a, _b) = UnixStream::pair().unwrap();
        let info = peer_info(a.as_raw_fd()).unwrap();
        // SAFETY: getuid cannot fail.
        assert_eq!(info.uid, unsafe { libc::getuid() });
        assert_eq!(info.pid, std::process::id() as i32);
        let me = ExeId::of(&std::env::current_exe().unwrap()).unwrap();
        assert_eq!(info.exe, Some(me));
        assert_ne!(info.liveness, Liveness::Gone);
        // A dev identifier: uid only. A forged uid: refused.
        assert_eq!(
            check_peer_info(&info, "io.heretik.familiar-mac.dev.helper").unwrap(),
            PeerCheck::UidOnly
        );
        let forged = PeerInfo {
            uid: info.uid + 1,
            ..info
        };
        assert!(matches!(
            check_peer_info(&forged, "io.heretik.familiar-mac.dev.helper"),
            Err(PeerError::WrongUser { .. })
        ));
    }

    #[test]
    fn the_installed_file_is_matched_by_inode_not_by_content() {
        let (a, _b) = UnixStream::pair().unwrap();
        let info = peer_info(a.as_raw_fd()).unwrap();
        let me = std::env::current_exe().unwrap();
        // A hard link to this test binary is the same file: admitted.
        let linked = scratch("linked");
        if std::fs::hard_link(&me, linked.join(HELPER_FILE)).is_ok() {
            let c = decide(&info, PROD_HELPER, info.uid, &linked).unwrap();
            assert!(matches!(c, PeerCheck::Installed { .. }), "{c:?}");
        }
        // A copy is another file: refused.
        let copied = scratch("copied");
        std::fs::copy(&me, copied.join(HELPER_FILE)).unwrap();
        let r = decide(&info, PROD_HELPER, info.uid, &copied);
        assert!(matches!(r, Err(PeerError::WrongExecutable { .. })), "{r:?}");
    }

    #[test]
    fn a_peer_that_exited_is_gone() {
        let dir = scratch("gone");
        let sock = dir.join("s.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let path = std::ffi::CString::new(sock.to_string_lossy().as_bytes()).unwrap();
        // SAFETY: the child only calls async-signal-safe functions (socket,
        // connect, _exit) on memory prepared before the fork.
        let child = unsafe { libc::fork() };
        assert!(child >= 0);
        if child == 0 {
            // SAFETY: as above; `addr` is plain data and `path` fits (checked
            // by the bind above, which has the same limit).
            unsafe {
                let s = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
                let mut addr: libc::sockaddr_un = std::mem::zeroed();
                addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
                for (i, b) in path.as_bytes().iter().enumerate() {
                    addr.sun_path[i] = *b as libc::c_char;
                }
                libc::connect(
                    s,
                    (&addr as *const libc::sockaddr_un).cast(),
                    std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
                );
                libc::_exit(0);
            }
        }
        let mut status = 0;
        // SAFETY: waiting for our own child.
        unsafe { libc::waitpid(child, &mut status, 0) };
        let (stream, _) = listener.accept().unwrap();
        let info = peer_info(stream.as_raw_fd()).unwrap();
        assert_eq!(info.pid, child);
        if info.liveness != Liveness::Unchecked {
            assert_eq!(info.liveness, Liveness::Gone);
            let r = decide(&info, PROD_HELPER, info.uid, &dir);
            assert!(matches!(r, Err(PeerError::PeerGone { .. })), "{r:?}");
        }
    }

    /// A listener another process `listen()`ed, as systemd does under
    /// socket activation: the client's `SO_PEERCRED` names that process
    /// (here a child that then became `sleep`), while the credentials the
    /// kernel attaches to what the accepting process sends name the sender.
    #[test]
    fn the_sender_is_named_even_when_another_process_listened() {
        use std::io::{BufRead, Write};
        let dir = scratch("activated");
        let sock = dir.join("s.sock");
        // SAFETY: plain socket calls on descriptors this test owns.
        let lfd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        assert!(lfd >= 0);
        let path = std::ffi::CString::new(sock.to_string_lossy().as_bytes()).unwrap();
        // SAFETY: sockaddr_un is plain data; the path fits (scratch paths are short).
        unsafe {
            let mut addr: libc::sockaddr_un = std::mem::zeroed();
            addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
            for (i, b) in path.as_bytes().iter().enumerate() {
                addr.sun_path[i] = *b as libc::c_char;
            }
            let rc = libc::bind(
                lfd,
                (&addr as *const libc::sockaddr_un).cast(),
                std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
            );
            assert_eq!(rc, 0, "{}", io::Error::last_os_error());
        }
        let sleep = ["/usr/bin/sleep", "/bin/sleep"]
            .into_iter()
            .find(|p| Path::new(p).exists())
            .expect("sleep");
        let prog = std::ffi::CString::new(sleep).unwrap();
        let arg1 = std::ffi::CString::new("30").unwrap();
        let argv = [prog.as_ptr(), arg1.as_ptr(), std::ptr::null()];
        let mut pipe = [0; 2];
        // SAFETY: a fresh pipe.
        assert_eq!(
            unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        // SAFETY: the child only calls async-signal-safe functions (listen,
        // write, execv, _exit) on memory prepared before the fork.
        let child = unsafe { libc::fork() };
        assert!(child >= 0);
        if child == 0 {
            // SAFETY: as above.
            unsafe {
                let ok = libc::listen(lfd, 8) == 0;
                libc::write(pipe[1], [u8::from(ok)].as_ptr().cast(), 1);
                libc::execv(prog.as_ptr(), argv.as_ptr());
                libc::_exit(1);
            }
        }
        // SAFETY: closing our copy of the write end, then one blocking read.
        let listened = unsafe {
            libc::close(pipe[1]);
            let mut b = [0u8; 1];
            libc::read(pipe[0], b.as_mut_ptr().cast(), 1);
            libc::close(pipe[0]);
            b[0] == 1
        };
        assert!(listened, "the child did not listen");
        // The child now runs `sleep`; wait for the exec to land.
        let sleep_id = ExeId::of(Path::new(sleep)).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while ExeId::of(Path::new(&format!("/proc/{child}/exe"))).ok() != Some(sleep_id) {
            assert!(
                std::time::Instant::now() < deadline,
                "the child did not exec"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let client = connect_for_sender_check(&sock).unwrap();
        // SAFETY: `lfd` listens (the child called listen on the shared socket).
        let afd = unsafe {
            libc::accept4(
                lfd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                libc::SOCK_CLOEXEC,
            )
        };
        assert!(afd >= 0, "{}", io::Error::last_os_error());
        // SAFETY: fresh descriptor, owned once.
        let mut server = UnixStream::from(unsafe { OwnedFd::from_raw_fd(afd) });

        // The old check: the client's peer is the process that listened.
        let listener_side = peer_info(client.as_raw_fd()).unwrap();
        assert_eq!(listener_side.pid, child);
        assert_eq!(listener_side.exe, Some(sleep_id));
        // The accepted side names the client correctly.
        assert_eq!(
            peer_info(server.as_raw_fd()).unwrap().pid,
            std::process::id() as i32
        );

        // An install folder whose daemon is this test binary (a hard link).
        let me = std::env::current_exe().unwrap();
        let install = scratch("activated-install");
        let linked = std::fs::hard_link(&me, install.join(APP_FILE)).is_ok();
        // SAFETY: getuid cannot fail.
        let uid = unsafe { libc::getuid() };
        if linked {
            let r = decide(&listener_side, PROD_APP, uid, &install);
            assert!(matches!(r, Err(PeerError::WrongExecutable { .. })), "{r:?}");
        }

        server.write_all(b"ack\n").unwrap();
        let sent = sender_info(client.as_raw_fd()).unwrap();
        assert_eq!(sent.pid, std::process::id() as i32, "{sent:?}");
        assert_eq!(sent.uid, uid);
        assert_eq!(sent.exe, Some(ExeId::of(&me).unwrap()));
        assert_ne!(sent.liveness, Liveness::Gone);
        if linked {
            let c = decide(&sent, PROD_APP, uid, &install).unwrap();
            assert!(matches!(c, PeerCheck::Installed { .. }), "{c:?}");
        }
        assert!(check_peer_uid(client.as_raw_fd()).is_ok());
        // The peek left the line in place.
        let mut line = String::new();
        std::io::BufReader::new(&client)
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line, "ack\n");

        // A server that closes without sending: the end of the stream.
        drop(server);
        let e = sender_info(client.as_raw_fd()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);

        // SAFETY: our own child and our own descriptor.
        unsafe {
            libc::kill(child, libc::SIGKILL);
            libc::waitpid(child, std::ptr::null_mut(), 0);
            libc::close(lfd);
        }
    }

    #[test]
    fn a_dev_test_binary_has_no_prod_identity() {
        assert_eq!(own_signing(), None);
        assert_eq!(static_identifier(&std::env::current_exe().unwrap()), None);
    }
}
