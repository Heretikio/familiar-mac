//! The live AX backend and platform on objc2 (DESIGN 19.5, 20.5): the only
//! crate that makes AX element calls.
//!
//! - [`LiveAx`] implements [`fm_ax_api::AxBackend`] on
//!   objc2-application-services. Every AX call needs the calling process's
//!   own Accessibility grant, so LiveAx runs only inside the app; no
//!   `cargo test` process uses it (DESIGN 19.8).
//! - [`LivePlatform`] implements [`fm_ax_api::Platform`] with NSWorkspace,
//!   `proc_pidinfo` and `CGWindowListCopyWindowInfo`, none of which needs a
//!   permission.
//! - [`record`] (now in fm-ax-api, re-exported here) walks any backend into
//!   a snapshot for `test-live --record`.
//!
//! macOS only: on any other system this crate is empty (LINUX-VIABILITY 4.5);
//! the Linux twin is fm-atspi-live.
#![cfg(target_os = "macos")]

mod ax;
mod capture;
mod cfname;
mod cgevent;
mod cgglobal;
mod cgmouse;
mod convert;
mod el;
mod observe;
mod platform;
pub use fm_ax_api::record;

pub use ax::{LiveAx, map_err, string_for_range};
pub use cfname::{CfName, NameCache};
pub use convert::{from_cf, to_cf};
pub use el::LiveEl;
pub use platform::{
    LivePlatform, cg_windows, cursor_location, find_app_by_name, process_start_time,
};

/// Compile-time proof that the live types implement the engine's traits
/// (DESIGN 20.5 done-when).
const _: () = {
    const fn backend<T: fm_ax_api::AxBackend<El = LiveEl>>() {}
    const fn platform<T: fm_ax_api::Platform>() {}
    backend::<LiveAx>();
    platform::<LivePlatform>();
};
