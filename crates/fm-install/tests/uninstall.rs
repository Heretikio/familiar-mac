//! uninstall against a scratch HOME (DESIGN 14.5).

mod common;

use std::path::PathBuf;

use common::Rig;
use fm_install::fake::FakeRunner;
use fm_install::sys::Output;
use fm_install::{Opts, uninstall};
use serde_json::{Value, json};

fn rig(name: &str) -> Rig {
    let mut rig = Rig::new(
        name,
        FakeRunner::new()
            .on("familiar-mac quit", Output::ok_with(""))
            .on("claude mcp remove", Output::ok_with("")),
    );
    rig.claude = Some(PathBuf::from("/fake/bin/claude"));
    rig.make_bundle(&rig.installed_app(), "installed");
    let helper = rig.installed_helper();
    rig.write(".config/familiar/mac/settings.json", "{}");
    rig.write(".config/familiar/mac/build.json", "{}");
    rig.write(".config/familiar/audits/s1a2b/mac-actions.jsonl", "{}\n");
    rig.write(".config/familiar/audits/s1a2b/mac-session.json", "{}");
    rig.write(
        ".config/familiar/audits/s1a2b/audit.json",
        "{\"browser\":true}",
    );
    rig.write(
        ".claude.json",
        &json!({"mcpServers": {"familiar-mac": {"type":"stdio","command": helper.to_str().unwrap(),"args":["mcp"],"timeout":190000}}}).to_string(),
    );
    rig.write(
        ".pi/agent/mcp.json",
        &json!({"mcpServers": {
            "familiar-mac": {"command": helper.to_str().unwrap(), "args": ["mcp"], "timeout": 190, "exposure": "direct"},
            "familiar": {"command": "/usr/local/bin/node", "args": ["/x/mcp-server.js"]}
        }})
        .to_string(),
    );
    rig
}

fn yes() -> Opts {
    Opts {
        yes: true,
        ..Opts::default()
    }
}

#[test]
fn uninstall_removes_entries_moves_bundle_and_settings_and_keeps_audits() {
    let rig = rig("uninstall");
    let code = uninstall::run(&rig.ctx(), &yes());
    let t = rig.text();
    assert_eq!(code, 0, "{t}");

    assert!(rig.runner.ran("familiar-mac quit"));
    assert!(
        rig.runner
            .ran("claude mcp remove --scope user familiar-mac")
    );
    assert_eq!(rig.files_starting("", ".claude.json.bak-").len(), 1);
    let pi: Value = serde_json::from_str(&rig.read(".pi/agent/mcp.json")).unwrap();
    assert!(pi["mcpServers"].get("familiar-mac").is_none());
    assert!(
        pi["mcpServers"].get("familiar").is_some(),
        "other entries stay"
    );
    assert_eq!(rig.files_starting(".pi/agent", "mcp.json.bak-").len(), 1);

    let trashed = rig.trash.items();
    assert!(trashed.contains(&rig.installed_app()), "{trashed:?}");
    assert!(
        trashed.contains(&rig.home.join(".config/familiar/mac")),
        "{trashed:?}"
    );
    assert!(!rig.installed_app().exists());
    assert!(
        rig.home
            .join(".config/familiar/audits/s1a2b/mac-actions.jsonl")
            .exists()
    );

    assert!(
        t.contains("tccutil reset Accessibility io.heretik.familiar-mac"),
        "{t}"
    );
    assert!(
        t.contains("tccutil reset ScreenCapture io.heretik.familiar-mac"),
        "{t}"
    );
}

#[test]
fn purge_moves_only_the_mac_audit_files() {
    let rig = rig("uninstall-purge");
    let o = Opts {
        purge: true,
        ..yes()
    };
    uninstall::run(&rig.ctx(), &o);
    let session = rig.home.join(".config/familiar/audits/s1a2b");
    assert!(!session.join("mac-actions.jsonl").exists());
    assert!(!session.join("mac-session.json").exists());
    assert!(
        session.join("audit.json").exists(),
        "the browser's file stays"
    );
    assert!(
        rig.trash
            .items()
            .contains(&session.join("mac-actions.jsonl"))
    );
}

#[test]
fn uninstall_dry_run_writes_nothing() {
    let rig = rig("uninstall-dry");
    let o = Opts {
        dry_run: true,
        ..Opts::default()
    };
    assert_eq!(uninstall::run(&rig.ctx(), &o), 0);
    assert!(rig.fs.writes().is_empty());
    assert!(rig.trash.items().is_empty());
    assert!(rig.runner.calls().is_empty());
    assert!(rig.text().contains("would move"));
}
