//! `familiar-mac quit` (`familiar-desktop quit` on Linux): asks the app to
//! finish its in-flight calls and quit (`familiar/quit`), then waits up to
//! 10 s for it to go. Never starts it.
//!
//! On Linux the installed daemon is socket-activated: a connection after the
//! quit would start it again, so the wait does not probe the socket there.
//! It stops the socket and service units instead (the helper's link starts
//! the socket unit again on the next connection).
//!
//! Exit codes: 0 when the app quit or was not running; 3 when it still
//! answers after the drain; 1 when the helper could not talk to it (so it may
//! still be running). setup and update replace the bundle only after a 0.

use std::time::{Duration, Instant};

use fm_proto::os::{HELPER, PRODUCT};
use fm_proto::wire::HelloKind;
use serde_json::json;

use crate::cli::{CliSession, RequestError};
use crate::link::{self, LinkError};

const DRAIN: Duration = Duration::from_secs(10);

/// The app still answers on its socket after the drain.
pub const EXIT_STILL_RUNNING: i32 = 3;

pub fn run(args: &[String]) -> i32 {
    if !args.is_empty() {
        eprintln!("usage: {HELPER} quit");
        return 2;
    }
    let mut s = match CliSession::open(false) {
        Ok(s) => s,
        Err(b) => {
            let (target, e) = *b;
            if let LinkError::NotRunning { .. } = e {
                println!("{PRODUCT} is not running.");
                return 0;
            }
            eprintln!("{}", crate::cli::link_error_text(&target, &e, false));
            return 1;
        }
    };
    let start = Instant::now();
    match s.request("familiar/quit", json!({})) {
        Ok(_) | Err(RequestError::Dropped) => {}
        Err(e) => {
            eprintln!("{}", e.render());
            return 1;
        }
    }
    s.wait_for_close(DRAIN);
    #[cfg(target_os = "linux")]
    if let Some(code) = stop_units(&s.target) {
        return code;
    }
    // Gone means nothing answers on the socket any more.
    let hello = link::hello(HelloKind::Cli, json!({}));
    loop {
        if let Err(LinkError::NotRunning { .. }) = link::connect_once(&s.target, &hello) {
            println!("{PRODUCT} quit.");
            return 0;
        }
        if start.elapsed() >= DRAIN {
            eprintln!("{PRODUCT} did not quit within 10 s and is still running.");
            return EXIT_STILL_RUNNING;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The installed daemon under systemd: stop its socket and service units, so
/// the quit is not undone by the next connection. `None` for a dev daemon
/// (it bound its own socket and the usual wait applies).
#[cfg(target_os = "linux")]
fn stop_units(target: &crate::link::Target) -> Option<i32> {
    use fm_proto::paths::Env;
    use std::process::{Command, Stdio};
    let env = Env::from_process();
    let args =
        crate::link_linux::stop_args(target, crate::link_linux::socket_unit_path(&env).exists())?;
    let ok = ["/usr/bin/systemctl", "/bin/systemctl"]
        .iter()
        .find(|p| std::path::Path::new(p).exists())
        .and_then(|sc| {
            Command::new(sc)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .ok()
        })
        .is_some_and(|s| s.success());
    if ok {
        println!("{PRODUCT} quit.");
        Some(0)
    } else {
        eprintln!(
            "{PRODUCT}: systemctl {} failed; the daemon may still be running.",
            args.join(" ")
        );
        Some(1)
    }
}
