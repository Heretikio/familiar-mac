//! Familiar for Linux, the daemon `familiar-desktop-app` (LINUX-VIABILITY
//! 4.2, DECISIONS 26): no window and no tray. It accepts the helper on the
//! socket systemd hands it (`familiar-desktop.socket`, `LISTEN_FDS`), or
//! binds the socket itself in dev; runs fm-core's server, sessions,
//! dispatcher and audit over the engine on fm-atspi-live; refuses by the
//! Linux table (`policy_linux`); says "needs attention" with a desktop
//! notification; and pauses on SIGUSR1 or `familiar-desktop pause` (the
//! person resumes with `familiar-desktop resume` from a terminal, or
//! SIGUSR1 again). `--fake-backend <snapshot.json>`
//! works in dev builds only, as on the Mac.
//!
//! The crate builds on every system, so its tests run on the Mac with the
//! fake backend. Three fm-core and fm-sec files that those crates compile
//! only on Linux are pure (no system call) and compiled here as well, so the
//! daemon uses the Linux refused table on every system and their tests run
//! on the Mac too. On Linux the daemon uses fm-core's own copies.

pub mod backend;
pub mod daemon;
pub mod listen;
pub mod options;
pub mod policy;
pub mod signals;
pub mod sink;

/// The Linux refused table and action-name rules.
#[cfg(target_os = "linux")]
pub use fm_core::policy_linux;
#[cfg(not(target_os = "linux"))]
#[path = "../../fm-core/src/policy_linux.rs"]
pub mod policy_linux;

/// Desktop notifications.
#[cfg(target_os = "linux")]
pub use fm_core::notify_linux;
#[cfg(not(target_os = "linux"))]
#[path = "../../fm-core/src/notify_linux.rs"]
pub mod notify_linux;

// Tests only, on systems where fm-core and fm-sec leave these files out:
// the `/proc` readers (against a fake tree) and the peer-check decisions.
#[cfg(all(test, not(target_os = "linux")))]
use fm_core::chain;
#[cfg(all(test, not(target_os = "linux")))]
#[allow(dead_code)]
#[path = "../../fm-core/src/proc_linux.rs"]
mod proc_linux;
#[cfg(all(test, not(target_os = "linux")))]
#[allow(dead_code)]
#[path = "../../fm-sec/src/linux/ident.rs"]
mod sec_ident;
#[cfg(all(test, not(target_os = "linux")))]
#[allow(dead_code)]
#[path = "../../fm-sec/src/linux/seal.rs"]
mod sec_seal;
