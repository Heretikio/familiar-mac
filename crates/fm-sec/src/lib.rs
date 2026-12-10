//! Who is on the other end of a Unix socket, and who are we (DESIGN 4.3,
//! LINUX-VIABILITY 4.6). One public surface, one module per system:
//!
//! - `macos`: `LOCAL_PEERCRED` and `LOCAL_PEERTOKEN`, then the peer's code
//!   signature against this process's own (Security framework).
//! - `linux`: `SO_PEERCRED` and `SO_PEERPIDFD`, then the peer's executable
//!   against the installed helper (package 3, LINUX-PACKAGES.md). Until that
//!   package lands it admits nobody it cannot check by uid.
//!
//! Callers (fm-core's server, the helper's link, fm-install) use the names
//! re-exported here and never name a module.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;
