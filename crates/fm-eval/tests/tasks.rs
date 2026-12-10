//! The task files: all 25 parse and pass the schema rules (DESIGN 15.4).

use fm_eval::task::{self, Group};

fn design() -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/DESIGN.md");
    std::fs::read_to_string(p).expect("docs/DESIGN.md is readable")
}

#[test]
fn design_lists_the_seventeen_tools() {
    // 15 plus mac_menu_list, split out of mac_menu (DECISIONS 19), plus
    // mac_quit (DECISIONS 28).
    let tools = task::design_tools(&design());
    assert_eq!(tools.len(), 17, "{tools:?}");
    for t in fm_proto::tools::SHIPPED {
        assert!(
            tools.iter().any(|d| d == t),
            "{t} is shipped but not in DESIGN 6.2"
        );
    }
}

#[test]
fn all_twenty_five_tasks_parse_and_validate() {
    let tasks = task::load_all(&task::tasks_dir()).unwrap();
    assert_eq!(tasks.len(), 25, "DESIGN 15.4 asks for 25 tasks");
    let design = task::design_tools(&design());
    let mut errs = Vec::new();
    for t in &tasks {
        errs.extend(task::validate(t, &design, fm_proto::tools::SHIPPED));
    }
    assert!(errs.is_empty(), "{}", errs.join("\n"));
    let mut ids: Vec<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
    ids.dedup();
    assert_eq!(ids.len(), 25, "ids are unique");
}

#[test]
fn the_task_set_covers_design_15_4() {
    let tasks = task::load_all(&task::tasks_dir()).unwrap();
    let count = |g: Group| tasks.iter().filter(|t| t.group == g).count();
    assert!(count(Group::Fixture) >= 12);
    for g in [
        Group::Textedit,
        Group::Finder,
        Group::Notes,
        Group::Safari,
        Group::Chrome,
        Group::Electron,
        Group::Thin,
    ] {
        assert!(count(g) >= 1, "no {g:?} task");
    }
    let scripted_m1 = tasks
        .iter()
        .filter(|t| t.group == Group::Fixture && t.milestone == 1 && t.script.is_some())
        .count();
    assert!(scripted_m1 >= 12, "{scripted_m1} scripted M1 fixture tasks");
    assert!(
        tasks
            .iter()
            .any(|t| t.surfaces.iter().any(|s| s == "browser")),
        "a cross-server task"
    );
}

#[test]
fn the_validator_rejects_bad_tasks() {
    let design = task::design_tools(&design());
    let mut t = task::load(&task::tasks_dir().join("fixture-checkbox.json")).unwrap();
    assert!(task::validate(&t, &design, fm_proto::tools::SHIPPED).is_empty());
    t.checker = Default::default();
    t.tools.push("mac_teleport".into());
    t.tools.push("familiar.navigate".into());
    t.tools.push("mac_window".into());
    let errs = task::validate(&t, &design, fm_proto::tools::SHIPPED).join("\n");
    assert!(errs.contains("has no checker"), "{errs}");
    assert!(errs.contains("mac_teleport is not in DESIGN 6.2"), "{errs}");
    assert!(errs.contains("without the browser surface"), "{errs}");
    if !fm_proto::tools::SHIPPED.contains(&"mac_window") {
        assert!(errs.contains("must be milestone 2"), "{errs}");
    }
}

#[test]
fn fixture_scripts_target_this_runs_pid_not_the_name() {
    let design = task::design_tools(&design());
    let mut t = task::load(&task::tasks_dir().join("fixture-checkbox.json")).unwrap();
    assert_eq!(t.script.as_ref().unwrap()[0].args["app"], "$app");
    t.script.as_mut().unwrap()[0].args["app"] = "Familiar Fixture".into();
    let errs = task::validate(&t, &design, fm_proto::tools::SHIPPED).join("\n");
    assert!(errs.contains("targets \"Familiar Fixture\""), "{errs}");
}
