//! The engine's read, find and shape run unchanged on the Linux snapshots
//! (LINUX-PACKAGES package 1, done-when): Text Editor, Files, Settings and
//! Firefox, plus Calculator and the GTK fixture, recorded with
//! `fm-atspi-record` in the test session on the test machine (2026-12-09). Each snapshot
//! loads into FakeAx, and `mac_read` and `mac_find` answer as an agent needs.
//!
//! Firefox's window title held an em dash (Firefox's own text); the copy in
//! the repo has a plain hyphen, because the lint allows no em dash.

use std::path::PathBuf;
use std::sync::Arc;

use fm_ax_api::fake::{FakeAx, FakePlatform};
use fm_ax_api::snapshot::Snapshot;
use fm_engine::{Engine, EngineConfig};
use fm_proto::handler::{CallContext, ClientInfo, EngineApi};
use fm_proto::ids::SessionId;
use fm_proto::policy::RefusedRules;
use fm_proto::tools::ToolCall;
use fm_proto::wire::HelloKind;
use serde_json::json;

fn engine(
    name: &str,
) -> (
    Engine<FakeAx, FakePlatform, fm_ax_api::fake::FakeClock>,
    String,
) {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(format!("linux-{name}.json"));
    let snap = Snapshot::from_json(&std::fs::read_to_string(&p).unwrap())
        .unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let app_name = snap.app.name.clone();
    let platform = Arc::new(FakePlatform::new());
    let mut app = FakePlatform::app_for(&snap.app, 1);
    app.frontmost = true;
    platform.add_app(app);
    let ax = Arc::new(FakeAx::from_snapshot(snap).unwrap());
    let clock = ax.clock();
    let e = Engine::with_config(
        ax,
        platform,
        clock,
        Arc::new(RefusedRules::defaults()),
        EngineConfig::default(),
    );
    (e, app_name)
}

fn ctx() -> CallContext {
    CallContext::new(
        SessionId::generate(),
        Arc::new(ClientInfo::named("linux-snapshots", HelloKind::Mcp)),
    )
}

fn run(e: &dyn EngineApi, c: &CallContext, tool: &str, args: serde_json::Value) -> String {
    let call = ToolCall::parse(tool, args).unwrap();
    let r = e.run(c, &call);
    assert!(
        !r.output.text.starts_with("Error"),
        "{tool}: {}",
        r.output.text
    );
    r.output.text
}

/// Reads the app, then finds `query`, and expects a line holding every word
/// of `line`.
fn reads_and_finds(name: &str, window: &str, query: &str, line: &[&str]) {
    let (e, app) = engine(name);
    let c = ctx();
    let read = run(&e, &c, "mac_read", json!({"app": app}));
    assert!(
        read.starts_with(&format!("window \"{window}")),
        "{name}: read starts {:?}",
        read.lines().next()
    );
    assert!(read.contains("Window frame: ("), "{name}: {read}");
    assert!(
        !read.contains('\u{fffc}'),
        "{name}: object replacement characters\n{read}"
    );
    let found = run(&e, &c, "mac_find", json!({"app": app, "query": query}));
    let hit = found.lines().find(|l| line.iter().all(|w| l.contains(w)));
    assert!(hit.is_some(), "{name}: find {query:?} gave\n{found}");
    assert!(
        hit.is_some_and(|l| l.contains("[m")),
        "{name}: the match has a ref"
    );
}

#[test]
fn text_editor_shows_its_text_view() {
    reads_and_finds(
        "texteditor",
        "note.txt",
        "text view",
        &["text area", "id=\"view\""],
    );
}

#[test]
fn files_shows_the_scratch_files_as_cells() {
    reads_and_finds(
        "files",
        "files",
        "rename-me.txt",
        &["cell", "rename-me.txt"],
    );
}

#[test]
fn settings_shows_its_selected_panel() {
    reads_and_finds("settings", "Settings", "Privacy", &["Privacy & Security"]);
}

#[test]
fn firefox_shows_the_fixture_page() {
    reads_and_finds(
        "firefox",
        "Familiar Fixture Page - Mozilla Firefox",
        "Press Me",
        &["button", "Press Me"],
    );
}

#[test]
fn calculator_shows_its_keys() {
    reads_and_finds("calculator", "Calculator", "7", &["button \"7\""]);
}

#[test]
fn the_fixture_reads_its_form_and_hides_the_password() {
    let (e, app) = engine("fixture");
    let c = ctx();
    let read = run(&e, &c, "mac_read", json!({"app": app}));
    for want in [
        "text field \"Name\"",
        "password field \"Password\" [m",
        "switch \"Notify\"",
        "checkbox \"I agree\"",
        "text area \"Notes\"",
        "button \"OK\"",
    ] {
        assert!(read.contains(want), "no {want:?} in\n{read}");
    }
    let pw = read
        .lines()
        .find(|l| l.contains("password field"))
        .unwrap_or_default();
    assert!(
        pw.contains("value=(hidden)") || !pw.contains("value="),
        "{pw}"
    );
    // Both top-levels are the app's windows.
    let ctx_text = run(&e, &c, "mac_context", json!({"app": app}));
    assert!(ctx_text.contains("Fixture Form"), "{ctx_text}");
}
