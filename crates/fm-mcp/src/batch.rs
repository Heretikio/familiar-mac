//! `mac_batch` argument repair and validation (DESIGN 5.3, 6.2).
//!
//! On top of the repairs every tool gets (`actions` sent as a JSON string
//! is parsed by [`crate::repair::repair`]), each item is repaired:
//!
//! - an item sent as a JSON string is parsed;
//! - an `input` sent as a JSON string is parsed;
//! - an item sent flat (`{"name": "mac_press", "ref": "m3"}`) has its other
//!   keys folded into `input` (a key already in `input` wins);
//! - an item with no `input` and exactly one other key, `arguments`, `args`,
//!   `params` or `parameters` holding an object (the MCP `tools/call` shape),
//!   has that object as its `input`.
//!
//! A step whose tool the session's filter hides is `invalid_args`, as a
//! direct call to it would be, and the unknown-tool error lists only the
//! tools the session has.
//!
//! Then each step is repaired and checked against its own tool's schema
//! with the same rules as a single call, and errors name the step
//! (`step 3 (mac_press): ...`) with that tool's expected shape and example.
//! Nested `mac_batch` and a count outside 1 to 25 are `invalid_args`.
//!
//! An item named `familiar.<tool>` (M5) is a step of the Familiar browser
//! extension: its name must be a tool name and its input an object, which
//! the extension checks when the step runs.

use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::os::{TOOL_PREFIX, localize};
use fm_proto::tools::{SHIPPED, ToolCall, ToolDef, accepted_params, expected_details, find};
use serde_json::{Map, Value, json};

use crate::ToolFilter;
use crate::repair::{check, not_available, parse_json_text, repair};

/// Item keys a model may use for a step's arguments instead of `input`.
const INPUT_ALIASES: [&str; 4] = ["arguments", "args", "params", "parameters"];

/// The details line for a flat item whose keys are not its tool's.
const ITEM_SHAPE: &str = "Each action is {name, input}; put the tool's arguments under input.";

/// Validates repaired and checked `mac_batch` arguments step by step.
pub(crate) fn validate(
    def: &ToolDef,
    args: Value,
    filter: &ToolFilter,
) -> Result<ToolCall, ToolError> {
    let invalid =
        |m: String| ToolError::new(ErrorCode::InvalidArgs, m).with_details(expected_details(def));
    let items = match args {
        Value::Object(mut obj) => match obj.remove("actions") {
            Some(Value::Array(a)) => a,
            _ => return Err(invalid(localize("mac_batch: actions is required.").into())),
        },
        _ => {
            return Err(invalid(
                localize("mac_batch arguments must be a JSON object.").into(),
            ));
        }
    };
    let n = items.len();
    if !(1..=25).contains(&n) {
        return Err(invalid(format!(
            "{TOOL_PREFIX}batch takes 1 to 25 actions, not {n}."
        )));
    }
    let steps = items
        .into_iter()
        .enumerate()
        .map(|(i, item)| step(def, filter, i + 1, item))
        .collect::<Result<Vec<Value>, ToolError>>()?;
    let call = ToolCall::parse(def.name, json!({ "actions": steps }))?;
    if let ToolCall::Batch(b) = &call {
        b.plan()?;
    }
    Ok(call)
}

/// One item as `{name, input}`, its input repaired and checked by its tool.
fn step(
    batch: &ToolDef,
    filter: &ToolFilter,
    index: usize,
    item: Value,
) -> Result<Value, ToolError> {
    let item = match item {
        Value::String(s) => match parse_json_text(&s) {
            Some(v @ Value::Object(_)) => v,
            _ => Value::String(s),
        },
        v => v,
    };
    let Value::Object(mut obj) = item else {
        return Err(ToolError::new(
            ErrorCode::InvalidArgs,
            format!("step {index}: each action must be an object {{name, input}}."),
        )
        .with_details(expected_details(batch)));
    };
    let name = match obj.remove("name") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        _ => {
            return Err(ToolError::new(
                ErrorCode::InvalidArgs,
                format!("step {index}: name is required, the tool to run (for example {TOOL_PREFIX}press)."),
            )
            .with_details(expected_details(batch)));
        }
    };
    // An alias (`desktop_press`) runs as its table name (`mac_press`).
    let name = fm_proto::os::canonical_tool(&name).map_or(name, str::to_string);
    let label = format!("step {index} ({})", fm_proto::os::listed_tool(&name));
    let mut input = match obj.remove("input") {
        Some(v) => v,
        None => take_alias(&mut obj).unwrap_or(Value::Null),
    };
    if let Value::String(s) = &input
        && let Some(v @ Value::Object(_)) = parse_json_text(s)
    {
        input = v;
    }
    let folded: Vec<String> = obj.keys().cloned().collect();
    if !obj.is_empty() {
        // A flat item: its other keys are the step's arguments.
        let mut m = match input {
            Value::Object(m) => m,
            Value::Null => Map::new(),
            other => {
                let mut m = Map::new();
                m.insert("input".into(), other);
                m
            }
        };
        for (k, v) in obj {
            m.entry(k).or_insert(v);
        }
        input = Value::Object(m);
    }
    // A browser step (M5): the extension checks its arguments.
    if let Some(tool) = fm_proto::bridge::batch_tool(&name) {
        let step = fm_proto::tools::browser_step(&label, tool, &input)?;
        let fm_proto::tools::BatchStep::Browser { input, .. } = step else {
            unreachable!("browser_step returns a browser step")
        };
        return Ok(json!({ "name": name, "input": input }));
    }
    if name == "mac_batch" {
        return Err(ToolError::new(
            ErrorCode::InvalidArgs,
            format!(
                "{label}: a batch cannot contain {TOOL_PREFIX}batch; list its steps here instead."
            ),
        )
        .with_details(expected_details(batch)));
    }
    let Some(def) = find(&name) else {
        let tools: Vec<String> = SHIPPED
            .iter()
            .copied()
            .filter(|t| filter.allows(t))
            .map(fm_proto::os::listed_tool)
            .collect();
        return Err(ToolError::new(
            ErrorCode::InvalidArgs,
            format!("{label}: there is no tool named {name:?}."),
        )
        .with_details(format!("Tools: {}", tools.join(", "))));
    };
    if !filter.allows(def.name) {
        let e = not_available(def.name);
        return Err(ToolError {
            message: format!("{label}: {}", e.message),
            ..e
        });
    }
    // A flat item with a key its tool does not have is likely the wrong shape.
    let misplaced = folded
        .iter()
        .any(|k| !accepted_params(def).any(|p| p.name == k.as_str()));
    let mut input = repair(def, input);
    check(def, &input).map_err(|e| {
        let own = format!("{}: ", def.name);
        let rest = e.message.strip_prefix(&own).unwrap_or(&e.message);
        let details = match (misplaced, e.details.clone()) {
            (true, Some(d)) => Some(format!("{ITEM_SHAPE}\n{d}")),
            (true, None) => Some(ITEM_SHAPE.to_string()),
            (false, d) => d,
        };
        ToolError {
            message: format!("{label}: {rest}"),
            details,
            ..e
        }
    })?;
    if let Value::Object(m) = &mut input {
        m.retain(|_, v| !v.is_null());
    }
    Ok(json!({ "name": name, "input": input }))
}

/// The object under `arguments`, `args`, `params` or `parameters` when it
/// is the item's only key besides `name` (an object or an object as JSON
/// text); otherwise nothing is taken.
fn take_alias(obj: &mut Map<String, Value>) -> Option<Value> {
    if obj.len() != 1 {
        return None;
    }
    let key = obj
        .keys()
        .find(|k| INPUT_ALIASES.contains(&k.as_str()))?
        .clone();
    let is_object = match &obj[&key] {
        Value::Object(_) => true,
        Value::String(s) => matches!(parse_json_text(s), Some(Value::Object(_))),
        _ => false,
    };
    if !is_object {
        return None;
    }
    obj.remove(&key)
}
