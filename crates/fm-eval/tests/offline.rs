//! `fm-eval offline` in process: the scripted fixture tasks pass against
//! the fixture model, and tasks needing tools this build lacks are skipped
//! with the reason.

use fm_eval::model::models_dir;
use fm_eval::offline::run_all;
use fm_eval::run::{Status, ThisBuild};
use fm_eval::task;

/// The 12 kinds of fixture task the M2 eval package must run offline.
const REQUIRED: &[&str] = &[
    "fixture-form-fill",
    "fixture-checkbox",
    "fixture-popup-pick",
    "fixture-sheet-save-cancel",
    "fixture-alert",
    "fixture-menu-path",
    "fixture-menu-disabled",
    "fixture-wait-delayed",
    "fixture-label-change",
    "fixture-list-select",
    "fixture-context-menu",
    "fixture-table-read",
];

#[test]
fn the_scripted_fixture_tasks_pass_offline() {
    let tasks = task::load_all(&task::tasks_dir()).unwrap();
    let runs = run_all(&tasks, &models_dir(), &ThisBuild);
    let failed: Vec<String> = runs
        .iter()
        .filter(|r| r.status == Status::Fail)
        .map(|r| format!("{}: {}", r.id, r.reason.clone().unwrap_or_default()))
        .collect();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
    for id in REQUIRED {
        let r = runs.iter().find(|r| r.id == *id).expect(id);
        assert_eq!(r.status, Status::Pass, "{id}: {:?}", r.reason);
        assert!(
            r.metrics.tool_calls > 0 && r.metrics.result_bytes > 0,
            "{id}"
        );
    }
    let passed = runs.iter().filter(|r| r.status == Status::Pass).count();
    assert!(passed >= 12, "{passed} passed");
}

#[test]
fn tasks_needing_missing_tools_are_skipped_with_the_reason() {
    let tasks = task::load_all(&task::tasks_dir()).unwrap();
    let runs = run_all(&tasks, &models_dir(), &ThisBuild);
    for (id, tool) in [
        ("fixture-key-log", "mac_key"),
        ("fixture-window-move", "mac_window"),
        ("fixture-batch-form", "mac_batch"),
    ] {
        let r = runs.iter().find(|r| r.id == id).expect(id);
        if fm_proto::tools::SHIPPED.contains(&tool) {
            continue;
        }
        assert_eq!(r.status, Status::Skipped, "{id}");
        assert_eq!(
            r.reason.as_deref(),
            Some(format!("{tool} not in this build").as_str()),
            "{id}"
        );
    }
}

#[test]
fn the_checker_reads_the_simulated_fixture_log() {
    // A script that does nothing fails a checker that wants a log line.
    let mut t = task::load(&task::tasks_dir().join("fixture-checkbox.json")).unwrap();
    t.script.as_mut().unwrap().truncate(1);
    let r = fm_eval::offline::run_one(&t, &models_dir(), &ThisBuild);
    assert_eq!(r.status, Status::Fail);
    assert!(
        r.reason
            .unwrap()
            .starts_with("checker: the fixture log has no line")
    );
}
