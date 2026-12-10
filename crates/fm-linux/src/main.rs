//! `familiar-desktop-app`: the Linux daemon (see the `fm_linux` library).

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    ExitCode::from(fm_linux::daemon::run(&args).clamp(0, 255) as u8)
}
