//! Shared contract of Familiar for Mac: everything the helper, the app, the
//! MCP layer and the engine agree on. Pure Rust; the only system call is
//! `confstr` for the per-user temp folder on the Mac (see [`paths`]). What
//! differs by operating system is in [`os`] and [`paths`].
//!
//! The public signatures in this crate are the contract between the M1
//! packages (DESIGN 20). Change them only through the integrator.

pub mod activity_ui;
pub mod approval;
pub mod audit;
pub mod audit_view;
pub mod bridge;
pub mod browser;
pub mod errors;
pub mod first_grant;
pub mod handler;
pub mod ids;
pub mod jsonrpc;
pub mod os;
pub mod paths;
pub mod policy;
pub mod results;
pub mod text;
pub mod tools;
pub mod ui;
pub mod wire;

/// Version of every crate in the workspace (from `[workspace.package]`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Git commit the binaries were built from, when bundle.sh exported it.
pub const GIT_COMMIT: Option<&str> = option_env!("FM_GIT_COMMIT");
