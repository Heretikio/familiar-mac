//! Signals the daemon answers: SIGUSR1 switches pause (the Linux twin of
//! the menu bar's Pause and the stop key), SIGTERM and SIGINT stop it
//! (systemd's stop, Ctrl-C in a dev run), SIGHUP is ignored (the settings
//! file is watched anyway).
//!
//! A handler writes the signal number into a pipe and the main thread
//! reads it, so nothing but `write` runs in signal context and no signal
//! mask is changed (a blocked mask would be inherited by apps the daemon
//! starts).

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicI32, Ordering};

/// What a signal means to the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sig {
    TogglePause,
    Stop,
    Ignore,
}

/// The meaning of signal `n`.
pub fn classify(n: libc::c_int) -> Sig {
    match n {
        libc::SIGUSR1 => Sig::TogglePause,
        libc::SIGTERM | libc::SIGINT => Sig::Stop,
        _ => Sig::Ignore,
    }
}

/// The handled signals.
pub const HANDLED: &[libc::c_int] = &[libc::SIGUSR1, libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

/// The pipe's write end, for the handler.
static WRITE_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(n: libc::c_int) {
    let fd = WRITE_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        let b = n as u8;
        // SAFETY: write is async-signal-safe; one byte from the stack. A full
        // pipe (many signals unread) drops the byte, which is fine.
        unsafe { libc::write(fd, (&b as *const u8).cast(), 1) };
    }
}

/// The installed handlers and the read end of their pipe.
pub struct Signals {
    read: OwnedFd,
    _write: OwnedFd,
}

fn cloexec(fd: libc::c_int, nonblock: bool) -> io::Result<()> {
    // SAFETY: fcntl on a descriptor we just made.
    unsafe {
        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error());
        }
        if nonblock {
            let fl = libc::fcntl(fd, libc::F_GETFL);
            if fl < 0 || libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

impl Signals {
    /// Installs the handlers. One per process.
    pub fn install() -> io::Result<Signals> {
        let mut p = [0 as libc::c_int; 2];
        // SAFETY: two ints for pipe to fill.
        if unsafe { libc::pipe(p.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: pipe just returned these two descriptors, owned by nobody else.
        let (read, write) = unsafe { (OwnedFd::from_raw_fd(p[0]), OwnedFd::from_raw_fd(p[1])) };
        cloexec(p[0], false)?;
        // The handler must never block on a full pipe.
        cloexec(p[1], true)?;
        WRITE_FD.store(p[1], Ordering::SeqCst);
        for &sig in HANDLED {
            // SAFETY: sigaction is plain data; all zeroes is valid.
            let mut sa: libc::sigaction = unsafe { std::mem::zeroed() };
            sa.sa_sigaction = on_signal as *const () as libc::sighandler_t;
            sa.sa_flags = libc::SA_RESTART;
            // SAFETY: an empty mask for the handler, then installing it.
            unsafe {
                libc::sigemptyset(&mut sa.sa_mask);
                if libc::sigaction(sig, &sa, std::ptr::null_mut()) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        Ok(Signals {
            read,
            _write: write,
        })
    }

    /// Waits for the next signal and returns its number.
    pub fn next(&self) -> io::Result<libc::c_int> {
        loop {
            let mut b = 0u8;
            // SAFETY: one byte into a stack buffer from a descriptor we own.
            let n = unsafe { libc::read(self.read.as_raw_fd(), (&mut b as *mut u8).cast(), 1) };
            if n == 1 {
                return Ok(b as libc::c_int);
            }
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the signal pipe closed",
                ));
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_each_signal_means() {
        assert_eq!(classify(libc::SIGUSR1), Sig::TogglePause);
        assert_eq!(classify(libc::SIGTERM), Sig::Stop);
        assert_eq!(classify(libc::SIGINT), Sig::Stop);
        assert_eq!(classify(libc::SIGHUP), Sig::Ignore);
        assert_eq!(classify(libc::SIGUSR2), Sig::Ignore);
    }
}
