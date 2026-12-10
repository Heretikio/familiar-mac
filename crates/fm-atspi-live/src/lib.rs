//! The AT-SPI backend and platform (LINUX-VIABILITY 4.2, 4.3): the Linux twin
//! of fm-ax-live, and the only crate that talks to the accessibility bus.
//!
//! The engine keeps the AX vocabulary as its internal language; this crate
//! translates AT-SPI into it (roles, states, attributes, actions) so the
//! engine runs unchanged. Coordinates are window-relative
//! ([`fm_ax_api::CoordSpace::WindowRelative`]): Wayland gives every window the
//! origin (0, 0).
//!
//! # Who owns which file (LINUX-PACKAGES.md)
//!
//! | File | Owner |
//! |---|---|
//! | `lib.rs`, `el.rs`, `backend.rs`, `menus.rs` | scaffold (integrator only) |
//! | `conn.rs`, `tree.rs`, `roles.rs`, `states.rs`, `platform.rs`, `ident.rs`, `bin/fm-atspi-record.rs`, `tests/read_*.rs` | package 1 (reading) |
//! | `act.rs`, `text.rs`, `value.rs`, `select.rs`, `hit.rs`, `events.rs`, `enable.rs`, `gtk_actions.rs`, `open.rs`, `tests/act_*.rs` | package 2 (acting and events) |
//!
//! `backend.rs` holds the one `impl AxBackend` and the one `impl Platform`
//! and only forwards to the package modules, so the two packages never edit
//! the same file. The forwarding signatures are the interface between them;
//! a change goes through the integrator.
//!
//! The crate builds on every system (zbus is pure Rust), so its unit tests
//! run on the Mac; what needs a live accessibility bus only runs on Linux.

mod backend;
pub mod conn;
mod el;

// Package 1: reading.
pub mod ident;
pub mod platform;
pub mod roles;
pub mod states;
pub mod tree;

// Package 2: acting and events.
pub mod act;
pub mod enable;
pub mod events;
pub mod gtk_actions;
pub mod hit;
pub mod open;
pub mod select;
pub mod text;
pub mod value;

// Integrator: app actions as the menu, window actions as title bar buttons.
pub mod menus;

pub use backend::{ActionPolicy, AllowAllActions, AtspiAx, AtspiPlatform};
pub use conn::Conn;
pub use el::El;

/// Compile-time proof that the backend types implement the engine's traits.
const _: () = {
    const fn backend<T: fm_ax_api::AxBackend<El = El>>() {}
    const fn platform<T: fm_ax_api::Platform>() {}
    backend::<AtspiAx>();
    platform::<AtspiPlatform>();
};
