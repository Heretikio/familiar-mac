//! Tool name aliases (LINUX-VIABILITY 4.4, decision 26): on the Mac the
//! tools are listed as `mac_*` and `desktop_*` is accepted unlisted, runs as
//! the same tool, and obeys the session's tool filter under either name.

use fm_mcp::{ToolFilter, tools_list_json, validate, validate_with};
use fm_proto::errors::ErrorCode;
use fm_proto::tools::{SHIPPED, ToolCall};
use serde_json::json;

#[test]
fn the_list_shows_mac_names_only() {
    let v = tools_list_json(&ToolFilter::default());
    let names: Vec<&str> = v["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, SHIPPED);
    assert!(names.iter().all(|n| !n.starts_with("desktop_")));
}

#[test]
fn a_desktop_name_runs_as_the_mac_tool() {
    let c = validate("desktop_read", json!({"app": "TextEdit", "depth": "3"})).unwrap();
    assert!(matches!(c, ToolCall::Read(_)), "{c:?}");
    assert_eq!(c.name(), "mac_read");
    let c = ToolCall::parse("desktop_context", json!({})).unwrap();
    assert_eq!(c.name(), "mac_context");
    // Errors name the tool by its table name and show its schema.
    let e = validate("desktop_press", json!({})).unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgs);
    assert!(e.render().contains("ref is required"), "{}", e.render());
    // An unknown name stays unknown under either prefix.
    let e = validate("desktop_explode", json!({})).unwrap_err().render();
    assert!(
        e.contains("there is no tool named \"desktop_explode\""),
        "{e}"
    );
}

fn filter(only: Option<&[&str]>, hide: &[&str]) -> ToolFilter {
    ToolFilter {
        only: only.map(|o| o.iter().map(|s| s.to_string()).collect()),
        hide: hide.iter().map(|s| s.to_string()).collect(),
    }
}

#[test]
fn the_tool_filter_holds_under_either_name() {
    let hidden = |f: &ToolFilter, name: &str| {
        let e = validate_with(f, name, json!({"text": "hi", "app": "TextEdit"})).unwrap_err();
        assert!(
            e.render().contains("is not available in this session"),
            "{name}: {}",
            e.render()
        );
    };
    // Hiding the Mac name hides the alias, and the other way round.
    let f = filter(None, &["mac_type"]);
    hidden(&f, "desktop_type");
    hidden(&f, "mac_type");
    assert!(!f.allows("desktop_type"));
    let f = filter(None, &["desktop_type"]);
    hidden(&f, "mac_type");
    assert!(
        !tools_list_json(&f)["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "mac_type")
    );
    // An allow list in either spelling allows both.
    let f = filter(Some(&["desktop_read", "mac_find"]), &[]);
    assert!(f.allows("mac_read") && f.allows("desktop_read"));
    assert!(f.allows("desktop_find"));
    assert!(!f.allows("mac_press") && !f.allows("desktop_press"));
}

#[test]
fn batch_steps_take_aliases_and_the_filter() {
    let c = validate(
        "desktop_batch",
        json!({"actions": [
            {"name": "desktop_set_value", "input": {"ref": "m10", "value": "Letter"}},
            {"name": "mac_press", "input": {"ref": "m13"}}
        ]}),
    )
    .unwrap();
    let ToolCall::Batch(b) = c else {
        panic!("{c:?}")
    };
    let steps = b.steps().unwrap();
    assert!(matches!(steps[0], ToolCall::SetValue(_)));
    assert!(matches!(steps[1], ToolCall::Press(_)));
    assert_eq!(b.actions[0].name, "mac_set_value");
    // A nested batch is refused under its alias too.
    let e = validate(
        "mac_batch",
        json!({"actions": [{"name": "desktop_batch", "input": {"actions": []}}]}),
    )
    .unwrap_err()
    .render();
    assert!(e.contains("a batch cannot contain mac_batch"), "{e}");
    // A step hidden by the filter is refused under its alias.
    let e = validate_with(
        &filter(None, &["mac_type"]),
        "mac_batch",
        json!({"actions": [{"name": "desktop_type", "input": {"text": "hi"}}]}),
    )
    .unwrap_err()
    .render();
    assert!(
        e.contains("mac_type is not available in this session"),
        "{e}"
    );
}
