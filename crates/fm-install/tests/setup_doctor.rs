//! setup (dry run and a full run on fakes), build.json, the DR guard through
//! setup, the grant wait, and doctor's M1 check list.

mod common;

use std::path::{Path, PathBuf};

use common::{DR_A, HASH, IDENTITY, NOW, Rig, one_identity};
use fm_install::buildinfo::{self, BuildInfo};
use fm_install::fake::{BufConsole, FakeRunner};
use fm_install::sys::{Cmd, Output};
use fm_install::{Opts, doctor, install, setup, time};
use serde_json::{Value, json};

const DR_B: &str = "designated => identifier \"io.heretik.familiar-mac\" and anchor apple generic and certificate leaf[subject.CN] = \"Apple Development: Sam Example (ZZZZ999999)\"";

fn status(accessibility: bool) -> Output {
    Output::ok_with(
        &json!({
            "version": "0.1.0", "commit": "abc1234", "variant": "prod",
            "grants": {"accessibility": accessibility, "screen_recording": false},
            "responsibility": {"ok": true, "method": "responsibility", "pid": 812, "responsible_pid": 812},
            "sessions": [], "launch_state": "ok", "stop_key_unavailable": false
        })
        .to_string(),
    )
}

fn lsdump(app: &Path) -> Output {
    Output::ok_with(&format!(
        "--------------------------------------------------------------------------------\nbundle id:                  Familiar for Mac (0x1)\npath:                       {} (0x9680)\nidentifier:                 io.heretik.familiar-mac\n--------------------------------------------------------------------------------\nbundle id:                  Familiar for Mac (0x2)\npath:                       /Users/x/.Trash/Familiar for Mac.app (0x9681)\nidentifier:                 io.heretik.familiar-mac\n",
        app.display()
    ))
}

/// Everything setup and doctor call, answered; `bundle.sh` makes a bundle
/// with the given DR in the checkout's target folder.
fn full_runner(home: PathBuf, dr: &'static str, statuses: Vec<Output>) -> FakeRunner {
    let app = home.join("Applications/Familiar for Mac.app");
    FakeRunner::new()
        .passthrough("ditto")
        .on("uname -m", Output::ok_with("arm64\n"))
        .on("sw_vers -productVersion", Output::ok_with("27.2\n"))
        .on(
            "cargo --version",
            Output::ok_with("cargo 1.99.1 (abc 2026-11-01)\n"),
        )
        .on(
            "xcode-select -p",
            Output::ok_with("/Library/Developer/CommandLineTools\n"),
        )
        .on("security find-identity", Output::ok_with(&one_identity()))
        .on(
            "security find-certificate",
            Output::ok_with("-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n"),
        )
        .on(
            "openssl x509",
            Output::ok_with("notAfter=Oct 25 12:00:00 2027 GMT\n"),
        )
        .on_fn("bundle.sh", move |c: &Cmd| {
            let repo = c.cwd.clone().unwrap();
            let out = repo.join("target/bundle/prod");
            let b = out.join("Familiar for Mac.app");
            std::fs::create_dir_all(b.join("Contents/Helpers")).unwrap();
            std::fs::write(b.join("Contents/Helpers/familiar-mac"), "#!/bin/sh\n").unwrap();
            std::fs::write(b.join("Contents/Info.plist"), "<plist/>").unwrap();
            std::fs::write(out.join("app.dr.txt"), format!("{dr}\n")).unwrap();
            std::fs::write(
                out.join("helper.dr.txt"),
                "designated => identifier \"io.heretik.familiar-mac.helper\"\n",
            )
            .unwrap();
            Output::ok_with("")
        })
        .on(
            "plutil -extract CFBundleShortVersionString",
            Output::ok_with("0.1.0\n"),
        )
        .on("plutil -extract FMGitCommit", Output::ok_with("abc1234\n"))
        .on(
            "git -C",
            Output::ok_with("abc1234def5678900000000000000000000000000\n"),
        )
        .on("codesign --verify", Output::ok_with(""))
        .on("codesign -d -r-", Output::ok_with(&format!("{dr}\n")))
        .on("lsregister -dump", lsdump(&app))
        .on("open -g -j -a", Output::ok_with(""))
        .on(
            "ps -axo",
            Output::ok_with(&format!(
                "  1 /sbin/launchd\n  812 {}/Contents/MacOS/familiar-mac-app\n",
                app.display()
            )),
        )
        .on("familiar-mac quit", Output::ok_with(""))
        .on_seq("familiar-mac status --json", statuses)
        .on(
            "familiar-mac call mac_context",
            Output::ok_with("Apps: Finder (frontmost), TextEdit\n"),
        )
        .on_fn("claude mcp add-json", |c: &Cmd| {
            // Like claude: write the user-scope entry into $HOME/.claude.json.
            let home = c.env.iter().find(|(k, _)| k == "HOME").unwrap().1.clone();
            let entry: Value = serde_json::from_str(&c.args[5]).unwrap();
            let file = Path::new(&home).join(".claude.json");
            std::fs::write(
                file,
                json!({"mcpServers": {"familiar-mac": entry}}).to_string(),
            )
            .unwrap();
            Output::ok_with("")
        })
        .on("claude mcp remove", Output::ok_with(""))
}

fn setup_rig(name: &str, dr: &'static str, statuses: Vec<Output>) -> Rig {
    let mut rig = Rig::new(name, FakeRunner::new());
    rig.runner = full_runner(rig.home.clone(), dr, statuses);
    rig.claude = Some(PathBuf::from("/fake/bin/claude"));
    rig.cargo = Some(PathBuf::from("/fake/bin/cargo"));
    std::fs::create_dir_all(rig.home.join(".pi/agent")).unwrap();
    std::fs::create_dir_all(rig.root.join("repo/scripts")).unwrap();
    rig
}

fn opts(rig: &Rig) -> Opts {
    Opts {
        repo: Some(rig.root.join("repo")),
        yes: true,
        ..Opts::default()
    }
}

#[test]
fn dry_run_prints_the_plan_and_writes_nothing() {
    let rig = setup_rig("setup-dry", DR_A, vec![status(true)]);
    let o = Opts {
        dry_run: true,
        yes: false,
        ..opts(&rig)
    };
    let code = setup::run(&rig.ctx(), &o);
    let t = rig.text();
    assert_eq!(code, 0, "{t}");
    assert!(t.contains("familiar-mac setup will:"), "{t}");
    assert!(t.contains("dry    a dry run"), "{t}");
    assert!(t.contains("signing identity: Apple Development: Sam Example (AAAA111111)"));
    assert!(t.contains("would register \"familiar-mac\""), "{t}");
    assert!(t.contains("pi: would add"), "{t}");
    assert!(
        t.contains("browser: Familiar"),
        "the browser offer, as a line only: {t}"
    );
    assert!(rig.fs.writes().is_empty(), "{:?}", rig.fs.writes());
    for forbidden in ["bundle.sh", "ditto", "claude", "open ", "familiar-mac"] {
        assert!(
            !rig.runner.ran(forbidden),
            "ran {forbidden}: {:?}",
            rig.runner.lines()
        );
    }
    assert!(!t.contains(HASH));
}

#[test]
fn without_yes_or_a_terminal_nothing_is_applied() {
    let rig = setup_rig("setup-noterm", DR_A, vec![status(true)]);
    let o = Opts {
        yes: false,
        ..opts(&rig)
    };
    assert_eq!(setup::run(&rig.ctx(), &o), fm_install::EXIT_NOT_APPLIED);
    assert!(rig.text().contains("--yes to apply"));
    assert!(rig.runner.calls().is_empty());
    assert!(rig.fs.writes().is_empty());

    // A person at a terminal who says no.
    let mut rig2 = setup_rig("setup-no", DR_A, vec![status(true)]);
    rig2.con = BufConsole::answering(false);
    assert_eq!(setup::run(&rig2.ctx(), &o), fm_install::EXIT_NOT_APPLIED);
    assert_eq!(rig2.con.asked(), vec!["Go ahead? [Y/n] "]);
    assert!(rig2.fs.writes().is_empty());
}

#[test]
fn full_setup_installs_records_registers_waits_and_checks() {
    let mut rig = setup_rig(
        "setup-full",
        DR_A,
        vec![status(false), status(false), status(true)],
    );
    // A person at a terminal (with --yes, so the only waiting is for the grant).
    rig.con = BufConsole::answering(true);
    let code = setup::run(&rig.ctx(), &opts(&rig));
    let t = rig.text();
    assert_eq!(code, 0, "{t}");
    assert!(
        rig.installed_app()
            .join("Contents/Helpers/familiar-mac")
            .exists()
    );

    let info: BuildInfo =
        serde_json::from_str(&rig.read(".config/familiar/mac/build.json")).unwrap();
    assert_eq!(info.identity, IDENTITY);
    assert_eq!(info.cert_expiry.as_deref(), Some("2027-10-25"));
    assert_eq!(info.dr, fm_install::dr::normalize(DR_A));
    assert_eq!(info.checkout, rig.root.join("repo").display().to_string());
    assert_eq!(
        (info.version.as_str(), info.commit.as_str()),
        ("0.1.0", "abc1234")
    );

    let add = rig
        .runner
        .calls()
        .into_iter()
        .find(|c| c.line().starts_with("claude mcp add-json"))
        .unwrap();
    assert!(add.args[5].contains(rig.installed_helper().to_str().unwrap()));
    let pi: Value = serde_json::from_str(&rig.read(".pi/agent/mcp.json")).unwrap();
    assert_eq!(pi["mcpServers"]["familiar-mac"]["timeout"], 190);

    assert!(
        rig.runner
            .ran(&format!("open -g -j -a {}", rig.installed_app().display()))
    );
    assert!(
        t.contains("waiting up to 5 minutes for Accessibility"),
        "{t}"
    );
    assert!(t.contains("ok     Accessibility: on"), "{t}");
    assert!(t.contains("next   In Claude Code, ask: use familiar-mac to list my open apps"));
    assert!(t.contains("next   browser:"), "{t}");
    assert!(rig.con.asked().is_empty(), "--yes: no question");
    assert!(!t.contains(HASH));
}

#[test]
fn without_a_terminal_setup_does_not_wait_for_the_grant() {
    // Already on: one look, ok.
    let rig = setup_rig("setup-nowait-on", DR_A, vec![status(true)]);
    assert_eq!(setup::run(&rig.ctx(), &opts(&rig)), 0, "{}", rig.text());
    let t = rig.text();
    assert!(!t.contains("waiting up to"), "{t}");
    assert!(t.contains("ok     Accessibility: on"), "{t}");

    // Not on: the step, no five-minute wait.
    let rig2 = setup_rig("setup-nowait-off", DR_A, vec![status(false)]);
    setup::run(&rig2.ctx(), &opts(&rig2));
    let t2 = rig2.text();
    assert!(!t2.contains("waiting up to"), "{t2}");
    assert!(
        t2.contains(
            "todo   Accessibility is not on yet: in the Familiar for Mac window click Grant"
        ),
        "{t2}"
    );
    assert!(rig2.clock.slept().as_secs() < 60, "no long wait");
}

#[test]
fn a_changed_signature_is_asked_about_at_a_terminal() {
    let old = |rig: &Rig| BuildInfo {
        identity: IDENTITY.into(),
        dr: fm_install::dr::normalize(DR_A),
        checkout: rig.root.join("repo").display().to_string(),
        ..BuildInfo::default()
    };
    let mut rig = setup_rig("setup-regrant-ask", DR_B, vec![status(true)]);
    rig.con = BufConsole::answering(true);
    rig.make_bundle(&rig.installed_app(), "old");
    rig.write(".config/familiar/mac/build.json", &old(&rig).to_json());
    setup::run(&rig.ctx(), &opts(&rig));
    assert!(
        rig.con
            .asked()
            .iter()
            .any(|q| q.contains("Install it anyway and switch them on again afterwards?")),
        "{:?}",
        rig.con.asked()
    );
    assert!(
        !rig.installed_app().join("Contents/marker").exists(),
        "yes: installed, no second run with --accept-regrant"
    );
    assert!(
        rig.text().contains("switch these back on"),
        "{}",
        rig.text()
    );

    let mut rig2 = setup_rig("setup-regrant-no", DR_B, vec![status(true)]);
    rig2.con = BufConsole::answering(false);
    rig2.make_bundle(&rig2.installed_app(), "old");
    rig2.write(".config/familiar/mac/build.json", &old(&rig2).to_json());
    // --yes covers the plan; the person answers no to the signature question.
    setup::run(&rig2.ctx(), &opts(&rig2));
    assert_eq!(
        std::fs::read_to_string(rig2.installed_app().join("Contents/marker")).unwrap(),
        "old",
        "no: nothing replaced"
    );
}

#[test]
fn setup_with_a_changed_signature_is_refused_unless_accepted() {
    let rig = setup_rig("setup-regrant", DR_B, vec![status(true)]);
    rig.make_bundle(&rig.installed_app(), "old");
    let old = BuildInfo {
        identity: IDENTITY.into(),
        dr: fm_install::dr::normalize(DR_A),
        checkout: rig.root.join("repo").display().to_string(),
        ..BuildInfo::default()
    };
    rig.write(".config/familiar/mac/build.json", &old.to_json());

    assert_eq!(setup::run(&rig.ctx(), &opts(&rig)), 1);
    let t = rig.text();
    assert!(
        t.contains("not installed: the new build's signing requirement differs"),
        "{t}"
    );
    assert!(t.contains("Privacy & Security > Accessibility: Familiar for Mac"));
    assert_eq!(
        std::fs::read_to_string(rig.installed_app().join("Contents/marker")).unwrap(),
        "old"
    );

    let rig2 = setup_rig("setup-regrant-ok", DR_B, vec![status(true)]);
    rig2.make_bundle(&rig2.installed_app(), "old");
    rig2.write(".config/familiar/mac/build.json", &old.to_json());
    let o = Opts {
        accept_regrant: true,
        ..opts(&rig2)
    };
    setup::run(&rig2.ctx(), &o);
    let t2 = rig2.text();
    assert!(t2.contains("switch these back on"), "{t2}");
    assert!(
        !rig2.installed_app().join("Contents/marker").exists(),
        "replaced"
    );
    assert_eq!(rig2.trash.items().len(), 1, "old copy in the Trash");
    let info: BuildInfo =
        serde_json::from_str(&rig2.read(".config/familiar/mac/build.json")).unwrap();
    assert_eq!(info.dr, fm_install::dr::normalize(DR_B));
}

#[test]
fn build_json_round_trip() {
    let rig = Rig::new("buildjson", FakeRunner::new());
    let ctx = rig.ctx();
    let path = ctx.build_json();
    assert_eq!(buildinfo::read(&ctx, &path).unwrap(), None);
    let info = BuildInfo {
        identity: IDENTITY.into(),
        cert_expiry: Some("2027-10-25".into()),
        dr: fm_install::dr::normalize(DR_A),
        helper_dr: "identifier \"io.heretik.familiar-mac.helper\"".into(),
        checkout: "/Users/x/git/familiar-mac".into(),
        version: "0.1.0".into(),
        commit: "abc1234".into(),
        installed_at: time::iso(NOW),
    };
    buildinfo::write(&ctx, &path, &info).unwrap();
    assert_eq!(buildinfo::read(&ctx, &path).unwrap(), Some(info));
    let raw: Value = serde_json::from_str(&rig.read(".config/familiar/mac/build.json")).unwrap();
    // bundle.sh reads this key back with plutil.
    assert_eq!(raw["identity"], IDENTITY);
    assert!(!raw.to_string().contains(HASH));
}

#[test]
fn grant_wait_gives_up_after_the_limit() {
    let rig = setup_rig("wait-timeout", DR_A, vec![status(false)]);
    rig.make_bundle(&rig.installed_app(), "installed");
    assert!(!install::wait_for_accessibility(&rig.ctx(), 300));
    let t = rig.text();
    assert!(
        t.contains("still waiting for Accessibility (30 s of 300 s)"),
        "{t}"
    );
    assert!(t.contains("todo   Accessibility is not on yet"), "{t}");
    assert!(rig.clock.slept().as_secs() >= 298);
}

/// Files doctor reads, for an installed, registered app.
/// The status of an app that tries the bridge address the browser's host
/// would use (nothing listens there in a test).
fn status_with_bridge(rig: &Rig) -> Output {
    let ctx = rig.ctx();
    let host = fm_install::bridgecheck::host_env(&ctx).host_path();
    let mut v: Value = serde_json::from_str(&status(true).stdout).unwrap();
    v["bridge"] = json!({"path": null, "candidates": [{"path": host.path, "source": "user_temp", "present": false, "answers": false}], "tmpdir": null});
    Output::ok_with(&v.to_string())
}

fn doctor_rig(name: &str, expiry_days: u64) -> Rig {
    let mut rig = setup_rig(name, DR_A, vec![status(true)]);
    rig.runner = full_runner(rig.home.clone(), DR_A, vec![status_with_bridge(&rig)]);
    rig.make_bundle(&rig.installed_app(), "installed");
    let helper = rig.installed_helper();
    let info = BuildInfo {
        identity: IDENTITY.into(),
        cert_expiry: Some(time::date(NOW + expiry_days * 86_400)),
        dr: fm_install::dr::normalize(DR_A),
        checkout: rig.root.join("repo").display().to_string(),
        version: "0.1.0".into(),
        commit: "abc1234".into(),
        ..BuildInfo::default()
    };
    rig.write(".config/familiar/mac/build.json", &info.to_json());
    rig.write(
        ".claude.json",
        &json!({"mcpServers": {"familiar-mac": {"type":"stdio","command": helper.to_str().unwrap(),"args":["mcp"],"timeout":190000}}}).to_string(),
    );
    rig.write(
        ".pi/agent/mcp.json",
        &json!({"mcpServers": {"familiar-mac": {"command": helper.to_str().unwrap(),"args":["mcp"],"timeout":190,"exposure":"direct"}}}).to_string(),
    );
    rig
}

#[test]
fn doctor_fails_the_stop_key_when_a_second_copy_runs() {
    let mut rig = doctor_rig("doctor-two-copies", 61);
    let app = rig.installed_app();
    rig.runner = std::mem::take(&mut rig.runner).on(
        "ps -axo pid=,comm=",
        Output::ok_with(&format!(
            "  812 {}/Contents/MacOS/familiar-mac-app\n  913 /x/target/bundle/dev/Familiar for Mac (dev).app/Contents/MacOS/familiar-mac-app\n",
            app.display()
        )),
    );
    let code = doctor::run(&rig.ctx(), None, true);
    let out: Value = serde_json::from_str(&rig.text()).unwrap();
    let c = out["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "stop_key")
        .unwrap()
        .clone();
    assert_eq!(c["ok"], false, "{c}");
    assert!(
        c["detail"]
            .as_str()
            .unwrap()
            .starts_with("2 copies of Familiar for Mac are running"),
        "{c}"
    );
    assert_eq!(code, 1);
}

#[test]
fn doctor_json_lists_the_m1_checks_from_fakes() {
    let rig = doctor_rig("doctor-json", 61);
    let code = doctor::run(&rig.ctx(), None, true);
    let out: Value = serde_json::from_str(&rig.text()).unwrap();
    let names: Vec<&str> = out["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "installed",
            "version",
            "signature",
            "certificate",
            "launchservices",
            "app",
            "responsibility",
            "grants",
            "stop_key",
            "end_to_end",
            "bridge_path",
            "claude_code",
            "pi",
            "settings",
            "audit_folder",
            "dev_not_registered"
        ]
    );
    for c in out["checks"].as_array().unwrap() {
        assert_eq!(c["ok"], true, "{c}");
        assert!(c.get("warn").is_none(), "{c}");
        assert!(c.get("detail").is_some() && c.get("hint").is_some());
    }
    assert_eq!(out["ok"], true);
    assert_eq!(code, 0);
    assert!(rig.fs.writes().is_empty());
    assert!(!rig.runner.ran("claude"), "doctor never starts claude");
}

#[test]
fn doctor_warns_on_expiry_at_59_days_and_not_at_61() {
    let warned = doctor_rig("doctor-59", 59);
    doctor::run(&warned.ctx(), None, true);
    let out: Value = serde_json::from_str(&warned.text()).unwrap();
    let cert = out["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "certificate")
        .unwrap()
        .clone();
    assert_eq!(cert["ok"], true);
    assert_eq!(cert["warn"], true);
    assert!(cert["detail"].as_str().unwrap().contains("59 days"));

    let fine = doctor_rig("doctor-61", 61);
    doctor::run(&fine.ctx(), None, false);
    let t = fine.text();
    assert!(t.contains("ok     certificate: valid until"), "{t}");
    assert!(!t.contains("warn"), "{t}");
}

#[test]
fn doctor_flags_grants_dev_entries_and_stale_registrations() {
    let mut rig = doctor_rig("doctor-bad", 200);
    let app = rig.installed_app();
    rig.runner = full_runner(rig.home.clone(), DR_A, vec![status(false)])
        .on(
            "lsregister -dump",
            Output::ok_with(&format!(
                "{}--------\npath:  /Users/x/old/Familiar for Mac.app (0x1)\nidentifier: io.heretik.familiar-mac\n",
                lsdump(&app).stdout
            )),
        );
    rig.write(
        ".pi/agent/mcp.json",
        &json!({"mcpServers": {"mac-dev": {"command": "/r/target/bundle/dev/Familiar for Mac (dev).app/Contents/Helpers/familiar-mac","args":["mcp"]}}}).to_string(),
    );
    assert_eq!(doctor::run(&rig.ctx(), None, false), 1);
    let t = rig.text();
    assert!(t.contains("fail   grants: Accessibility is off"), "{t}");
    assert!(t.contains("fail   launchservices: 2 registrations"), "{t}");
    assert!(t.contains("/Users/x/old/Familiar for Mac.app"), "{t}");
    assert!(
        t.contains("fail   dev_not_registered: a dev build is registered: pi \"mac-dev\""),
        "{t}"
    );
    assert!(t.contains("fail   pi: no \"familiar-mac\" entry"), "{t}");
}

#[test]
fn doctor_without_an_install_fails_with_a_hint_and_writes_nothing() {
    let rig = Rig::new("doctor-none", FakeRunner::new());
    let code = doctor::run(&rig.ctx(), None, true);
    assert_eq!(code, 1);
    let out: Value = serde_json::from_str(&rig.text()).unwrap();
    let first = &out["checks"][0];
    assert_eq!(first["name"], "installed");
    assert_eq!(first["ok"], false);
    assert!(first["hint"].as_str().unwrap().contains("setup"));
    assert!(rig.runner.calls().is_empty());
    assert!(rig.fs.writes().is_empty());
}

#[test]
fn setup_does_not_replace_a_copy_that_did_not_quit() {
    let mut rig = setup_rig("setup-stuck", DR_A, vec![status(true)]);
    rig.runner = full_runner(rig.home.clone(), DR_A, vec![status(true)]).on(
        "familiar-mac quit",
        Output {
            code: 3,
            stdout: String::new(),
            stderr: "Familiar for Mac did not quit within 10 s and is still running.\n".into(),
        },
    );
    rig.make_bundle(&rig.installed_app(), "old");
    let old = BuildInfo {
        identity: IDENTITY.into(),
        dr: fm_install::dr::normalize(DR_A),
        checkout: rig.root.join("repo").display().to_string(),
        ..BuildInfo::default()
    };
    rig.write(".config/familiar/mac/build.json", &old.to_json());

    assert_eq!(setup::run(&rig.ctx(), &opts(&rig)), 1);
    let t = rig.text();
    assert!(t.contains("did not quit"), "{t}");
    assert!(t.contains("nothing was replaced"), "{t}");
    assert!(!t.contains("was not running"), "{t}");
    assert_eq!(
        std::fs::read_to_string(rig.installed_app().join("Contents/marker")).unwrap(),
        "old"
    );
    assert!(rig.trash.items().is_empty());
    assert!(!rig.runner.ran("open -g"));
}

// --- The first start from setup asks for Accessibility (DESIGN 14.2 step 6) ---

const MARKER: &str = ".config/familiar/mac/first-launch-prompt";
const STAMP: &str = ".config/familiar/mac/first-launch-prompted";

/// A setup rig whose `open` checks the marker as the app would find it.
fn first_launch_rig(
    name: &str,
    interactive: bool,
) -> (Rig, std::sync::Arc<std::sync::Mutex<Option<String>>>) {
    // At a terminal: off at the first look, on at the next. Without one:
    // off at the only look.
    let statuses = if interactive {
        vec![status(false), status(true)]
    } else {
        vec![status(false)]
    };
    let mut rig = setup_rig(name, DR_A, statuses.clone());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
    let (home, seen2) = (rig.home.clone(), seen.clone());
    rig.runner =
        full_runner(rig.home.clone(), DR_A, statuses).on_fn("open -g -j -a", move |_c: &Cmd| {
            let p = home.join(MARKER);
            if let Ok(meta) = std::fs::metadata(&p) {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(meta.permissions().mode() & 0o777, 0o600, "marker mode");
                *seen2.lock().unwrap() = Some(std::fs::read_to_string(&p).unwrap());
            }
            Output::ok_with("")
        });
    if interactive {
        rig.con = BufConsole::answering(true);
    }
    (rig, seen)
}

#[test]
fn at_a_terminal_setup_arms_the_first_launch_prompt_before_starting_the_app() {
    let (rig, seen) = first_launch_rig("first-grant-armed", true);
    assert_eq!(setup::run(&rig.ctx(), &opts(&rig)), 0, "{}", rig.text());
    let text = seen
        .lock()
        .unwrap()
        .clone()
        .expect("the marker was there at open");
    let m = fm_proto::first_grant::Marker::parse(&text).unwrap();
    assert_eq!(m.written_at, NOW);
    assert_eq!(m.nonce.len(), 32);
    assert_eq!(m.stale_reason(NOW), None);
    let t = rig.text();
    assert!(
        t.contains("waiting up to 5 minutes for Accessibility: Familiar for Mac asks macOS now"),
        "{t}"
    );
    assert!(!t.contains("click Grant, then"), "{t}");
    assert!(t.contains("ok     Accessibility: on"), "{t}");
}

#[test]
fn without_a_terminal_setup_writes_no_marker() {
    let (rig, seen) = first_launch_rig("first-grant-noterm", false);
    setup::run(&rig.ctx(), &opts(&rig));
    assert!(seen.lock().unwrap().is_none());
    assert!(!rig.home.join(MARKER).exists());
    assert!(
        rig.text().contains(
            "todo   Accessibility is not on yet: in the Familiar for Mac window click Grant"
        ),
        "{}",
        rig.text()
    );
}

#[test]
fn once_the_app_asked_at_start_setup_points_at_grant() {
    let (rig, seen) = first_launch_rig("first-grant-before", true);
    rig.write(STAMP, "{}\n");
    assert_eq!(setup::run(&rig.ctx(), &opts(&rig)), 0, "{}", rig.text());
    assert!(seen.lock().unwrap().is_none(), "no marker");
    let t = rig.text();
    assert!(
        t.contains(
            "waiting up to 5 minutes for Accessibility: in the Familiar for Mac window click Grant"
        ),
        "{t}"
    );
}

#[test]
fn a_dry_run_writes_no_marker() {
    let (rig, _) = first_launch_rig("first-grant-dry", true);
    let o = Opts {
        dry_run: true,
        ..opts(&rig)
    };
    setup::run(&rig.ctx(), &o);
    assert!(!rig.home.join(MARKER).exists());
    assert!(rig.fs.writes().is_empty(), "{:?}", rig.fs.writes());
}

#[test]
fn no_wait_at_a_terminal_names_the_prompt_the_app_shows_not_grant() {
    // At a terminal with --no-wait the marker is still written, so the app
    // prompts at start; the one look must say so, not "click Grant".
    let (mut rig, seen) = first_launch_rig("first-grant-nowait", true);
    rig.runner = {
        let home = rig.home.clone();
        let seen2 = seen.clone();
        full_runner(rig.home.clone(), DR_A, vec![status(false)]).on_fn(
            "open -g -j -a",
            move |_c: &Cmd| {
                if let Ok(t) = std::fs::read_to_string(home.join(MARKER)) {
                    *seen2.lock().unwrap() = Some(t);
                }
                Output::ok_with("")
            },
        )
    };
    let o = Opts {
        no_wait: true,
        ..opts(&rig)
    };
    setup::run(&rig.ctx(), &o);
    assert!(seen.lock().unwrap().is_some(), "the marker was written");
    let t = rig.text();
    assert!(!t.contains("waiting up to"), "{t}");
    assert!(
        t.contains("todo   Accessibility is not on yet: Familiar for Mac asks macOS now"),
        "{t}"
    );
    assert!(!t.contains("window click Grant, then"), "{t}");
}
