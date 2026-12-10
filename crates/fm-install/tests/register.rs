//! Claude Code and pi registration against a scratch HOME (DESIGN 5.2).

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use common::Rig;
use fm_install::fake::FakeRunner;
use fm_install::register;
use serde_json::{Value, json};

/// A `claude` stand-in that logs its arguments (NUL separated) and whether a
/// dated backup of ~/.claude.json existed when it ran.
fn recorder(rig: &Rig) -> (PathBuf, PathBuf) {
    let log = rig.root.join("claude-calls.log");
    let script = rig.root.join("bin").join("claude");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    let body = format!(
        "#!/bin/sh\n{{ printf 'CALL'; for a in \"$@\"; do printf '\\037%s' \"$a\"; done; printf '\\n'; if ls '{home}'/.claude.json.bak-* >/dev/null 2>&1; then echo BACKUP=yes; else echo BACKUP=no; fi; }} >> '{log}'\nexit 0\n",
        home = rig.home.display(),
        log = log.display()
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    (script, log)
}

/// Each call's argument list, and whether the backup existed then.
fn calls(log: &Path) -> Vec<(Vec<String>, bool)> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines
        .chunks(2)
        .map(|c| {
            let args = c[0]
                .strip_prefix("CALL")
                .unwrap()
                .split('\u{1f}')
                .skip(1)
                .map(str::to_string)
                .collect();
            (args, c[1] == "BACKUP=yes")
        })
        .collect()
}

fn rig_with_recorder(name: &str) -> (Rig, PathBuf) {
    let mut rig = Rig::new(name, FakeRunner::new().passthrough("claude"));
    let (script, log) = recorder(&rig);
    rig.claude = Some(script);
    rig.make_bundle(&rig.installed_app(), "installed");
    (rig, log)
}

#[test]
fn claude_gets_exactly_the_add_json_arguments_after_a_dated_backup() {
    let (rig, log) = rig_with_recorder("claude-add");
    rig.write(".claude.json", "{\"numStartups\": 3, \"mcpServers\": {}}\n");
    let helper = rig.installed_helper();
    register::register_claude(&rig.ctx(), &helper, false);

    let c = calls(&log);
    assert_eq!(c.len(), 1, "{c:?}");
    let want_json = format!(
        "{{\"type\":\"stdio\",\"command\":\"{}\",\"args\":[\"mcp\"],\"timeout\":190000}}",
        helper.display()
    );
    assert_eq!(
        c[0].0,
        vec![
            "mcp",
            "add-json",
            "--scope",
            "user",
            "familiar-mac",
            want_json.as_str()
        ]
    );
    assert!(c[0].1, "the backup must exist before claude runs");
    let parsed: Value = serde_json::from_str(&want_json).unwrap();
    assert_eq!(parsed["timeout"], 190000);

    let backups = rig.files_starting("", ".claude.json.bak-");
    assert_eq!(backups.len(), 1);
    let name = backups[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(name, ".claude.json.bak-2026-12-08T12-00-00Z");
    assert_eq!(
        std::fs::read_to_string(&backups[0]).unwrap(),
        "{\"numStartups\": 3, \"mcpServers\": {}}\n"
    );
    assert!(
        rig.text()
            .contains("fixed  Claude Code: registered \"familiar-mac\"")
    );
}

#[test]
fn claude_old_entry_is_removed_first_and_a_matching_one_is_left_alone() {
    let (rig, log) = rig_with_recorder("claude-replace");
    rig.write(
        ".claude.json",
        &json!({"mcpServers": {"familiar-mac": {"type":"stdio","command":"/old/familiar-mac","args":["mcp"]}}}).to_string(),
    );
    let helper = rig.installed_helper();
    register::register_claude(&rig.ctx(), &helper, false);
    let c = calls(&log);
    assert_eq!(c.len(), 2, "{c:?}");
    assert_eq!(
        c[0].0,
        vec!["mcp", "remove", "--scope", "user", "familiar-mac"]
    );
    assert!(c[0].1, "backed up before the remove");
    assert_eq!(c[1].0[1], "add-json");

    // A matching entry: no backup, no claude call.
    let (rig2, log2) = rig_with_recorder("claude-same");
    let helper2 = rig2.installed_helper();
    rig2.write(
        ".claude.json",
        &json!({"mcpServers": {"familiar-mac": {"type":"stdio","command": helper2.to_str().unwrap(),"args":["mcp"],"timeout":190000}}}).to_string(),
    );
    register::register_claude(&rig2.ctx(), &helper2, false);
    assert!(calls(&log2).is_empty());
    assert!(rig2.files_starting("", ".claude.json.bak-").is_empty());
    assert!(rig2.text().contains("(unchanged)"));
}

#[test]
fn pi_merge_keeps_other_servers_backs_up_and_is_stable() {
    let rig = Rig::new("pi-merge", FakeRunner::new());
    rig.make_bundle(&rig.installed_app(), "installed");
    let before = json!({
        "settings": {"toolPrefix": "short"},
        "mcpServers": {
            "familiar": {"command": "/usr/local/bin/node", "args": ["/x/mcp-server.js"], "timeout": 190, "exposure": "direct"},
            "other": {"command": "/bin/other", "args": []}
        }
    });
    rig.write(
        ".pi/agent/mcp.json",
        &serde_json::to_string_pretty(&before).unwrap(),
    );
    let helper = rig.installed_helper();

    register::register_pi(&rig.ctx(), &helper, false);
    let after: Value = serde_json::from_str(&rig.read(".pi/agent/mcp.json")).unwrap();
    assert_eq!(after["settings"], before["settings"]);
    assert_eq!(
        after["mcpServers"]["familiar"],
        before["mcpServers"]["familiar"]
    );
    assert_eq!(after["mcpServers"]["other"], before["mcpServers"]["other"]);
    let e = &after["mcpServers"]["familiar-mac"];
    assert_eq!(e["command"], helper.to_str().unwrap());
    assert_eq!(e["args"], json!(["mcp"]));
    assert_eq!(e["timeout"], 190);
    assert_eq!(e["exposure"], "direct");
    assert!(e["description"].as_str().unwrap().len() > 10);
    assert!(!e["description"].as_str().unwrap().contains('\n'));

    let backups = rig.files_starting(".pi/agent", "mcp.json.bak-");
    assert_eq!(backups.len(), 1);
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(&backups[0]).unwrap()).unwrap();
    assert_eq!(saved, before);
    let writes = rig.fs.writes();
    let copy_at = writes.iter().position(|w| w.starts_with("copy ")).unwrap();
    let write_at = writes.iter().position(|w| w.starts_with("write ")).unwrap();
    assert!(copy_at < write_at, "backup first: {writes:?}");

    // A second run changes nothing and makes no new backup.
    let n = rig.fs.writes().len();
    register::register_pi(&rig.ctx(), &helper, false);
    assert_eq!(rig.fs.writes().len(), n);
    assert!(rig.text().contains("(unchanged)"));
    assert_eq!(rig.files_starting(".pi/agent", "mcp.json.bak-").len(), 1);
}

#[test]
fn pi_is_skipped_without_its_folder() {
    let rig = Rig::new("pi-none", FakeRunner::new());
    register::register_pi(&rig.ctx(), &rig.installed_helper(), false);
    assert!(rig.text().contains("skip   pi: ~/.pi/agent does not exist"));
    assert!(rig.fs.writes().is_empty());
}

#[test]
fn a_dev_bundle_is_never_registered() {
    let (rig, log) = rig_with_recorder("dev-refused");
    rig.write(".pi/agent/mcp.json", "{}");
    let dev = rig
        .root
        .join("repo/target/bundle/dev/Familiar for Mac (dev).app");
    rig.make_bundle(&dev, "dev");
    let dev_helper = dev.join("Contents/Helpers/familiar-mac");
    let ctx = rig.ctx();
    assert!(register::refuse_dev(&ctx, &dev_helper).is_err());
    assert!(
        register::refuse_dev(&ctx, &rig.root.join("repo/target/release/familiar-mac")).is_err()
    );
    assert!(register::refuse_dev(&ctx, &rig.installed_helper()).is_ok());

    register::register_claude(&ctx, &dev_helper, false);
    register::register_pi(&ctx, &dev_helper, false);
    assert!(calls(&log).is_empty());
    assert!(rig.fs.writes().is_empty());
    let t = rig.text();
    assert!(
        t.contains("todo   Claude Code: refusing to register"),
        "{t}"
    );
    assert!(t.contains("todo   pi: refusing to register"), "{t}");
}
