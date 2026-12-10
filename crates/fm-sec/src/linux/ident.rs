//! The decisions of the Linux peer check, kept apart from the system calls
//! in `linux.rs` (LINUX-VIABILITY 4.6). Nothing here reads a socket, so the
//! same file is compiled into fm-linux's tests on the Mac (fm-sec builds this
//! module only on Linux) and every rule is tested on both systems.
//!
//! What stands in for a code signature on Linux is the install location:
//! a process whose executable is `familiar-desktop` or `familiar-desktop-app`
//! directly inside the install folder (`~/.local/lib/familiar`) is the
//! installed (prod) variant; anything else is a dev build. A prod process
//! admits a peer only when the peer's running executable is the same file
//! (device and inode) as the installed one, read while the kernel's pidfd
//! proves the pid was not reused. A dev build admits any peer of the same
//! user, as an unsigned Mac build does. It is not a wall (any process of the
//! user can run the installed helper); it keeps "which client" truthful.

use std::fmt;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use fm_proto::paths::Variant;

/// File name of the installed helper (`fm_proto::os::Os::Linux.helper()`).
pub const HELPER_FILE: &str = "familiar-desktop";
/// File name of the installed daemon (`Os::Linux.app_executable()`).
pub const APP_FILE: &str = "familiar-desktop-app";

/// Which file an executable is: its device and inode. A replaced or deleted
/// file gets a new inode, so a process still running an old copy no longer
/// matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExeId {
    pub dev: u64,
    pub ino: u64,
}

impl ExeId {
    /// The identity of the file at `path` (symbolic links followed, so
    /// `/proc/<pid>/exe` gives the running executable).
    pub fn of(path: &Path) -> io::Result<ExeId> {
        let m = std::fs::metadata(path)?;
        Ok(ExeId {
            dev: m.dev(),
            ino: m.ino(),
        })
    }
}

/// Whether the pid the kernel gave still names the process that connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    /// The peer's pidfd showed the process alive after its executable was
    /// read, so the read was of the process that connected.
    Alive,
    /// The pidfd showed the process gone: the pid may already name another
    /// process, so nothing read through it counts.
    Gone,
    /// The kernel has no `SO_PEERPIDFD` (before 6.5): the executable was
    /// read by pid alone.
    Unchecked,
}

/// What the kernel says about the peer of a connected socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerInfo {
    pub uid: u32,
    pub pid: i32,
    /// The peer's running executable, when `/proc/<pid>/exe` could be read.
    pub exe: Option<ExeId>,
    pub liveness: Liveness,
}

/// This process's identity. Linux builds are not signed: `identifier` is
/// the prod app or helper id when this process runs from the install
/// folder, and `leaf_cn` is always empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigningInfo {
    pub identifier: String,
    pub leaf_cn: String,
}

/// The identifier an executable at `exe` has: the prod helper id or the
/// prod app id when it is `familiar-desktop` or `familiar-desktop-app`
/// directly inside `install_dir`, else `None` (a dev build or another
/// program). `exe` is compared as given, so pass canonical paths
/// (`/proc/<pid>/exe` already is one).
pub fn identifier_in(install_dir: &Path, exe: &Path) -> Option<&'static str> {
    if exe.parent()? != install_dir {
        return None;
    }
    match exe.file_name()?.to_str()? {
        HELPER_FILE => Some(Variant::Prod.helper_id()),
        APP_FILE => Some(Variant::Prod.bundle_id()),
        _ => None,
    }
}

/// The installed file a peer with `expected_identifier` must run, or `None`
/// when that identifier belongs to a dev build (then the uid decides).
pub fn installed_file_for(expected_identifier: &str) -> Option<&'static str> {
    if expected_identifier == Variant::Prod.helper_id() {
        Some(HELPER_FILE)
    } else if expected_identifier == Variant::Prod.bundle_id() {
        Some(APP_FILE)
    } else {
        None
    }
}

/// `/proc/<pid>/exe` names a deleted file as `<path> (deleted)`.
pub fn strip_deleted(path: &str) -> &str {
    path.strip_suffix(" (deleted)").unwrap_or(path)
}

/// How a peer was admitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerCheck {
    /// The peer runs the installed executable `identifier` stands for.
    /// `pidfd` says whether a pidfd ruled out pid reuse.
    Installed { identifier: String, pidfd: bool },
    /// A dev build: checked by uid only.
    UidOnly,
}

impl PeerCheck {
    /// One line for logs and `status`.
    pub fn describe(&self) -> String {
        match self {
            PeerCheck::Installed {
                identifier,
                pidfd: true,
            } => format!("peer verified as the installed {identifier}"),
            PeerCheck::Installed {
                identifier,
                pidfd: false,
            } => format!(
                "peer verified as the installed {identifier} (by pid: this kernel has no SO_PEERPIDFD)"
            ),
            PeerCheck::UidOnly => {
                "the peer was checked by uid only (a dev build checks no executable)".to_string()
            }
        }
    }
}

/// Why a peer was refused.
#[derive(Debug)]
pub enum PeerError {
    Io(io::Error),
    /// A different user.
    WrongUser {
        peer: u32,
        own: u32,
    },
    /// The peer exited before its executable could be trusted (its pid may
    /// already name another process).
    PeerGone {
        pid: i32,
    },
    /// `/proc/<pid>/exe` could not be read.
    ExecutableUnreadable {
        pid: i32,
    },
    /// The installed executable the peer must match is missing.
    NotInstalled {
        path: PathBuf,
        error: String,
    },
    /// The peer runs some other file than the installed executable.
    WrongExecutable {
        expected: PathBuf,
    },
}

impl fmt::Display for PeerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PeerError::Io(e) => write!(f, "cannot read the peer's credentials: {e}"),
            PeerError::WrongUser { peer, own } => write!(f, "peer runs as uid {peer}, not {own}"),
            PeerError::PeerGone { pid } => {
                write!(f, "peer pid {pid} exited before it could be checked")
            }
            PeerError::ExecutableUnreadable { pid } => {
                write!(f, "cannot read the executable of peer pid {pid}")
            }
            PeerError::NotInstalled { path, error } => {
                write!(
                    f,
                    "the installed copy {} cannot be read ({error})",
                    path.display()
                )
            }
            PeerError::WrongExecutable { expected } => {
                write!(f, "peer is not the installed {}", expected.display())
            }
        }
    }
}

impl std::error::Error for PeerError {}

impl From<io::Error> for PeerError {
    fn from(e: io::Error) -> Self {
        PeerError::Io(e)
    }
}

/// The whole decision, on facts already read: the uid first, then (for a
/// prod identifier) the pidfd, then the executable against the installed
/// file in `install_dir`. A dev identifier stops after the uid.
pub fn decide(
    info: &PeerInfo,
    expected_identifier: &str,
    own_uid: u32,
    install_dir: &Path,
) -> Result<PeerCheck, PeerError> {
    if info.uid != own_uid {
        return Err(PeerError::WrongUser {
            peer: info.uid,
            own: own_uid,
        });
    }
    let Some(file) = installed_file_for(expected_identifier) else {
        return Ok(PeerCheck::UidOnly);
    };
    if info.liveness == Liveness::Gone {
        return Err(PeerError::PeerGone { pid: info.pid });
    }
    let path = install_dir.join(file);
    let want = ExeId::of(&path).map_err(|e| PeerError::NotInstalled {
        path: path.clone(),
        error: e.to_string(),
    })?;
    match info.exe {
        None => Err(PeerError::ExecutableUnreadable { pid: info.pid }),
        Some(id) if id != want => Err(PeerError::WrongExecutable { expected: path }),
        Some(_) => Ok(PeerCheck::Installed {
            identifier: expected_identifier.to_string(),
            pidfd: info.liveness == Liveness::Alive,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn scratch(name: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let base = std::env::var_os("FM_TEST_SCRATCH")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("fsl");
        let d = base.join(format!(
            "{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// An install folder holding both executables (small files stand in).
    fn install() -> PathBuf {
        let d = scratch("install");
        std::fs::write(d.join(HELPER_FILE), b"helper").unwrap();
        std::fs::write(d.join(APP_FILE), b"daemon").unwrap();
        d
    }

    fn peer(exe: Option<ExeId>, liveness: Liveness) -> PeerInfo {
        PeerInfo {
            uid: 501,
            pid: 4242,
            exe,
            liveness,
        }
    }

    const PROD_HELPER: &str = "io.heretik.familiar-mac.helper";
    const PROD_APP: &str = "io.heretik.familiar-mac";
    const DEV_HELPER: &str = "io.heretik.familiar-mac.dev.helper";

    #[test]
    fn the_install_location_decides_the_identifier() {
        let dir = Path::new("/home/u/.local/lib/familiar");
        assert_eq!(
            identifier_in(dir, &dir.join("familiar-desktop")),
            Some(PROD_HELPER)
        );
        assert_eq!(
            identifier_in(dir, &dir.join("familiar-desktop-app")),
            Some(PROD_APP)
        );
        // Another name in the folder, the same name elsewhere, or a subfolder.
        assert_eq!(identifier_in(dir, &dir.join("fm-livetest")), None);
        assert_eq!(
            identifier_in(
                dir,
                Path::new("/home/u/git/familiar-mac/target/debug/familiar-desktop")
            ),
            None
        );
        assert_eq!(
            identifier_in(dir, &dir.join("old").join("familiar-desktop")),
            None
        );
        assert_eq!(installed_file_for(PROD_HELPER), Some(HELPER_FILE));
        assert_eq!(installed_file_for(PROD_APP), Some(APP_FILE));
        assert_eq!(installed_file_for(DEV_HELPER), None);
        assert_eq!(installed_file_for("io.heretik.familiar-mac.dev"), None);
        assert_eq!(
            strip_deleted("/x/familiar-desktop (deleted)"),
            "/x/familiar-desktop"
        );
        assert_eq!(strip_deleted("/x/familiar-desktop"), "/x/familiar-desktop");
    }

    #[test]
    fn a_wrong_uid_is_refused_in_every_build() {
        let dir = install();
        let helper = ExeId::of(&dir.join(HELPER_FILE)).unwrap();
        for expected in [PROD_HELPER, DEV_HELPER] {
            let r = decide(&peer(Some(helper), Liveness::Alive), expected, 502, &dir);
            assert!(
                matches!(
                    r,
                    Err(PeerError::WrongUser {
                        peer: 501,
                        own: 502
                    })
                ),
                "{expected}: {r:?}"
            );
        }
    }

    #[test]
    fn the_installed_helper_is_admitted_and_another_file_is_not() {
        let dir = install();
        let helper = ExeId::of(&dir.join(HELPER_FILE)).unwrap();
        let app = ExeId::of(&dir.join(APP_FILE)).unwrap();
        assert_eq!(
            decide(&peer(Some(helper), Liveness::Alive), PROD_HELPER, 501, &dir).unwrap(),
            PeerCheck::Installed {
                identifier: PROD_HELPER.into(),
                pidfd: true
            }
        );
        // The daemon file where the helper is expected, and the reverse.
        let r = decide(&peer(Some(app), Liveness::Alive), PROD_HELPER, 501, &dir);
        assert!(matches!(r, Err(PeerError::WrongExecutable { .. })), "{r:?}");
        assert!(decide(&peer(Some(app), Liveness::Alive), PROD_APP, 501, &dir).is_ok());
        // A byte-for-byte copy elsewhere is another file.
        let other = scratch("copy");
        std::fs::copy(dir.join(HELPER_FILE), other.join(HELPER_FILE)).unwrap();
        let copy = ExeId::of(&other.join(HELPER_FILE)).unwrap();
        let r = decide(&peer(Some(copy), Liveness::Alive), PROD_HELPER, 501, &dir);
        let e = r.unwrap_err();
        assert!(matches!(e, PeerError::WrongExecutable { .. }));
        assert!(e.to_string().contains("not the installed"), "{e}");
        // An update replaces the file: a helper still running the old one is refused.
        std::fs::remove_file(dir.join(HELPER_FILE)).unwrap();
        std::fs::write(dir.join(HELPER_FILE), b"helper v2").unwrap();
        let r = decide(&peer(Some(helper), Liveness::Alive), PROD_HELPER, 501, &dir);
        assert!(matches!(r, Err(PeerError::WrongExecutable { .. })), "{r:?}");
    }

    #[test]
    fn a_gone_or_unreadable_peer_is_refused_and_a_missing_install_too() {
        let dir = install();
        let helper = ExeId::of(&dir.join(HELPER_FILE)).unwrap();
        // The pid may name another process now: even a matching file does not count.
        let r = decide(&peer(Some(helper), Liveness::Gone), PROD_HELPER, 501, &dir);
        assert!(matches!(r, Err(PeerError::PeerGone { pid: 4242 })), "{r:?}");
        let r = decide(&peer(None, Liveness::Alive), PROD_HELPER, 501, &dir);
        assert!(
            matches!(r, Err(PeerError::ExecutableUnreadable { pid: 4242 })),
            "{r:?}"
        );
        let empty = scratch("empty");
        let r = decide(
            &peer(Some(helper), Liveness::Alive),
            PROD_HELPER,
            501,
            &empty,
        );
        assert!(matches!(r, Err(PeerError::NotInstalled { .. })), "{r:?}");
        // Without SO_PEERPIDFD the executable alone decides, and says so.
        let ok = decide(
            &peer(Some(helper), Liveness::Unchecked),
            PROD_HELPER,
            501,
            &dir,
        )
        .unwrap();
        assert_eq!(
            ok,
            PeerCheck::Installed {
                identifier: PROD_HELPER.into(),
                pidfd: false
            }
        );
        assert!(ok.describe().contains("SO_PEERPIDFD"), "{}", ok.describe());
    }

    #[test]
    fn a_dev_build_checks_the_uid_only() {
        let dir = scratch("dev");
        // Nothing installed, nothing readable, even a gone peer: the uid decides.
        for p in [
            peer(None, Liveness::Gone),
            peer(None, Liveness::Unchecked),
            peer(Some(ExeId { dev: 1, ino: 2 }), Liveness::Alive),
        ] {
            let c = decide(&p, DEV_HELPER, 501, &dir).unwrap();
            assert_eq!(c, PeerCheck::UidOnly);
            assert!(c.describe().contains("uid only"));
        }
    }
}
