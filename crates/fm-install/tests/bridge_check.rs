//! Doctor's bridge_path check (M5): the app and the browser's native host
//! must agree on the bridge socket. Built from the app's status alone; the
//! test never connects to any bridge.

mod common;

use common::Rig;
use fm_install::appstatus::AppStatus;
use fm_install::bridgecheck::{bridge_check, host_env};
use fm_install::fake::FakeRunner;
use serde_json::json;

fn status(bridge: Option<serde_json::Value>) -> Result<AppStatus, String> {
    Ok(AppStatus {
        bridge,
        ..AppStatus::default()
    })
}

#[test]
fn agreement_and_disagreement() {
    let rig = Rig::new("bridge-check", FakeRunner::new());
    let ctx = rig.ctx();
    let host = host_env(&ctx)
        .host_path()
        .path
        .to_string_lossy()
        .into_owned();
    assert!(host.ends_with("/bridge.sock"), "{host}");
    assert!(
        host.starts_with(&rig.root.join("tmp").to_string_lossy().into_owned()),
        "{host}"
    );

    // The app answers at the host's address.
    let c = bridge_check(
        &ctx,
        &status(Some(json!({"path": host, "candidates": [{"path": host}]}))),
    );
    assert!(c.ok && !c.warn, "{c:?}");
    assert!(c.detail.contains("both use"), "{c:?}");

    // No browser now, but the app would look where the host listens.
    let c = bridge_check(
        &ctx,
        &status(Some(
            json!({"path": null, "candidates": [{"path": "/elsewhere/bridge.sock"}, {"path": host}]}),
        )),
    );
    assert!(c.ok, "{c:?}");
    assert!(
        c.detail
            .contains("no browser with the Familiar extension is running"),
        "{c:?}"
    );

    // The app talks to another bridge than the host's.
    let c = bridge_check(
        &ctx,
        &status(Some(
            json!({"path": "/private/tmp/agent/familiar-501/bridge.sock", "candidates": [], "tmpdir": "/private/tmp/agent/"}),
        )),
    );
    assert!(!c.ok, "{c:?}");
    assert!(
        c.detail.contains("the app's TMPDIR is /private/tmp/agent/"),
        "{c:?}"
    );
    assert!(c.hint.unwrap().contains("\"pipe\""));

    // The app would never look at the host's address.
    let c = bridge_check(
        &ctx,
        &status(Some(
            json!({"path": null, "candidates": [{"path": "/x/bridge.sock"}]}),
        )),
    );
    assert!(!c.ok, "{c:?}");
    assert!(c.detail.contains("/x/bridge.sock"), "{c:?}");

    // The host's socket is there, but the app cannot connect.
    let sock = std::path::PathBuf::from(&host);
    std::fs::create_dir_all(sock.parent().unwrap()).unwrap();
    std::fs::write(&sock, "").unwrap();
    let c = bridge_check(
        &ctx,
        &status(Some(json!({"path": null, "candidates": [{"path": host}]}))),
    );
    assert!(!c.ok, "{c:?}");
    assert!(c.detail.contains("cannot connect"), "{c:?}");

    // An older app, and an app that does not answer.
    let c = bridge_check(&ctx, &status(None));
    assert!(c.ok && c.warn, "{c:?}");
    let c = bridge_check(&ctx, &Err("down".into()));
    assert!(!c.ok, "{c:?}");
}

#[test]
fn the_config_pipe_moves_the_hosts_address() {
    let rig = Rig::new("bridge-config", FakeRunner::new());
    rig.write(
        ".config/familiar/config.json",
        r#"{"pipe": "/tmp/fm-test-custom.sock"}"#,
    );
    let ctx = rig.ctx();
    assert_eq!(
        host_env(&ctx).host_path().path,
        std::path::PathBuf::from("/tmp/fm-test-custom.sock")
    );
    let c = bridge_check(
        &ctx,
        &status(Some(
            json!({"path": null, "candidates": [{"path": "/tmp/fm-test-custom.sock"}]}),
        )),
    );
    assert!(c.ok, "{c:?}");
}
