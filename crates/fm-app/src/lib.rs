//! Familiar for Mac, the menu bar app (DESIGN 2, 3, 4, 11, 12, 13, 19, 20.3).
//!
//! It holds the Accessibility grant, serves the `mac_*` tools to the signed
//! helper over a per-user Unix socket, keeps sessions and the audit, and
//! shows the menu bar item, onboarding and the settings confirmation. The
//! platform-neutral modules (server, sessions, dispatcher, audit, settings,
//! state and the rest) live in fm-core and are re-exported here under their
//! old paths; what stays in this crate is AppKit, AX and macOS only.
//!
//! macOS only: on any other system this crate is empty (LINUX-VIABILITY 4.5).
#![cfg(target_os = "macos")]

pub use fm_core::{
    applog, approvals, audit, bridge, chain, dispatcher, menu_model, redact, server, sessions,
    settings, settings_page, socket, state, status,
};

pub mod activity;
pub mod app;
pub mod backend;
pub mod first_grant;
pub mod hotkey;
pub mod onboarding;
pub mod prompter;
pub mod responsibility;
pub mod ui;
