//! `familiar-mac-app`: the menu bar app's executable (see the `fm_app` library).

use std::process::ExitCode;

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    if let Some(salt) = option_env!("FM_BUILD_SALT") {
        // Set by scripts/check-dr.sh so two builds differ in code, not in DR.
        std::hint::black_box(salt);
    }
    ExitCode::from(fm_app::app::run().clamp(0, 255) as u8)
}

/// The menu bar app is macOS only; the Linux daemon is `familiar-desktop-app`
/// (crate fm-linux).
#[cfg(not(target_os = "macos"))]
fn main() -> ExitCode {
    eprintln!("familiar-mac-app runs on macOS only; on Linux run familiar-desktop-app");
    ExitCode::from(1)
}
