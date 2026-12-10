//! A connection whose bus went away is known as closed (`Conn::alive`), so
//! the daemon's lazy engine can build a new one; a live one is not.

mod act_fake;

use std::time::{Duration, Instant};

use act_fake::*;
use fm_ax_api::AxErr;

#[test]
fn a_bus_that_went_away_leaves_a_closed_connection() {
    let (m, ids) = form("GTK");
    let Fake {
        conn,
        server,
        session_server,
        ..
    } = serve(m, None);
    assert!(conn.alive(), "a live peer");
    assert!(!conn.is_closed());
    let ok: Result<String, AxErr> =
        conn.call(BUS, &path_of(ids.button), ACCESSIBLE, "GetRoleName", &());
    assert_eq!(ok.as_deref(), Ok("push button"));

    // The bus goes away (at-spi-bus-launcher exited or restarted).
    server.close().unwrap();
    drop(session_server);
    let start = Instant::now();
    let r: Result<String, AxErr> =
        conn.call(BUS, &path_of(ids.button), ACCESSIBLE, "GetRoleName", &());
    assert!(r.is_err(), "{r:?}");
    assert!(
        start.elapsed() < Duration::from_millis(1500),
        "a closed connection fails at once, not by timing out"
    );
    assert!(conn.is_closed(), "{r:?}");
    assert!(!conn.alive());
}
