//! `fm-atspi-record <app name, app id or pid> <out.json>`: records one app's
//! tree through the AT-SPI backend as a snapshot (`fm_ax_api::record`, the
//! format FakeAx loads), for the engine tests against Linux apps (package
//! 1; package 5 runs it in the test session on the test machine, where it finds the
//! accessibility bus through the session bus in its environment).
//!
//! Exit codes: 0 recorded, 1 no bus, no such app or the write failed, 2 bad
//! usage. Password fields never keep a value (the recorder drops it, and
//! the backend never reads one).

use std::process::ExitCode;
use std::sync::Arc;

use fm_atspi_live::{AllowAllActions, AtspiAx, AtspiPlatform, Conn, platform};
use fm_ax_api::Platform;
use fm_ax_api::record::{RecordLimits, record};
use fm_ax_api::snapshot::SnapshotApp;

const USAGE: &str = "usage: fm-atspi-record <app name, app id or pid> <out.json>";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 2 || args[0].starts_with('-') {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let (query, out) = (&args[0], &args[1]);
    let conn = match Conn::connect() {
        Ok(c) => Arc::new(c),
        Err(e) => {
            eprintln!("fm-atspi-record: cannot reach the accessibility bus: {e}");
            return ExitCode::from(1);
        }
    };
    let apps = AtspiPlatform::new(conn.clone()).running_apps();
    let Some(app) = platform::find_app(&apps, query) else {
        eprintln!("fm-atspi-record: no app {query:?} on the accessibility bus; running:");
        for a in &apps {
            eprintln!(
                "  {} {} {}",
                a.pid,
                a.name,
                a.app_id().unwrap_or("(no app id)")
            );
        }
        return ExitCode::from(1);
    };
    // Recording only reads; no action is ever sent.
    let ax = AtspiAx::new(conn, Arc::new(AllowAllActions));
    let snap_app = SnapshotApp {
        pid: app.pid,
        bundle_id: app.bundle_id.clone(),
        name: app.name.clone(),
    };
    let rec = match record(&ax, snap_app, RecordLimits::default()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("fm-atspi-record: cannot read {}: {e}", app.name);
            return ExitCode::from(1);
        }
    };
    if let Err(e) = std::fs::write(out, rec.snapshot.to_json_pretty() + "\n") {
        eprintln!("fm-atspi-record: cannot write {out}: {e}");
        return ExitCode::from(1);
    }
    let nodes = rec.snapshot.root.ids().len();
    eprintln!(
        "fm-atspi-record: {} (pid {}): {nodes} elements{} to {out}",
        app.name,
        app.pid,
        if rec.truncated {
            ", cut short by the limits"
        } else {
            ""
        }
    );
    ExitCode::SUCCESS
}
