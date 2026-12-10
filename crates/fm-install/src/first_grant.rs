//! Setup's half of the first-launch Accessibility prompt (DESIGN 14.2 step
//! 6, [`fm_proto::first_grant`]): right before it starts the app, setup run
//! by a person at a terminal writes the one-shot marker, so the app asks
//! macOS for the prompt and opens the Accessibility list itself. The person
//! then only switches Familiar for Mac on: no Grant click.
//!
//! A script or an agent (no terminal) never writes the marker; the Grant
//! button stays the way for them and for every later launch.

use std::io::Read;

use fm_proto::first_grant::{DONE_FILE, MARKER_FILE, Marker};
use fm_proto::paths::Variant;

use crate::ctx::Ctx;

/// What setup did before the launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Armed {
    /// The marker is written: the app asks at this start.
    Written { nonce: String },
    /// The app asked at start once before (its stamp is there): Grant stays.
    AskedBefore,
    /// No person at a terminal: no marker.
    NoTerminal,
    /// The marker could not be written: Grant stays.
    Failed(String),
}

impl Armed {
    /// Whether the app will ask by itself (if Accessibility is still off).
    pub fn asks(&self) -> bool {
        matches!(self, Armed::Written { .. })
    }
}

/// 16 random bytes as hex, from the system's random device. Falls back to
/// the time and process id (the nonce only matches log lines; it is no secret).
fn nonce() -> String {
    let mut b = [0u8; 16];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b));
    if read.is_err() {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mixed = t ^ (u128::from(std::process::id()) << 64);
        b = mixed.to_le_bytes();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Writes the marker when a person runs setup at a terminal and the app has
/// not asked at start before. Call right before [`crate::install::launch`].
pub fn arm(ctx: &Ctx) -> Armed {
    if !ctx.con.interactive() {
        return Armed::NoTerminal;
    }
    let dir = ctx.env.config_dir(Variant::Prod);
    if ctx.fs.exists(&dir.join(DONE_FILE)) {
        return Armed::AskedBefore;
    }
    let m = Marker {
        nonce: nonce(),
        written_at: ctx.clock.now(),
    };
    let path = dir.join(MARKER_FILE);
    let made = ctx
        .fs
        .create_dir_all(&dir)
        .and_then(|()| ctx.fs.write(&path, m.to_text().as_bytes()));
    match made {
        Ok(()) => Armed::Written { nonce: m.nonce },
        Err(e) => Armed::Failed(format!("writing {} failed: {e}", path.display())),
    }
}

/// The step setup prints while it waits for the switch.
pub fn wait_step(armed: &Armed) -> &'static str {
    if armed.asks() {
        "Familiar for Mac asks macOS now and opens Privacy & Security > Accessibility: switch Familiar for Mac on there (if neither shows, click Grant in the Familiar for Mac window)"
    } else {
        "in the Familiar for Mac window click Grant, then switch it on in System Settings"
    }
}
