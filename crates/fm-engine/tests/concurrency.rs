//! Per-app workers (DESIGN 19.2): calls to one app are serialized, different
//! apps run in parallel, and a hung app gives `ax_timeout` at the deadline
//! while its worker finishes the stuck call. A gate in the backend holds one
//! AX call; the recorded order proves the rest. Channel waits only guard
//! against a hang: nothing sleeps.

mod common;

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use fm_engine::EngineConfig;
use fm_proto::errors::ErrorCode;
use serde_json::json;

const GUARD: Duration = Duration::from_secs(10);

struct Gate {
    log: Arc<Mutex<Vec<String>>>,
    /// Every AX call as (element, thread name).
    threads: Arc<Mutex<Vec<(u64, String)>>>,
    started: Receiver<u64>,
    release: Sender<()>,
}

/// Records every perform; the first perform on `gated` waits for a release.
fn gate(w: &Wrap, gated: u64) -> Gate {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (stx, srx) = mpsc::channel();
    let (rtx, rrx) = mpsc::channel::<()>();
    let rrx = Mutex::new(rrx);
    let l = log.clone();
    let threads = Arc::new(Mutex::new(Vec::new()));
    let th = threads.clone();
    let stx = Mutex::new(stx);
    w.before_each(move |op, el| {
        let name = std::thread::current().name().unwrap_or("").to_string();
        th.lock().unwrap().push((el.0, name));
        if op != "perform" {
            return;
        }
        l.lock().unwrap().push(format!("start {}", el.0));
        let _ = stx.lock().unwrap().send(el.0);
        if el.0 == gated {
            let _ = rrx.lock().unwrap().recv_timeout(GUARD);
        }
    });
    Gate {
        log,
        threads,
        started: srx,
        release: rtx,
    }
}

#[test]
fn one_app_is_serial_while_two_apps_run_in_parallel() {
    let h = H::new(&["textedit", "fixture_form"]);
    h.ax.with_tree(|t| t.remove(9));
    let w = Wrap::new(&h);
    let e = Arc::new(h.engine_over(w.clone(), H::config()));
    let (s1, s2, s3) = (ctx("s1"), ctx("s2"), ctx("s3"));
    let te = ok(e.as_ref(), &s1, "mac_read", json!({"app": "TextEdit"}));
    let te3 = ok(e.as_ref(), &s3, "mac_read", json!({"app": "TextEdit"}));
    let fx = ok(
        e.as_ref(),
        &s2,
        "mac_read",
        json!({"app": "Familiar Fixture"}),
    );
    let bold = ref_of(&te, "button \"Bold\"");
    let font = ref_of(&te3, "pop up button \"Font\"");
    let help = ref_of(&fx, "button \"Help\"");
    let g = gate(&w, 4);

    // A: TextEdit's Bold, held inside the app's worker.
    let ea = e.clone();
    let a = std::thread::spawn(move || ok(ea.as_ref(), &s1, "mac_press", json!({"ref": bold})));
    assert_eq!(g.started.recv_timeout(GUARD).unwrap(), 4);

    // C: another call to TextEdit queues behind A.
    let ec = e.clone();
    let c_done = Arc::new(Mutex::new(false));
    let cd = c_done.clone();
    let c = std::thread::spawn(move || {
        let t = ok(ec.as_ref(), &s3, "mac_press", json!({"ref": font}));
        *cd.lock().unwrap() = true;
        t
    });

    // B: the fixture runs to the end while TextEdit is held.
    let t = ok(e.as_ref(), &s2, "mac_press", json!({"ref": help}));
    assert!(t.starts_with("Pressed button \"Help\""), "{t}");
    assert_eq!(g.started.recv_timeout(GUARD).unwrap(), 1035);
    assert!(
        !*c_done.lock().unwrap(),
        "a second TextEdit call ran while the first was held"
    );
    assert!(!g.log.lock().unwrap().contains(&"start 5".to_string()));

    g.log.lock().unwrap().push("release 4".into());
    g.release.send(()).unwrap();
    let ta = a.join().unwrap();
    let tc = c.join().unwrap();
    assert!(ta.starts_with("Pressed button \"Bold\""), "{ta}");
    assert!(tc.starts_with("Pressed pop up button \"Font\""), "{tc}");
    assert_eq!(
        *g.log.lock().unwrap(),
        vec!["start 4", "start 1035", "release 4", "start 5"]
    );
    // Every AX call ran on its app's own worker thread: TextEdit's (ids
    // below 1000) on one thread, the fixture's on another.
    let threads = g.threads.lock().unwrap();
    assert!(!threads.is_empty());
    for (el, name) in threads.iter() {
        let want = if *el < 1000 {
            "fm-app-812"
        } else {
            "fm-app-700"
        };
        assert_eq!(name, want, "element {el}");
    }
}

#[test]
fn a_hung_app_gives_ax_timeout_at_the_deadline() {
    let h = H::new(&["textedit", "fixture_form"]);
    h.ax.with_tree(|t| t.remove(9));
    let w = Wrap::new(&h);
    let e = h.engine_over(
        w.clone(),
        EngineConfig {
            ax_deadline: Duration::from_millis(30),
            ..H::config()
        },
    );
    let c = ctx("s1");
    let te = ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    let bold = ref_of(&te, "button \"Bold\"");
    let g = gate(&w, 4);
    let t = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": bold}),
        ErrorCode::AxTimeout,
    );
    assert!(
        t.starts_with("Error [ax_timeout]: TextEdit did not answer within 0.03 s."),
        "{t}"
    );
    // Another app is not affected.
    ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    // The stuck call finishes in the background; then TextEdit answers again.
    g.release.send(()).unwrap();
    let mut done = false;
    for _ in 0..1000 {
        if h.ax.performs().contains(&(4, "AXPress".to_string())) {
            done = true;
            break;
        }
        std::thread::yield_now();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(done, "the held press never finished");
    ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
}

#[test]
fn the_messaging_timeout_is_set_process_wide_at_start() {
    let h = H::new(&["textedit", "fixture_form"]);
    let _e = h.engine();
    // Set once, before any call, for every app and every element.
    assert_eq!(h.ax.timeout(), Some(2.0));
}
