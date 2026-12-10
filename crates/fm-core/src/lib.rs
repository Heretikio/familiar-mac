//! The platform-neutral half of the app (LINUX-VIABILITY 4.1, 4.2): the
//! socket server with its peer checks, sessions, the dispatcher and batches,
//! the audit, redaction, settings, shared state and the menu model. These
//! files moved here unchanged from fm-app (the Linux scaffold); fm-app
//! re-exports them under their old paths, so `fm_app::state` and the rest
//! still resolve. Nothing here links AppKit, AX or D-Bus.
//!
//! Per-OS parts: `chain` walks the parent chain with `proc_pidinfo` on the
//! Mac and with `/proc` on Linux ([`proc_linux`], package 3). The Linux
//! refused table and desktop notifications live in `policy_linux` and
//! `notify_linux` (package 3, LINUX-PACKAGES.md).

pub mod applog;
pub mod approvals;
pub mod audit;
mod batch;
pub mod bridge;
mod browser_calls;
pub mod chain;
pub mod dispatcher;
mod gate;
pub mod menu_model;
pub mod redact;
pub mod server;
pub mod sessions;
pub mod settings;
pub mod settings_page;
pub mod socket;
pub mod state;
pub mod status;

#[cfg(target_os = "linux")]
pub mod notify_linux;
#[cfg(target_os = "linux")]
pub mod policy_linux;
#[cfg(target_os = "linux")]
pub mod proc_linux;

#[cfg(test)]
pub(crate) mod testutil;
