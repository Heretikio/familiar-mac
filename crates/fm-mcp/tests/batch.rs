//! mac_batch argument repair and validation through `fm_mcp::validate`:
//! the whole `actions` array, an item or an item's `input` sent as JSON
//! text, flat items, per-step coercion by each step's own schema, and errors
//! that name the step with that tool's shape and example.

use fm_mcp::validate;
use fm_proto::errors::ErrorCode;
use fm_proto::tools::{BatchArgs, ReadFilter, ScalarValue, ToolCall};
use serde_json::{Value, json};

fn ok(args: Value) -> BatchArgs {
    match validate("mac_batch", args.clone()) {
        Ok(ToolCall::Batch(b)) => b,
        Ok(other) => panic!("{args} became {other:?}"),
        Err(e) => panic!("{args}: {}", e.render()),
    }
}

fn steps(args: Value) -> Vec<ToolCall> {
    ok(args).steps().unwrap()
}

fn err(args: Value) -> String {
    match validate("mac_batch", args.clone()) {
        Ok(c) => panic!("{args} was accepted as {c:?}"),
        Err(e) => {
            assert_eq!(e.code, ErrorCode::InvalidArgs);
            e.render()
        }
    }
}

#[test]
fn the_example_validates() {
    let def = fm_proto::tools::find("mac_batch").unwrap();
    let s = steps(serde_json::from_str(def.example).unwrap());
    assert_eq!(s.len(), 2);
    assert!(matches!(s[0], ToolCall::SetValue(_)));
    assert!(matches!(s[1], ToolCall::Press(_)));
}

#[test]
fn repairs_actions_sent_as_a_json_string() {
    let s = steps(json!({
        "actions": "[{\"name\":\"mac_press\",\"input\":{\"ref\":\"m3\"}},{\"name\":\"mac_read\"}]"
    }));
    assert_eq!(s.len(), 2);
    let ToolCall::Press(p) = &s[0] else { panic!() };
    assert_eq!(p.element, "m3");
    // The whole arguments object as text, too.
    let s = steps(json!("{\"actions\":[{\"name\":\"mac_context\"}]}"));
    assert!(matches!(s[0], ToolCall::Context(_)));
}

#[test]
fn repairs_an_input_and_an_item_sent_as_json_strings() {
    let s = steps(json!({"actions": [
        {"name": "mac_set_value", "input": "{\"ref\":\"m10\",\"value\":\"Letter\"}"},
        "{\"name\":\"mac_press\",\"input\":{\"ref\":\"m13\"}}",
    ]}));
    let ToolCall::SetValue(v) = &s[0] else {
        panic!()
    };
    assert_eq!(v.value, ScalarValue::Text("Letter".into()));
    let ToolCall::Press(p) = &s[1] else { panic!() };
    assert_eq!(p.element, "m13");
}

#[test]
fn folds_a_flat_item_into_its_input() {
    let b = ok(json!({"actions": [
        {"name": "mac_press", "ref": "m3", "action_summary": "Saves"},
        {"name": "mac_read", "input": {"app": "TextEdit"}, "filter": "interactive"},
        {"name": "mac_find", "input": {"query": "save"}, "query": "other"},
    ]}));
    assert_eq!(
        b.actions[0].input,
        json!({"ref": "m3", "action_summary": "Saves"})
    );
    let s = b.steps().unwrap();
    let ToolCall::Read(r) = &s[1] else { panic!() };
    assert_eq!(r.app.as_deref(), Some("TextEdit"));
    assert_eq!(r.filter, Some(ReadFilter::Interactive));
    // A key already in input wins over the same key outside it.
    let ToolCall::Find(f) = &s[2] else { panic!() };
    assert_eq!(f.query, "save");
}

#[test]
fn each_step_is_coerced_by_its_own_schema() {
    let s = steps(json!({"actions": [
        {"name": "mac_read", "input": {"depth": "12", "visible_only": "false", "filter": "ALL"}},
        {"name": "mac_find", "input": {"query": 1042, "limit": "3"}},
        // set_value's value stays text: its schema allows a string.
        {"name": "mac_set_value", "input": {"ref": "m4", "value": "12"}},
        {"name": "mac_context", "input": {"app": "TextEdit.app", "windows": null}},
    ]}));
    let ToolCall::Read(r) = &s[0] else { panic!() };
    assert_eq!(r.depth, Some(12));
    assert_eq!(r.visible_only, Some(false));
    assert_eq!(r.filter, Some(ReadFilter::All));
    let ToolCall::Find(f) = &s[1] else { panic!() };
    assert_eq!(f.query, "1042");
    assert_eq!(f.limit, Some(3));
    let ToolCall::SetValue(v) = &s[2] else {
        panic!()
    };
    assert_eq!(v.value, ScalarValue::Text("12".into()));
    let ToolCall::Context(c) = &s[3] else {
        panic!()
    };
    assert_eq!(c.app.as_deref(), Some("TextEdit"));
    assert_eq!(c.windows, None);
}

#[test]
fn a_bad_step_names_the_step_with_its_tools_shape_and_example() {
    let e = err(json!({"actions": [
        {"name": "mac_read"},
        {"name": "mac_press", "input": {"action": "smash"}},
    ]}));
    let lines: Vec<&str> = e.lines().collect();
    assert!(
        lines[0].starts_with("Error [invalid_args]: step 2 (mac_press): "),
        "{e}"
    );
    assert!(lines[0].contains("ref is required"), "{e}");
    assert!(lines[0].contains("action must be one of press"), "{e}");
    assert!(lines[1].starts_with("Next step: "), "{e}");
    assert!(
        lines[2].starts_with("Expected: {ref: string, action?: press|"),
        "{e}"
    );
    assert_eq!(
        lines[3],
        r#"Example: {"ref":"m13","action_summary":"Saves the letter"}"#
    );
    // A numeric string where a number cannot be read is refused, by step.
    let e = err(json!({"actions": [{"name": "mac_read", "input": {"depth": "12px"}}]}));
    assert!(
        e.starts_with("Error [invalid_args]: step 1 (mac_read): depth must be an integer"),
        "{e}"
    );
}

#[test]
fn counts_nesting_and_unknown_tools_are_refused() {
    let one = json!({"name": "mac_context"});
    let e = err(json!({"actions": []}));
    assert!(e.contains("mac_batch takes 1 to 25 actions, not 0."), "{e}");
    assert!(
        e.contains("Expected: {actions: array of {name, input}}"),
        "{e}"
    );
    let e = err(json!({"actions": vec![one.clone(); 26]}));
    assert!(e.contains("not 26"), "{e}");
    assert_eq!(steps(json!({"actions": vec![one.clone(); 25]})).len(), 25);
    let e =
        err(json!({"actions": [one.clone(), {"name": "mac_batch", "input": {"actions": [one]}}]}));
    assert!(
        e.starts_with("Error [invalid_args]: step 2 (mac_batch): a batch cannot contain mac_batch"),
        "{e}"
    );
    let e = err(json!({"actions": [{"name": "mac_click", "ref": "m1"}]}));
    assert!(
        e.contains("step 1 (mac_click): there is no tool named"),
        "{e}"
    );
    assert!(e.contains("Tools: mac_context"), "{e}");
    let e = err(json!({"actions": [{"input": {"ref": "m1"}}]}));
    assert!(e.contains("step 1: name is required"), "{e}");
    let e = err(json!({"actions": [42]}));
    assert!(e.contains("step 1: each action must be an object"), "{e}");
    let e = err(json!({"actions": "not json"}));
    assert!(
        e.contains("actions must be an array of {name, input} objects"),
        "{e}"
    );
    let e = err(json!({}));
    assert!(e.contains("actions is required"), "{e}");
}

#[test]
fn an_item_with_arguments_instead_of_input_uses_them_as_input() {
    for key in ["arguments", "args", "params", "parameters"] {
        let s = steps(json!({"actions": [
            {"name": "mac_press", key: {"ref": "m3"}},
            {"name": "mac_press", key: "{\"ref\":\"m4\"}"},
        ]}));
        let ToolCall::Press(p) = &s[0] else { panic!() };
        assert_eq!(p.element, "m3", "{key}");
        let ToolCall::Press(p) = &s[1] else { panic!() };
        assert_eq!(p.element, "m4", "{key}");
    }
    // Not when another key or an input is there too: those keys fold as before.
    let e = err(json!({"actions": [
        {"name": "mac_press", "arguments": {"ref": "m3"}, "action_summary": "Saves"},
    ]}));
    assert!(e.contains("unknown parameter \"arguments\""), "{e}");
    let e = err(json!({"actions": [
        {"name": "mac_press", "input": {"ref": "m3"}, "arguments": {"ref": "m4"}},
    ]}));
    assert!(e.contains("unknown parameter \"arguments\""), "{e}");
}

#[test]
fn a_flat_key_the_tool_lacks_points_at_the_item_shape() {
    let e = err(json!({"actions": [
        {"name": "mac_press", "arguments": {"ref": "m3"}, "action_summary": "Saves"},
    ]}));
    assert!(
        e.contains("\nEach action is {name, input}; put the tool's arguments under input.\n"),
        "{e}"
    );
    assert!(e.contains("Example: {\"ref\":\"m13\""), "{e}");
    // A flat item whose keys are the tool's own gets no such line.
    let e = err(json!({"actions": [{"name": "mac_press", "action": "squeeze"}]}));
    assert!(!e.contains("Each action is"), "{e}");
    // Nor does an input with a wrong key.
    let e = err(json!({"actions": [{"name": "mac_press", "input": {"reff": "m3"}}]}));
    assert!(!e.contains("Each action is"), "{e}");
}

#[test]
fn a_step_the_session_hides_is_refused() {
    use fm_mcp::{ToolFilter, validate_with};
    let hide = ToolFilter {
        only: None,
        hide: vec!["mac_type".into(), "mac_set_value".into()],
    };
    let args = json!({"actions": [
        {"name": "mac_read", "input": {"app": "TextEdit"}},
        {"name": "mac_type", "input": {"text": "hi"}},
    ]});
    let e = validate_with(&hide, "mac_batch", args.clone()).unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgs);
    assert_eq!(
        e.message,
        "step 2 (mac_type): mac_type is not available in this session."
    );
    assert!(
        e.details
            .as_deref()
            .unwrap()
            .starts_with("FAMILIAR_MAC_TOOLS or FAMILIAR_MAC_HIDE_TOOLS")
    );
    // The same batch is fine without the filter.
    assert!(validate("mac_batch", args).is_ok());
    // An allow list hides everything else, mac_batch itself excepted.
    let only = ToolFilter {
        only: Some(vec![
            "mac_read".into(),
            "mac_find".into(),
            "mac_batch".into(),
        ]),
        hide: vec![],
    };
    let e = validate_with(
        &only,
        "mac_batch",
        json!({"actions": [{"name": "mac_press", "input": {"ref": "m3"}}]}),
    )
    .unwrap_err();
    assert_eq!(
        e.message,
        "step 1 (mac_press): mac_press is not available in this session."
    );
    // The unknown-tool list names only the tools the session has.
    let e = validate_with(
        &only,
        "mac_batch",
        json!({"actions": [{"name": "mac_click"}]}),
    )
    .unwrap_err();
    assert_eq!(
        e.details.as_deref(),
        Some("Tools: mac_read, mac_find, mac_batch")
    );
    // A hidden top-level tool is refused before its arguments are looked at.
    let e = validate_with(&hide, "mac_type", json!({})).unwrap_err();
    assert_eq!(e.message, "mac_type is not available in this session.");
}

#[test]
fn familiar_items_are_browser_steps() {
    use fm_proto::tools::BatchStep;
    let b = ok(json!({"actions": [
        {"name": "familiar.navigate", "input": {"tabId": 4, "url": "https://example.com"}},
        {"name": "familiar.read_page", "tabId": 4},
        {"name": "mac_press", "input": {"ref": "m3"}}
    ]}));
    let plan = b.plan().unwrap();
    assert_eq!(plan.len(), 3);
    assert_eq!(
        plan[0],
        BatchStep::Browser {
            tool: "navigate".into(),
            input: json!({"tabId": 4, "url": "https://example.com"})
        }
    );
    // A flat item is folded into input, as for Mac steps.
    assert_eq!(
        plan[1],
        BatchStep::Browser {
            tool: "read_page".into(),
            input: json!({"tabId": 4})
        }
    );
    assert!(matches!(plan[2], BatchStep::Mac(ToolCall::Press(_))));
    assert_eq!(plan[0].name(), "familiar.navigate");
    // Mac steps alone plan the same as steps().
    let only = ok(json!({"actions": [{"name": "mac_press", "input": {"ref": "m3"}}]}));
    assert_eq!(only.plan().unwrap().len(), 1);

    let e = err(json!({"actions": [{"name": "familiar.Bad-Name", "input": {}}]}));
    assert!(e.contains("step 1 (familiar.Bad-Name)"), "{e}");
    let e = err(json!({"actions": [{"name": "familiar.navigate", "input": [1]}]}));
    assert!(e.contains("input must be an object"), "{e}");
    // A Mac step after a browser step is still checked by its own schema.
    let e = err(json!({"actions": [
        {"name": "familiar.navigate", "input": {}},
        {"name": "mac_press", "input": {}}
    ]}));
    assert!(e.contains("step 2 (mac_press)"), "{e}");
}
