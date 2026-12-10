//! The browser offer at the end of setup: find the Familiar browser
//! checkout (FAMILIAR_DIR, the checkout Claude Code or pi runs, ~/git/familiar),
//! say when it is set up, and offer to run its own setup.

mod common;

use std::path::{Path, PathBuf};

use common::Rig;
use fm_install::fake::{BufConsole, FakeRunner};
use fm_install::sys::{Cmd, Output};
use fm_install::{Opts, browser};
use serde_json::json;

const REMOTE: &str = "ssh://git@git.example.com/someone/familiar-mac.git\n";

fn rig(name: &str, setup_code: i32) -> Rig {
    Rig::new(
        name,
        FakeRunner::new()
            .on("git -C", Output::ok_with(REMOTE))
            .on_fn("git clone", |c: &Cmd| {
                // Like git clone: the checkout appears at the target.
                checkout(Path::new(&c.args[2]));
                Output::ok_with("")
            })
            .on_fn("familiar setup", move |_| Output {
                code: setup_code,
                ..Output::default()
            })
            .on("familiar update", Output::ok_with("")),
    )
}

/// A browser checkout at `dir`: the entry script and host/setup.js.
fn checkout(dir: &Path) {
    std::fs::create_dir_all(dir.join("host")).unwrap();
    std::fs::write(dir.join("familiar"), "#!/bin/sh\n").unwrap();
    std::fs::write(dir.join("host").join("setup.js"), "").unwrap();
}

fn repo(r: &Rig) -> PathBuf {
    r.root.join("repo")
}

fn setup_calls(r: &Rig) -> Vec<Cmd> {
    r.runner
        .calls()
        .into_iter()
        .filter(|c| c.line().starts_with("familiar setup"))
        .collect()
}

#[test]
fn missing_without_a_terminal_names_the_one_command() {
    let r = rig("browser-missing", 0);
    browser::offer(&r.ctx(), &repo(&r), &Opts::default(), true);
    let t = r.text();
    assert!(
        t.contains("next   browser: Familiar, the browser extension (agents use web pages through it) is not on this Mac. To add it: git clone ssh://git@git.example.com/someone/familiar.git ~/git/familiar && ~/git/familiar/familiar setup"),
        "{t}"
    );
    assert!(setup_calls(&r).is_empty());
    assert!(!r.runner.ran("git clone"));
}

#[test]
fn missing_a_person_says_yes_clones_then_sets_up() {
    let mut r = rig("browser-clone", 0);
    r.con = BufConsole::answering(true);
    browser::offer(&r.ctx(), &repo(&r), &Opts::default(), true);
    assert_eq!(r.con.asked().len(), 1, "one question for both");
    assert!(
        r.con.asked()[0].contains(
            "Clone it from ssh://git@git.example.com/someone/familiar.git into ~/git/familiar and set it up?"
        ),
        "{:?}",
        r.con.asked()
    );
    let target = r.home.join("git/familiar");
    let clone = r
        .runner
        .calls()
        .into_iter()
        .find(|c| c.line().starts_with("git clone"))
        .expect("cloned");
    assert_eq!(
        clone.args,
        vec![
            "clone".to_string(),
            "ssh://git@git.example.com/someone/familiar.git".to_string(),
            target.display().to_string()
        ]
    );
    assert!(clone.interactive, "git talks to the person (ssh keys)");
    let calls = setup_calls(&r);
    assert_eq!(calls.len(), 1, "{:?}", r.runner.lines());
    assert_eq!(
        calls[0].args,
        vec!["setup".to_string(), "--yes".to_string()]
    );
    assert_eq!(calls[0].cwd.as_deref(), Some(target.as_path()));
    assert!(
        calls[0]
            .env
            .iter()
            .any(|(k, v)| k == "FAMILIAR_CHAINED" && v == "1"),
        "its setup does not offer this app back"
    );
    let t = r.text();
    assert!(t.contains("fixed  browser: cloned Familiar into"), "{t}");
    assert!(t.contains("ok     browser: its setup finished"), "{t}");
}

#[test]
fn missing_a_person_says_no_or_a_folder_is_in_the_way() {
    let mut r = rig("browser-clone-no", 0);
    r.con = BufConsole::answering(false);
    browser::offer(&r.ctx(), &repo(&r), &Opts::default(), true);
    assert!(!r.runner.ran("git clone"));
    assert!(r.text().contains("next   browser:"));

    let r2 = rig("browser-clone-busy", 0);
    std::fs::create_dir_all(r2.home.join("git/familiar")).unwrap();
    std::fs::write(r2.home.join("git/familiar/notes.txt"), "x").unwrap();
    let o = Opts {
        yes: true,
        ..Opts::default()
    };
    browser::offer(&r2.ctx(), &repo(&r2), &o, true);
    assert!(!r2.runner.ran("git clone"));
    assert!(
        r2.text()
            .contains("exists but is not a Familiar checkout; move it aside"),
        "{}",
        r2.text()
    );
}

#[test]
fn yes_clones_without_a_question_and_chained_does_nothing() {
    let r = rig("browser-clone-yes", 0);
    let o = Opts {
        yes: true,
        ..Opts::default()
    };
    browser::offer(&r.ctx(), &repo(&r), &o, true);
    assert!(r.runner.ran("git clone"));
    assert_eq!(setup_calls(&r).len(), 1);
    assert!(r.con.asked().is_empty());

    let r2 = rig("browser-chained", 0);
    let mut ctx = r2.ctx();
    ctx.chained = true;
    browser::offer(&ctx, &repo(&r2), &o, true);
    assert!(r2.runner.calls().is_empty());
    assert!(r2.text().is_empty(), "{}", r2.text());
}

#[test]
fn found_without_a_terminal_names_the_command_only() {
    let r = rig("browser-noterm", 0);
    let dir = r.home.join("git/familiar");
    checkout(&dir);
    browser::offer(&r.ctx(), &repo(&r), &Opts::default(), true);
    let t = r.text();
    assert!(
        t.contains(&format!(
            "next   browser: Familiar is in {} but not set up; set it up with: {} setup",
            dir.display(),
            dir.join("familiar").display()
        )),
        "{t}"
    );
    assert!(setup_calls(&r).is_empty());
    assert!(r.con.asked().is_empty());
}

#[test]
fn a_person_says_yes_and_its_setup_runs_on_the_terminal() {
    let mut r = rig("browser-yes", 0);
    r.con = BufConsole::answering(true);
    let dir = r.home.join("git/familiar");
    checkout(&dir);
    browser::offer(&r.ctx(), &repo(&r), &Opts::default(), true);
    assert_eq!(r.con.asked().len(), 1);
    assert!(r.con.asked()[0].contains("Set it up now?"));
    let calls = setup_calls(&r);
    assert_eq!(calls.len(), 1, "{:?}", r.runner.lines());
    assert_eq!(
        calls[0].args,
        vec!["setup".to_string(), "--yes".to_string()],
        "the person said yes here: its setup does not ask again"
    );
    assert!(
        calls[0].interactive,
        "the person talks to its setup directly"
    );
    assert_eq!(calls[0].cwd.as_deref(), Some(dir.as_path()));
    assert!(r.text().contains("ok     browser: its setup finished"));
}

#[test]
fn a_person_says_no() {
    let mut r = rig("browser-no", 0);
    r.con = BufConsole::answering(false);
    checkout(&r.home.join("git/familiar"));
    browser::offer(&r.ctx(), &repo(&r), &Opts::default(), true);
    assert!(setup_calls(&r).is_empty());
    assert!(r.text().contains("next   browser: Familiar is in"));
}

#[test]
fn with_browser_and_yes_runs_it_with_yes() {
    let r = rig("browser-with", 3);
    checkout(&r.home.join("git/familiar"));
    let o = Opts {
        yes: true,
        with_browser: true,
        ..Opts::default()
    };
    browser::offer(&r.ctx(), &repo(&r), &o, true);
    let calls = setup_calls(&r);
    assert_eq!(
        calls[0].args,
        vec!["setup".to_string(), "--yes".to_string()]
    );
    assert!(
        r.text()
            .contains("skip   browser: its setup changed nothing"),
        "{}",
        r.text()
    );
    // A failure is a todo with the way on.
    let r2 = rig("browser-fail", 1);
    checkout(&r2.home.join("git/familiar"));
    browser::offer(&r2.ctx(), &repo(&r2), &o, true);
    assert!(
        r2.text()
            .contains("todo   browser: its setup ended with code 1")
    );
}

#[test]
fn a_dry_run_never_runs_it() {
    let mut r = rig("browser-dry", 0);
    r.con = BufConsole::answering(true);
    checkout(&r.home.join("git/familiar"));
    let o = Opts {
        with_browser: true,
        ..Opts::default()
    };
    browser::offer(&r.ctx(), &repo(&r), &o, false);
    assert!(setup_calls(&r).is_empty());
    assert!(r.con.asked().is_empty());
    assert!(r.text().contains("next   browser:"));
}

#[test]
fn registered_elsewhere_is_found_and_reported_set_up() {
    let r = rig("browser-registered", 0);
    let dir = r.root.join("elsewhere/familiar");
    checkout(&dir);
    let server = dir.join("host/mcp-server.js");
    r.write(
        ".claude.json",
        &json!({"mcpServers": {"familiar": {"command": "/opt/homebrew/bin/node", "args": [server]}}})
            .to_string(),
    );
    r.write(
        ".pi/agent/mcp.json",
        &json!({"mcpServers": {"familiar": {"command": "/opt/homebrew/bin/node", "args": [server]}}})
            .to_string(),
    );
    let found = browser::find(&r.ctx());
    assert_eq!(found.dir.as_deref(), Some(dir.as_path()));
    assert_eq!(found.registered, vec!["Claude Code", "pi"]);
    browser::offer(&r.ctx(), &repo(&r), &Opts::default(), true);
    let t = r.text();
    assert!(
        t.contains(&format!(
            "ok     browser: Familiar is set up from {} (registered with Claude Code and pi); its own check: {} doctor",
            dir.display(),
            dir.join("familiar").display()
        )),
        "{t}"
    );
    assert!(setup_calls(&r).is_empty());
}

#[test]
fn familiar_dir_wins() {
    let r = rig("browser-env", 0);
    let named = r.root.join("named/familiar");
    checkout(&named);
    checkout(&r.home.join("git/familiar"));
    let mut ctx = r.ctx();
    ctx.browser_dir = Some(named.clone());
    assert_eq!(browser::find(&ctx).dir, Some(named));
    // A folder without the entry script does not count.
    let mut ctx2 = r.ctx();
    ctx2.browser_dir = Some(r.root.join("empty"));
    assert_eq!(browser::find(&ctx2).dir, Some(r.home.join("git/familiar")));
}

#[test]
fn update_offers_the_browser_update_when_it_is_set_up() {
    let dir_of = |r: &Rig| {
        let dir = r.root.join("elsewhere/familiar");
        checkout(&dir);
        let server = dir.join("host/mcp-server.js");
        r.write(
            ".claude.json",
            &json!({"mcpServers": {"familiar": {"command": "/opt/homebrew/bin/node", "args": [server]}}})
                .to_string(),
        );
        dir
    };
    let updates = |r: &Rig| -> Vec<Cmd> {
        r.runner
            .calls()
            .into_iter()
            .filter(|c| c.line().starts_with("familiar update"))
            .collect()
    };

    // A terminal: asked, then its update runs in its checkout, chained.
    let mut r = rig("browser-update-yes", 0);
    r.con = BufConsole::answering(true);
    let dir = dir_of(&r);
    browser::offer_update(&r.ctx(), &Opts::default());
    assert!(r.con.asked()[0].contains("Run its update too?"));
    let u = updates(&r);
    assert_eq!(u.len(), 1);
    assert_eq!(u[0].args, vec!["update".to_string()]);
    assert_eq!(u[0].cwd.as_deref(), Some(dir.as_path()));
    assert!(u[0].env.iter().any(|(k, _)| k == "FAMILIAR_CHAINED"));
    assert!(r.text().contains("ok     browser: its update finished"));

    // --yes: no question, --yes passed on. No terminal: the command only.
    let r2 = rig("browser-update-flag", 0);
    dir_of(&r2);
    let o = Opts {
        yes: true,
        ..Opts::default()
    };
    browser::offer_update(&r2.ctx(), &o);
    assert_eq!(
        updates(&r2)[0].args,
        vec!["update".to_string(), "--yes".to_string()]
    );
    let r3 = rig("browser-update-noterm", 0);
    dir_of(&r3);
    browser::offer_update(&r3.ctx(), &Opts::default());
    assert!(updates(&r3).is_empty());
    assert!(r3.text().contains("next   browser: update it too with:"));

    // Not set up here, or chained: nothing at all.
    let r4 = rig("browser-update-none", 0);
    checkout(&r4.home.join("git/familiar"));
    browser::offer_update(&r4.ctx(), &o);
    assert!(updates(&r4).is_empty() && r4.text().is_empty());
    let r5 = rig("browser-update-chained", 0);
    dir_of(&r5);
    let mut ctx = r5.ctx();
    ctx.chained = true;
    browser::offer_update(&ctx, &o);
    assert!(updates(&r5).is_empty() && r5.text().is_empty());
}
