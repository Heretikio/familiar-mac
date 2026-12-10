//! Argument repair and validation for `tools/call` (DESIGN 5.3).
//!
//! Models send arguments in shapes that are almost right. The browser
//! server repairs a few of them before validating, and this does the same
//! for our table, guided by each parameter's [`ParamType`]:
//!
//! - the whole `arguments` object sent as a JSON string is parsed;
//! - an array or object sent as a JSON string is parsed where the schema
//!   wants an array (`path` of `mac_menu`) or something that is not a string;
//! - `"true"` and `"false"` (any case) become booleans where the schema wants
//!   a boolean, and numeric strings become numbers where it wants a number or
//!   an integer (a whole float becomes an integer);
//! - enum values match case-insensitively;
//! - an app name ending in `.app` loses the suffix (`TextEdit.app` is
//!   `TextEdit`); a path to a bundle is left alone;
//! - `null` for an optional parameter means "not given";
//! - `mac_batch` steps are repaired and checked each against its own tool
//!   (see [`crate::batch`]).
//!
//! The parameters a tool accepts without advertising them
//! ([`fm_proto::tools::hidden_params`]: `takeover` and `activate` until M3,
//! `list` on `mac_menu`) are repaired and checked like the others.
//!
//! A value is only changed when it reads exactly as the wanted type; anything
//! else is left for validation to refuse. Validation then checks the result
//! against the same table that emits the schemas (names, required, types,
//! ranges, enums) and parses it into the typed struct, so schema, repair and
//! validation cannot drift. Every failure is `invalid_args` with the expected
//! shape and the tool's one example.

use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::ids::AppSpec;
use fm_proto::tools::{
    Param, ParamType, ToolCall, ToolDef, accepted_params, expected_details, find,
};
use serde_json::{Map, Number, Value};

use crate::ToolFilter;

/// Repairs `args` for `def` in place of the original. Never fails: what it
/// cannot repair it leaves for [`check`].
pub fn repair(def: &ToolDef, args: Value) -> Value {
    let args = match args {
        Value::String(s) => match parse_json_text(&s) {
            Some(v @ Value::Object(_)) => v,
            _ => Value::String(s),
        },
        Value::Null => Value::Object(Map::new()),
        v => v,
    };
    let Value::Object(mut obj) = args else {
        return args;
    };
    for p in accepted_params(def) {
        let Some(v) = obj.remove(p.name) else {
            continue;
        };
        if v.is_null() {
            continue;
        }
        obj.insert(p.name.to_string(), repair_value(p, v));
    }
    Value::Object(obj)
}

fn repair_value(p: &Param, v: Value) -> Value {
    let v = match (p.ty, v) {
        // Structured values sent as text: only where a string is not itself
        // a valid answer.
        (
            ParamType::StringOrList | ParamType::Actions | ParamType::Numbers(_),
            Value::String(s),
        ) if s.trim_start().starts_with('[') => match parse_json_text(&s) {
            Some(a @ Value::Array(_)) => a,
            _ => Value::String(s),
        },
        (
            ParamType::Integer { .. } | ParamType::Number { .. } | ParamType::Boolean,
            Value::String(s),
        ) => coerce_scalar_text(p.ty, s),
        (ParamType::Integer { .. }, Value::Number(n)) => whole_float_to_int(n),
        // `"412, 230"` for a coordinate: the numbers, when they all parse.
        (ParamType::Numbers(n), Value::String(s)) => numbers_text(n, s),
        (ParamType::Numbers(_), Value::Array(items)) => Value::Array(
            items
                .into_iter()
                .map(|v| match v {
                    Value::String(t) => coerce_scalar_text(
                        ParamType::Number {
                            min: f64::MIN,
                            max: f64::MAX,
                        },
                        t,
                    ),
                    v => v,
                })
                .collect(),
        ),
        // A number or boolean where text is wanted (value_is: true, text:
        // 42): its text form, as a model that copied `checked=true` meant.
        (ParamType::String | ParamType::StringOrList, Value::Number(n)) => {
            Value::String(n.to_string())
        }
        (ParamType::String | ParamType::StringOrList, Value::Bool(b)) => {
            Value::String(b.to_string())
        }
        (ParamType::Enum(values), Value::String(s)) => {
            let t = s.trim();
            match values.iter().find(|e| e.eq_ignore_ascii_case(t)) {
                Some(e) => Value::String((*e).to_string()),
                None => Value::String(s),
            }
        }
        (_, v) => v,
    };
    if p.name == "app"
        && let Value::String(s) = &v
    {
        return Value::String(strip_app_suffix(s));
    }
    v
}

/// `"412, 230"` or `"412 230"` as `[412, 230]` when it holds exactly `n`
/// plain numbers; anything else is left for [`check`].
fn numbers_text(n: usize, s: String) -> Value {
    let parts: Vec<&str> = s
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() != n || !parts.iter().all(|p| looks_numeric(p)) {
        return Value::String(s);
    }
    let nums: Option<Vec<Value>> = parts
        .iter()
        .map(|p| {
            p.parse::<f64>()
                .ok()
                .and_then(Number::from_f64)
                .map(Value::Number)
        })
        .collect();
    match nums {
        Some(v) => Value::Array(v),
        None => Value::String(s),
    }
}

pub(crate) fn parse_json_text(s: &str) -> Option<Value> {
    let t = s.trim();
    if !(t.starts_with('{') || t.starts_with('[')) {
        return None;
    }
    serde_json::from_str(t).ok()
}

/// `"true"`, `"12"`, `" 0.5 "`, or a JSON array or object sent as text.
fn coerce_scalar_text(ty: ParamType, s: String) -> Value {
    let t = s.trim();
    match ty {
        ParamType::Boolean => {
            if t.eq_ignore_ascii_case("true") {
                return Value::Bool(true);
            }
            if t.eq_ignore_ascii_case("false") {
                return Value::Bool(false);
            }
        }
        ParamType::Integer { .. } | ParamType::Number { .. } => {
            if looks_numeric(t)
                && let Ok(f) = t.parse::<f64>()
                && f.is_finite()
            {
                let n = if let Ok(i) = t.parse::<i64>() {
                    Number::from(i)
                } else {
                    match Number::from_f64(f) {
                        Some(n) => n,
                        None => return Value::String(s),
                    }
                };
                return match ty {
                    ParamType::Integer { .. } => whole_float_to_int(n),
                    _ => Value::Number(n),
                };
            }
        }
        _ => {}
    }
    match parse_json_text(t) {
        Some(v) => v,
        None => Value::String(s),
    }
}

/// Plain decimal notation only: `-12`, `0.5`, `.5`, `1e3`. No hex, no `inf`.
fn looks_numeric(t: &str) -> bool {
    let body = t.strip_prefix('-').unwrap_or(t);
    let (mantissa, exp) = match body.find(['e', 'E']) {
        Some(i) => (&body[..i], Some(&body[i + 1..])),
        None => (body, None),
    };
    let mut parts = mantissa.splitn(2, '.');
    let int = parts.next().unwrap_or("");
    let frac = parts.next();
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let mantissa_ok = match frac {
        Some(f) => digits(int) && digits(f) && !(int.is_empty() && f.is_empty()),
        None => !int.is_empty() && digits(int),
    };
    let exp_ok = match exp {
        Some(e) => {
            let e = e.strip_prefix(['+', '-']).unwrap_or(e);
            !e.is_empty() && digits(e)
        }
        None => true,
    };
    mantissa_ok && exp_ok
}

/// `12.0` becomes `12`; other numbers are unchanged.
fn whole_float_to_int(n: Number) -> Value {
    if n.is_f64()
        && let Some(f) = n.as_f64()
        && f.fract() == 0.0
        && f.abs() < 9.0e15
    {
        return Value::Number(Number::from(f as i64));
    }
    Value::Number(n)
}

/// `TextEdit.app` names the app `TextEdit`; a path or bundle id is unchanged.
fn strip_app_suffix(s: &str) -> String {
    match AppSpec::parse(s) {
        AppSpec::Name(n) => {
            let lower = n.to_ascii_lowercase();
            match lower.strip_suffix(".app") {
                Some(base) if !base.trim().is_empty() => n[..base.len()].trim_end().to_string(),
                _ => n,
            }
        }
        _ => s.to_string(),
    }
}

/// Checks repaired arguments against the table. Problems are listed
/// together, in parameter order.
pub fn check(def: &ToolDef, args: &Value) -> Result<(), ToolError> {
    let Value::Object(obj) = args else {
        return Err(invalid(
            def,
            format!(
                "{} arguments must be a JSON object, not {}.",
                fm_proto::os::listed_tool(def.name),
                kind(args)
            ),
        ));
    };
    let mut problems: Vec<String> = Vec::new();
    // Hidden parameters (takeover, activate, mac_menu's list) are accepted
    // and checked like the others, but never named in the expected shape.
    for key in obj.keys() {
        if !accepted_params(def).any(|p| p.name == key) {
            problems.push(format!("unknown parameter {key:?}"));
        }
    }
    for p in accepted_params(def) {
        match obj.get(p.name) {
            None | Some(Value::Null) => {
                if p.required {
                    problems.push(format!("{} is required", p.name));
                }
            }
            Some(v) => {
                // An enum value accepted but not advertised (mac_window's
                // focus until M3) passes; the engine answers it.
                let hidden = v
                    .as_str()
                    .is_some_and(|s| fm_proto::tools::hidden_values(def.name, p.name).contains(&s));
                if hidden {
                    continue;
                }
                if let Some(why) = type_problem(p, v) {
                    problems.push(why);
                }
            }
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(invalid(
            def,
            format!(
                "{}: {}.",
                fm_proto::os::listed_tool(def.name),
                problems.join("; ")
            ),
        ))
    }
}

fn type_problem(p: &Param, v: &Value) -> Option<String> {
    let ok = match p.ty {
        ParamType::String => v.is_string(),
        ParamType::Boolean => v.is_boolean(),
        ParamType::Integer { min, max } => {
            let Some(i) = v.as_i64() else {
                return Some(format!(
                    "{} must be an integer from {min} to {max}, not {}",
                    p.name,
                    shown(v)
                ));
            };
            if i < min || i > max {
                return Some(format!("{} must be from {min} to {max}, not {i}", p.name));
            }
            true
        }
        ParamType::Number { min, max } => {
            let Some(f) = v.as_f64() else {
                return Some(format!(
                    "{} must be a number from {min} to {max}, not {}",
                    p.name,
                    shown(v)
                ));
            };
            if f < min || f > max {
                return Some(format!("{} must be from {min} to {max}, not {f}", p.name));
            }
            true
        }
        ParamType::Enum(values) => {
            if v.as_str().is_some_and(|s| values.contains(&s)) {
                true
            } else {
                return Some(format!(
                    "{} must be one of {}, not {}",
                    p.name,
                    values.join(", "),
                    shown(v)
                ));
            }
        }
        ParamType::StringOrList => match v {
            Value::String(_) => true,
            Value::Array(items) => !items.is_empty() && items.iter().all(Value::is_string),
            _ => false,
        },
        ParamType::Scalar => v.is_string() || v.is_number() || v.is_boolean(),
        // Count and items are checked step by step in crate::batch.
        ParamType::Actions => v.is_array(),
        ParamType::Numbers(n) => {
            matches!(v, Value::Array(a) if a.len() == n && a.iter().all(|x| x.as_f64().is_some_and(f64::is_finite)))
        }
    };
    if ok {
        return None;
    }
    let want = match p.ty {
        ParamType::String => "a string",
        ParamType::Boolean => "true or false",
        ParamType::StringOrList => "a string or a non-empty array of strings",
        ParamType::Scalar => "a string, number or boolean",
        ParamType::Actions => "an array of {name, input} objects",
        ParamType::Numbers(2) => "an array of 2 numbers, [x, y]",
        ParamType::Numbers(4) => "an array of 4 numbers, [x0, y0, x1, y1]",
        _ => "valid",
    };
    Some(format!("{} must be {want}, not {}", p.name, shown(v)))
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// A short rendering of a wrong value for the error message.
fn shown(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 40 {
        let cut: String = s.chars().take(40).collect();
        format!("{cut}...")
    } else {
        s
    }
}

/// The error for a tool this session's filter hides.
pub(crate) fn not_available(name: &str) -> ToolError {
    ToolError::new(
        ErrorCode::InvalidArgs,
        format!(
            "{} is not available in this session.",
            fm_proto::os::listed_tool(name)
        ),
    )
    .with_details(
        "FAMILIAR_MAC_TOOLS or FAMILIAR_MAC_HIDE_TOOLS in this client's MCP configuration leaves it out; call tools/list for the tools this session has.",
    )
}

fn invalid(def: &ToolDef, message: String) -> ToolError {
    ToolError::new(ErrorCode::InvalidArgs, message).with_details(expected_details(def))
}

/// Repairs, checks and parses one call (the body of [`crate::validate`]).
pub fn validate(name: &str, args: Value) -> Result<ToolCall, ToolError> {
    validate_with(&ToolFilter::default(), name, args)
}

/// [`validate`] for a session whose tool filter may hide tools: a hidden
/// tool, called directly or as a `mac_batch` step, is `invalid_args` (the
/// body of [`crate::validate_with`]).
pub fn validate_with(filter: &ToolFilter, name: &str, args: Value) -> Result<ToolCall, ToolError> {
    // An unlisted alias (`desktop_read` on the Mac) is its table name from here on.
    let name = fm_proto::os::canonical_tool(name).unwrap_or(name);
    if find(name).is_some() && !filter.allows(name) {
        return Err(not_available(name));
    }
    let Some(def) = find(name) else {
        // ToolCall::parse words the unknown-tool error and lists the tools.
        return ToolCall::parse(name, args);
    };
    let mut args = repair(def, args);
    check(def, &args)?;
    if def.name == "mac_batch" {
        return crate::batch::validate(def, args, filter);
    }
    if let Value::Object(obj) = &mut args {
        obj.retain(|_, v| !v.is_null());
    }
    ToolCall::parse(name, args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_proto::tools::{MenuPath, ScalarValue, TOOLS};
    use serde_json::json;

    fn ok(name: &str, args: Value) -> ToolCall {
        match validate(name, args.clone()) {
            Ok(c) => c,
            Err(e) => panic!("{name} {args}: {}", e.render()),
        }
    }

    fn err(name: &str, args: Value) -> String {
        match validate(name, args.clone()) {
            Ok(c) => panic!("{name} {args} was accepted as {c:?}"),
            Err(e) => {
                assert_eq!(e.code, ErrorCode::InvalidArgs);
                e.render()
            }
        }
    }

    #[test]
    fn every_example_validates() {
        for t in TOOLS {
            let v: Value = serde_json::from_str(t.example).unwrap();
            let c = ok(t.name, v);
            assert_eq!(c.name(), t.name);
        }
    }

    #[test]
    fn repairs_an_array_sent_as_a_json_string() {
        let c = ok(
            "mac_menu",
            json!({"app": "TextEdit", "path": "[\"Format\", \"Font\", \"Bold\"]"}),
        );
        let ToolCall::Menu(m) = c else { panic!() };
        assert_eq!(
            m.path,
            Some(MenuPath::Many(vec![
                "Format".into(),
                "Font".into(),
                "Bold".into()
            ]))
        );
        // A path that only looks like text stays text.
        let ToolCall::Menu(m) = ok(
            "mac_menu",
            json!({"app": "TextEdit", "path": "File > Save"}),
        ) else {
            panic!()
        };
        assert_eq!(m.path, Some(MenuPath::One("File > Save".into())));
    }

    #[test]
    fn numbers_and_booleans_become_text_where_text_is_wanted() {
        let ToolCall::WaitFor(w) = ok("mac_wait_for", json!({"ref": "m5", "value_is": true}))
        else {
            panic!()
        };
        assert_eq!(w.value_is.as_deref(), Some("true"));
        let ToolCall::WaitFor(w) = ok("mac_wait_for", json!({"ref": "m5", "value_is": 0.5})) else {
            panic!()
        };
        assert_eq!(w.value_is.as_deref(), Some("0.5"));
        let ToolCall::Type(t) = ok("mac_type", json!({"text": 42})) else {
            panic!()
        };
        assert_eq!(t.text, "42");
        let ToolCall::Find(f) = ok("mac_find", json!({"query": 1042})) else {
            panic!()
        };
        assert_eq!(f.query, "1042");
    }

    #[test]
    fn repairs_the_whole_arguments_object_sent_as_a_json_string() {
        let ToolCall::Find(f) = ok("mac_find", json!("{\"query\": \"save\", \"limit\": \"3\"}"))
        else {
            panic!()
        };
        assert_eq!(f.query, "save");
        assert_eq!(f.limit, Some(3));
    }

    #[test]
    fn repairs_true_and_false_strings() {
        let ToolCall::Read(r) = ok(
            "mac_read",
            json!({"app": "TextEdit", "visible_only": "true", "frames": "FALSE"}),
        ) else {
            panic!()
        };
        assert_eq!(r.visible_only, Some(true));
        assert_eq!(r.frames, Some(false));
        // Only where the schema wants a boolean: set_value's value stays text.
        let ToolCall::SetValue(s) = ok("mac_set_value", json!({"ref": "m3", "value": "true"}))
        else {
            panic!()
        };
        assert_eq!(s.value, ScalarValue::Text("true".into()));
        // Something else is refused, not guessed.
        let e = err("mac_read", json!({"visible_only": "yes"}));
        assert!(e.contains("visible_only must be true or false"), "{e}");
    }

    #[test]
    fn repairs_numeric_strings() {
        let ToolCall::Read(r) = ok(
            "mac_read",
            json!({"app": "TextEdit", "depth": "12", "max_chars": " 2000 "}),
        ) else {
            panic!()
        };
        assert_eq!(r.depth, Some(12));
        assert_eq!(r.max_chars, Some(2000));
        let ToolCall::WaitFor(w) = ok("mac_wait_for", json!({"idle": true, "timeout_s": "2.5"}))
        else {
            panic!()
        };
        assert_eq!(w.timeout_s, Some(2.5));
        // A whole float is an integer.
        let ToolCall::Find(f) = ok("mac_find", json!({"query": "x", "limit": 5.0})) else {
            panic!()
        };
        assert_eq!(f.limit, Some(5));
        // Not numbers: refused.
        let e = err("mac_read", json!({"depth": "12px"}));
        assert!(e.contains("depth must be an integer from 1 to 100"), "{e}");
        let e = err("mac_read", json!({"depth": "0x10"}));
        assert!(e.contains("depth must be an integer"), "{e}");
        let e = err("mac_find", json!({"query": "x", "limit": 2.5}));
        assert!(e.contains("limit must be an integer"), "{e}");
    }

    #[test]
    fn hidden_parameters_are_accepted_repaired_and_never_shown() {
        // DECISIONS 19 and 20: older clients may still send takeover,
        // activate and mac_menu's list; they validate (repaired like any
        // other boolean) but the expected shape never names them.
        let ToolCall::Press(p) = ok("mac_press", json!({"ref": "m3", "takeover": "TRUE"})) else {
            panic!()
        };
        assert_eq!(p.takeover, Some(true));
        let ToolCall::Open(o) = ok("mac_open", json!({"app": "TextEdit", "activate": "false"}))
        else {
            panic!()
        };
        assert_eq!(o.activate, Some(false));
        let ToolCall::Menu(m) = ok("mac_menu", json!({"app": "TextEdit", "list": "true"})) else {
            panic!()
        };
        assert_eq!(m.list, Some(true));
        let e = err("mac_press", json!({"ref": "m3", "takeover": "maybe"}));
        assert!(e.contains("takeover must be true or false"), "{e}");
        assert!(!e.contains("takeover?"), "{e}");
        // Not on tools that never had them.
        let e = err("mac_menu_list", json!({"app": "TextEdit", "list": true}));
        assert!(e.contains("unknown parameter \"list\""), "{e}");
        let e = err("mac_read", json!({"takeover": true}));
        assert!(e.contains("unknown parameter \"takeover\""), "{e}");
    }

    #[test]
    fn mac_window_focus_is_accepted_but_never_advertised() {
        let def = fm_proto::tools::find("mac_window").unwrap();
        let schema = fm_proto::tools::schema_json(def).to_string();
        assert!(!schema.contains("focus"), "{schema}");
        assert!(!fm_proto::tools::shape(def).contains("focus"));
        let ToolCall::Window(w) = ok("mac_window", json!({"window": "w1", "action": "focus"}))
        else {
            panic!()
        };
        assert_eq!(w.action, fm_proto::tools::WindowAction::Focus);
        let e = err("mac_window", json!({"window": "w1", "action": "spin"}));
        assert!(e.contains("action must be one of raise,"), "{e}");
        assert!(!e.contains("focus"), "{e}");
    }

    #[test]
    fn a_bare_number_ref_stays_text_for_the_engine_to_refuse() {
        // DECISIONS 21: 13 is not guessed to be m13; it reaches the engine
        // as "13", which refuses it with the form to use.
        let ToolCall::Press(p) = ok("mac_press", json!({"ref": 13})) else {
            panic!()
        };
        assert_eq!(p.element, "13");
    }

    #[test]
    fn repairs_an_app_name_ending_in_dot_app() {
        let ToolCall::Context(c) = ok("mac_context", json!({"app": "TextEdit.app"})) else {
            panic!()
        };
        assert_eq!(c.app.as_deref(), Some("TextEdit"));
        let ToolCall::MenuList(m) = ok("mac_menu_list", json!({"app": "Visual Studio Code.APP "}))
        else {
            panic!()
        };
        assert_eq!(m.app.as_deref(), Some("Visual Studio Code"));
        // A path to a bundle and a bundle id are left alone.
        let ToolCall::Open(o) = ok("mac_open", json!({"app": "/Applications/TextEdit.app"})) else {
            panic!()
        };
        assert_eq!(o.app, "/Applications/TextEdit.app");
        let ToolCall::Open(o) = ok("mac_open", json!({"app": "com.apple.TextEdit"})) else {
            panic!()
        };
        assert_eq!(o.app, "com.apple.TextEdit");
        assert_eq!(strip_app_suffix(".app"), ".app");
    }

    #[test]
    fn enums_match_case_insensitively() {
        let ToolCall::Read(r) = ok("mac_read", json!({"filter": "Interactive"})) else {
            panic!()
        };
        assert_eq!(r.filter, Some(fm_proto::tools::ReadFilter::Interactive));
        let e = err("mac_read", json!({"filter": "everything"}));
        assert!(
            e.contains("filter must be one of auto, interactive, all"),
            "{e}"
        );
    }

    #[test]
    fn null_optional_parameters_are_dropped() {
        let ToolCall::Read(r) = ok("mac_read", json!({"window": null, "app": "Finder"})) else {
            panic!()
        };
        assert_eq!(r.window, None);
        assert!(err("mac_press", json!({"ref": null})).contains("ref is required"));
    }

    #[test]
    fn invalid_call_renders_invalid_args_with_the_shape_and_one_example() {
        let e = err("mac_press", json!({"action": "smash", "colour": "red"}));
        let lines: Vec<&str> = e.lines().collect();
        assert!(
            lines[0].starts_with("Error [invalid_args]: mac_press: "),
            "{e}"
        );
        assert!(lines[0].contains("unknown parameter \"colour\""), "{e}");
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
        assert_eq!(lines.len(), 4);
    }

    #[test]
    fn ranges_come_from_the_table() {
        let e = err("mac_read", json!({"depth": 500}));
        assert!(e.contains("depth must be from 1 to 100, not 500"), "{e}");
        let e = err("mac_wait_for", json!({"timeout_s": 90}));
        assert!(
            e.contains("timeout_s must be from 0.1 to 30, not 90"),
            "{e}"
        );
    }

    #[test]
    fn non_object_arguments_and_unknown_tools() {
        let e = err("mac_find", json!([1, 2]));
        assert!(e.contains("must be a JSON object, not an array"), "{e}");
        let e = err("mac_explode", json!({}));
        assert!(e.contains("there is no tool named \"mac_explode\""), "{e}");
        assert!(e.contains("mac_context"), "{e}");
        assert!(matches!(
            ok("mac_context", Value::Null),
            ToolCall::Context(_)
        ));
    }

    #[test]
    fn numeric_text_rules() {
        for good in ["0", "-12", "0.5", ".5", "5.", "1e3", "2.5E-2"] {
            assert!(looks_numeric(good), "{good}");
        }
        for bad in [
            "", "-", ".", "1e", "0x10", "inf", "NaN", "1,000", "12px", "+5",
        ] {
            assert!(!looks_numeric(bad), "{bad}");
        }
    }

    #[test]
    fn coordinates_and_regions_are_repaired_and_checked() {
        for sent in [
            json!([412, 230]),
            json!("[412, 230]"),
            json!("412, 230"),
            json!(["412", "230"]),
        ] {
            let c = ok(
                "mac_computer",
                json!({"action": "left_click", "coordinate": sent.clone()}),
            );
            let ToolCall::Computer(a) = c else { panic!() };
            assert_eq!(a.coordinate, Some([412.0, 230.0]), "{sent}");
        }
        let c = ok(
            "mac_computer",
            json!({"action": "zoom", "region": "0 0 100 50"}),
        );
        let ToolCall::Computer(a) = c else { panic!() };
        assert_eq!(a.region, Some([0.0, 0.0, 100.0, 50.0]));
        let e = err(
            "mac_computer",
            json!({"action": "left_click", "coordinate": [1, 2, 3]}),
        );
        assert!(e.contains("an array of 2 numbers, [x, y]"), "{e}");
        let e = err(
            "mac_computer",
            json!({"action": "zoom", "region": "left half"}),
        );
        assert!(e.contains("[x0, y0, x1, y1]"), "{e}");
    }
}
