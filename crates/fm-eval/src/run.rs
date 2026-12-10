//! Running a scripted task through a [`Caller`] (the in-process engine
//! offline, the helper's `call` live), binding refs between steps,
//! checking each step's expectation and the task's checker, and counting
//! the metrics of DESIGN 15.4 that a scripted run can measure.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

use crate::task::{Checker, Expect, Step, Task, step_tools};

/// One way to call tools.
pub trait Caller {
    /// The fixture instance this run acts on, as an app spec (`pid:N`).
    /// Scripts name it `$app`, so a second Familiar Fixture running on the
    /// same Mac can never be the target.
    fn app(&self) -> String;
    /// Calls `tool` with `args`; returns the result text and whether it is an error.
    fn call(&mut self, tool: &str, args: &Value) -> (String, bool);
    /// The fixture log lines that belong to this task so far.
    fn log_lines(&self) -> Vec<Value>;
    /// Milliseconds since the task started (simulated offline).
    fn elapsed_ms(&self) -> u64;
    /// Lets the app settle before the checker reads the log (live: waits
    /// up to a few seconds for `check` to hold).
    fn settle(&mut self, _check: &dyn Fn(&[Value]) -> bool) {}
}

/// What `fm_proto::tools` says this build has.
pub trait Build {
    fn has_tool(&self, tool: &str) -> bool;
    fn has_param(&self, tool: &str, param: &str) -> bool;
}

/// The tools and parameters compiled into this binary.
pub struct ThisBuild;

impl Build for ThisBuild {
    fn has_tool(&self, tool: &str) -> bool {
        fm_proto::tools::SHIPPED.contains(&tool)
    }
    fn has_param(&self, tool: &str, param: &str) -> bool {
        fm_proto::tools::find(tool)
            .is_some_and(|d| fm_proto::tools::accepted_params(d).any(|p| p.name == param))
    }
}

/// Why a scripted task cannot run in this build, if it cannot:
/// `mac_key not in this build`, `mac_read offset not in this build`.
pub fn missing(t: &Task, b: &dyn Build) -> Option<String> {
    for s in t.script.iter().flatten() {
        for (tool, args) in step_tools(s) {
            if !b.has_tool(&tool) {
                return Some(format!("{tool} not in this build"));
            }
            let absent: Vec<&str> = args
                .as_object()
                .map(|o| {
                    o.keys()
                        .map(String::as_str)
                        .filter(|k| !b.has_param(&tool, k))
                        .collect()
                })
                .unwrap_or_default();
            if !absent.is_empty() {
                return Some(format!("{tool} {} not in this build", absent.join(", ")));
            }
        }
    }
    None
}

/// Counts over a run.
#[derive(Serialize, Debug, Clone, Default, PartialEq)]
pub struct Metrics {
    pub tool_calls: usize,
    pub result_bytes: usize,
    pub error_codes: Vec<String>,
    pub verified: usize,
    pub unverifiable: usize,
    pub no_change: usize,
    /// Wall time (live and agent) or FakeClock time (offline), ms.
    pub ms: u64,
}

impl Metrics {
    pub fn add_result(&mut self, text: &str) {
        self.tool_calls += 1;
        self.result_bytes += text.len();
        if let Some(c) = error_code(text) {
            self.error_codes.push(c.to_string());
        }
        for l in text.lines() {
            if l.starts_with("Verified") {
                self.verified += 1;
            } else if l.starts_with("Unverifiable") {
                self.unverifiable += 1;
            } else if l.starts_with("No change detected") {
                self.no_change += 1;
            }
        }
    }
}

/// `Error [code]: ...` on the first line.
pub fn error_code(text: &str) -> Option<&str> {
    text.lines()
        .next()?
        .strip_prefix("Error [")?
        .split_once(']')
        .map(|(c, _)| c)
}

/// One step as it ran.
#[derive(Serialize, Debug, Clone)]
pub struct StepRun {
    pub tool: String,
    pub args: Value,
    pub is_error: bool,
    pub bytes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
    /// The result text (kept for verbose output and the JSON report).
    pub text: String,
}

/// A task's outcome.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pass,
    Fail,
    Skipped,
}

#[derive(Serialize, Debug, Clone)]
pub struct TaskRun {
    pub id: String,
    pub title: String,
    pub milestone: u8,
    pub status: Status,
    /// Why it failed or was skipped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub metrics: Metrics,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<StepRun>,
}

impl TaskRun {
    pub fn skipped(t: &Task, why: String) -> TaskRun {
        TaskRun {
            id: t.id.clone(),
            title: t.title.clone(),
            milestone: t.milestone,
            status: Status::Skipped,
            reason: Some(why),
            metrics: Metrics::default(),
            notes: Vec::new(),
            steps: Vec::new(),
        }
    }

    /// A task that could not start (its fixture did not launch, say).
    pub fn failed(t: &Task, why: String) -> TaskRun {
        TaskRun {
            status: Status::Fail,
            ..TaskRun::skipped(t, why)
        }
    }
}

/// Replaces `$name` in every string of `v`.
pub fn substitute(v: &Value, vars: &BTreeMap<String, String>) -> Value {
    match v {
        Value::String(s) => {
            let mut out = s.clone();
            // Longest names first, so `$row10` is not eaten by `$row1`.
            let mut names: Vec<&String> = vars.keys().collect();
            names.sort_by_key(|n| std::cmp::Reverse(n.len()));
            for n in names {
                out = out.replace(&format!("${n}"), &vars[n]);
            }
            Value::String(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| substitute(x, vars)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| (k.clone(), substitute(x, vars)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// The first `<prefix><digits>` token on `line` (`m13`, `w4821`), not part
/// of a longer word.
fn token(line: &str, prefix: char) -> Option<String> {
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let start_ok = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
        if start_ok && b[i] == prefix as u8 {
            let mut j = i + 1;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let end_ok = j == b.len() || !(b[j].is_ascii_alphanumeric() || b[j] == b'_');
            if j > i + 1 && end_ok {
                return Some(line[i..j].to_string());
            }
        }
        i += 1;
    }
    None
}

/// Resolves a binding (`m:<needle>` or `w:<needle>`) against a result.
pub fn bind(text: &str, spec: &str) -> Option<String> {
    let (kind, needle) = spec.split_once(':')?;
    let prefix = match kind {
        "m" => 'm',
        "w" => 'w',
        _ => return None,
    };
    text.lines()
        .filter(|l| l.contains(needle))
        .find_map(|l| token(l, prefix))
}

fn check_expect(e: &Expect, text: &str, is_error: bool) -> Option<String> {
    match (&e.error, is_error) {
        (Some(want), true) => {
            let got = error_code(text).unwrap_or("?");
            if got != want {
                return Some(format!("wanted Error [{want}], got Error [{got}]"));
            }
        }
        (Some(want), false) => return Some(format!("wanted Error [{want}], got a result")),
        (None, true) => {
            return Some(format!(
                "unexpected {}",
                text.lines().next().unwrap_or_default()
            ));
        }
        (None, false) => {}
    }
    for c in &e.contains {
        if !text.contains(c.as_str()) {
            return Some(format!("the result does not contain {c:?}"));
        }
    }
    for c in &e.absent {
        if text.contains(c.as_str()) {
            return Some(format!("the result contains {c:?}"));
        }
    }
    None
}

/// True when every key of `want` is in `have` with a matching value
/// (objects are matched the same way, recursively).
pub fn subset(want: &Value, have: &Value) -> bool {
    match (want, have) {
        (Value::Object(w), Value::Object(h)) => w
            .iter()
            .all(|(k, v)| h.get(k).is_some_and(|x| subset(v, x))),
        _ => want == have,
    }
}

/// Checks the log part of a checker: `log` lines in order, none of `log_absent`.
pub fn check_log(c: &Checker, lines: &[Value]) -> Result<(), String> {
    let mut from = 0;
    for m in &c.log {
        match lines[from..].iter().position(|l| subset(m, l)) {
            Some(i) => from += i + 1,
            None => return Err(format!("the fixture log has no line {m} (in order)")),
        }
    }
    for m in &c.log_absent {
        if lines.iter().any(|l| subset(m, l)) {
            return Err(format!("the fixture log has a line {m}"));
        }
    }
    Ok(())
}

/// Checks `answer_contains` against `answer` (case-insensitive).
pub fn check_answer(c: &Checker, answer: &str) -> Result<(), String> {
    let low = answer.to_lowercase();
    for want in &c.answer_contains {
        if !low.contains(&want.to_lowercase()) {
            return Err(format!("the answer does not contain {want:?}"));
        }
    }
    Ok(())
}

/// The script variable that holds the fixture instance (`$app`).
pub const APP_VAR: &str = "app";

/// Runs a scripted task. The caller is responsible for a fresh app state
/// (offline) or for scoping the log to this task (live).
pub fn run_script(t: &Task, c: &mut dyn Caller, expand_batch: bool) -> TaskRun {
    let mut r = TaskRun {
        id: t.id.clone(),
        title: t.title.clone(),
        milestone: t.milestone,
        status: Status::Pass,
        reason: None,
        metrics: Metrics::default(),
        notes: Vec::new(),
        steps: Vec::new(),
    };
    let mut vars: BTreeMap<String, String> = BTreeMap::new();
    vars.insert(APP_VAR.to_string(), c.app());
    let mut answer = String::new();
    let script = t.script.clone().unwrap_or_default();
    let mut steps: Vec<Step> = Vec::new();
    for s in script {
        if s.tool == "mac_batch" && expand_batch {
            // Expanded step by step, so each item is checked and counted.
            r.notes.push(
                "mac_batch expanded step by step offline (each item through the same call path)"
                    .into(),
            );
            let items = step_tools(&s);
            let n = items.len() - 1;
            for (i, (tool, args)) in items.into_iter().skip(1).enumerate() {
                let last = i + 1 == n;
                steps.push(Step {
                    tool,
                    args,
                    bind: if last {
                        s.bind.clone()
                    } else {
                        BTreeMap::new()
                    },
                    expect: if last {
                        s.expect.clone()
                    } else {
                        Expect::default()
                    },
                });
            }
        } else {
            steps.push(s);
        }
    }
    for (i, s) in steps.iter().enumerate() {
        let args = substitute(&s.args, &vars);
        if let Some(missing) = unbound(&args) {
            r.status = Status::Fail;
            r.reason = Some(format!(
                "step {} ({}): {missing} was never bound",
                i + 1,
                s.tool
            ));
            break;
        }
        let (text, is_error) = c.call(&s.tool, &args);
        r.metrics.add_result(&text);
        answer.push_str(&text);
        answer.push('\n');
        let mut failed = check_expect(&s.expect, &text, is_error);
        if failed.is_none() {
            for (name, spec) in &s.bind {
                match bind(&text, spec) {
                    Some(v) => {
                        vars.insert(name.clone(), v);
                    }
                    None => {
                        failed = Some(format!("no line with {:?} to bind {name}", &spec[2..]));
                        break;
                    }
                }
            }
        }
        r.steps.push(StepRun {
            tool: s.tool.clone(),
            args,
            is_error,
            bytes: text.len(),
            failed: failed.clone(),
            text,
        });
        if let Some(f) = failed {
            r.status = Status::Fail;
            r.reason = Some(format!("step {} ({}): {f}", i + 1, s.tool));
            break;
        }
    }
    if r.status == Status::Pass {
        let ck = t.checker.clone();
        c.settle(&|lines| check_log(&ck, lines).is_ok());
        let lines = c.log_lines();
        let verdict = check_log(&t.checker, &lines).and_then(|_| check_answer(&t.checker, &answer));
        if let Err(e) = verdict {
            r.status = Status::Fail;
            r.reason = Some(format!("checker: {e}"));
        }
        if !t.checker.files.is_empty() {
            r.notes.push("file checks run only in agent mode".into());
        }
    }
    r.metrics.ms = c.elapsed_ms();
    r
}

/// The first `$name` left in the arguments, if any.
fn unbound(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let i = s.find('$')?;
            let name: String = s[i + 1..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            (!name.is_empty()).then(|| format!("${name}"))
        }
        Value::Array(a) => a.iter().find_map(unbound),
        Value::Object(o) => o.values().find_map(unbound),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bindings_take_the_ref_on_the_matching_line() {
        let text = "window \"Fixture Form\" [w9100] app=Familiar Fixture\n button \"Submit\" [m7] default\n text field \"Name\" [m3]";
        assert_eq!(bind(text, "m:Submit").as_deref(), Some("m7"));
        assert_eq!(bind(text, "w:Fixture Form").as_deref(), Some("w9100"));
        assert_eq!(bind(text, "m:Nope"), None);
        assert_eq!(token("item m12x m3", 'm').as_deref(), Some("m3"));
        assert_eq!(token("program m", 'm'), None);
    }

    #[test]
    fn substitution_and_unbound_names() {
        let mut vars = BTreeMap::new();
        vars.insert("row1".to_string(), "m1".to_string());
        vars.insert("row10".to_string(), "m10".to_string());
        let v = substitute(&json!({"ref": "$row10", "list": ["$row1"], "n": 3}), &vars);
        assert_eq!(v, json!({"ref": "m10", "list": ["m1"], "n": 3}));
        assert_eq!(unbound(&json!({"a": "$nope"})).as_deref(), Some("$nope"));
        assert_eq!(unbound(&json!({"a": "costs $"})), None);
    }

    #[test]
    fn log_checks_are_ordered_subsets() {
        let lines = vec![
            json!({"seq": 1, "event": "action", "control": "dialogs.sheet.open"}),
            json!({"seq": 2, "event": "close", "control": "dialogs.sheet", "value": {"result": "ok", "field": "Draft"}}),
        ];
        let mut c = Checker {
            log: vec![
                json!({"event": "action", "control": "dialogs.sheet.open"}),
                json!({"event": "close", "value": {"result": "ok"}}),
            ],
            ..Checker::default()
        };
        assert!(check_log(&c, &lines).is_ok());
        c.log.reverse();
        assert!(check_log(&c, &lines).is_err(), "order matters");
        let c = Checker {
            log_absent: vec![json!({"event": "close"})],
            ..Checker::default()
        };
        assert!(check_log(&c, &lines).is_err());
    }

    #[test]
    fn metrics_count_verdicts_and_errors() {
        let mut m = Metrics::default();
        m.add_result("Pressed button.\nChanges: none.\nVerified: the sheet is gone.");
        m.add_result("Error [stale_ref]: m3 no longer matches.\nNext step: read again.");
        m.add_result("Set it.\nUnverifiable: no value.");
        assert_eq!(m.tool_calls, 3);
        assert_eq!(m.verified, 1);
        assert_eq!(m.unverifiable, 1);
        assert_eq!(m.error_codes, vec!["stale_ref"]);
    }

    struct NoBatch;
    impl Build for NoBatch {
        fn has_tool(&self, tool: &str) -> bool {
            tool != "mac_batch"
        }
        fn has_param(&self, tool: &str, param: &str) -> bool {
            !(tool == "mac_read" && param == "offset")
        }
    }

    #[test]
    fn missing_tools_and_parameters_are_named() {
        let mut t: Task = serde_json::from_value(json!({
            "id": "x", "title": "x", "group": "fixture", "app": "Familiar Fixture",
            "milestone": 2, "surfaces": ["mac"], "prompt": "x", "tools": ["mac_read"],
            "script": [{"tool": "mac_read", "args": {"offset": 50}}],
            "checker": {"answer_contains": ["x"]}
        }))
        .unwrap();
        assert_eq!(
            missing(&t, &NoBatch).as_deref(),
            Some("mac_read offset not in this build")
        );
        t.script = Some(vec![
            serde_json::from_value(json!({
                "tool": "mac_batch",
                "args": {"actions": [{"name": "mac_press", "input": {"ref": "m1"}}]}
            }))
            .unwrap(),
        ]);
        assert_eq!(
            missing(&t, &NoBatch).as_deref(),
            Some("mac_batch not in this build")
        );
    }
}
