//! Eval task files (DESIGN 15.4): one JSON file per task under `tasks/`,
//! each with a prompt for agent runs, an optional scripted tool-call
//! sequence for offline and live runs, and an automatic checker.
//!
//! ```json
//! {"id": "fixture-checkbox", "title": "...", "group": "fixture",
//!  "app": "Familiar Fixture", "milestone": 1, "surfaces": ["mac"],
//!  "prompt": "...", "tools": ["mac_find", "mac_set_value"],
//!  "script": [{"tool": "mac_context", "bind": {"form": "w:Fixture Form"}},
//!             {"tool": "mac_find", "args": {"query": "I agree", "window": "$form"},
//!              "bind": {"box": "m:I agree"}},
//!             {"tool": "mac_set_value", "args": {"ref": "$box", "value": true},
//!              "expect": {"contains": ["Verified"]}}],
//!  "checker": {"log": [{"event": "value", "control": "form.agree", "value": true}]}}
//! ```
//!
//! Bindings take a ref from the result line that contains the needle:
//! `m:<needle>` the first `m<n>` ref, `w:<needle>` the first `w<n>` window.
//! `$name` in any string argument is replaced by the bound value.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The app the fixture tasks drive.
pub const FIXTURE_APP: &str = "Familiar Fixture";

/// Prefix of browser tools (the familiar server) in `tools`.
pub const BROWSER_PREFIX: &str = "familiar.";

/// Which exit target a task counts toward (DESIGN 15.4).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Fixture,
    Textedit,
    Finder,
    Notes,
    Safari,
    Chrome,
    Electron,
    Thin,
}

impl Group {
    /// The groups the M2 exit targets are measured on.
    pub fn in_exit_targets(self) -> bool {
        matches!(self, Group::Fixture | Group::Textedit)
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub group: Group,
    /// The app the task acts on, as `mac_context` names it.
    pub app: String,
    /// 1: needs only M1 tools; 2: needs a tool or parameter that arrives in M2.
    pub milestone: u8,
    /// `mac`, `browser` (the familiar server's tools).
    pub surfaces: Vec<String>,
    /// What an agent is asked to do.
    pub prompt: String,
    /// The tools a good run is expected to use (`mac_*`, or `familiar.<tool>`
    /// for the browser server).
    pub tools: Vec<String>,
    /// The scripted calls for offline and live runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<Vec<Step>>,
    pub checker: Checker,
    /// Files an agent run creates in `$EVAL_DIR` first: relative path to
    /// content (a path ending in `/` is a folder).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub seed: BTreeMap<String, String>,
    /// Why the script cannot be checked offline (it needs the real app),
    /// when it cannot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_only: Option<String>,
    /// What a live or agent run needs set up first (apps, pages).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub tool: String,
    #[serde(default)]
    pub args: Value,
    /// name to `m:<needle>` or `w:<needle>`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bind: BTreeMap<String, String>,
    #[serde(default)]
    pub expect: Expect,
}

/// What a step's result must show.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct Expect {
    /// The error code the step must fail with (default: it must not fail).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Texts the result must contain.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contains: Vec<String>,
    /// Texts the result must not contain.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub absent: Vec<String>,
}

/// The automatic checker. Every field that is set must hold.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct Checker {
    /// Lines the fixture's JSONL log must contain, in this order (each a
    /// subset of a line: `{"event": "value", "control": "form.name"}`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log: Vec<Value>,
    /// Lines the log must not contain.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log_absent: Vec<Value>,
    /// Texts the answer must contain (scripted runs: some result; agent
    /// runs: the agent's final message). Matched without case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answer_contains: Vec<String>,
    /// Files after the run (`$EVAL_DIR` is the run's scratch folder).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileCheck>,
}

impl Checker {
    pub fn is_empty(&self) -> bool {
        self.log.is_empty()
            && self.log_absent.is_empty()
            && self.answer_contains.is_empty()
            && self.files.is_empty()
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FileCheck {
    pub path: String,
    #[serde(default = "yes")]
    pub exists: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contains: Option<String>,
}

fn yes() -> bool {
    true
}

/// The folder of the task files.
pub fn tasks_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tasks")
}

/// Loads every `*.json` in `dir`, sorted by file name.
pub fn load_all(dir: &Path) -> Result<Vec<Task>, String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("cannot read {}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    files.iter().map(|p| load(p)).collect()
}

pub fn load(path: &Path) -> Result<Task, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let t: Task = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if t.id != stem {
        return Err(format!(
            "{}: id {:?} does not match the file name",
            path.display(),
            t.id
        ));
    }
    Ok(t)
}

/// Every tool a step calls, batch items included.
pub fn step_tools(s: &Step) -> Vec<(String, Value)> {
    let mut out = vec![(s.tool.clone(), s.args.clone())];
    if s.tool == "mac_batch"
        && let Some(items) = s.args.get("actions").and_then(Value::as_array)
    {
        for it in items {
            let name = it.get("name").and_then(Value::as_str).unwrap_or_default();
            let input = it.get("input").cloned().unwrap_or(Value::Null);
            out.push((name.to_string(), input));
        }
    }
    out
}

/// Every tool name a task mentions: its `tools` and its script.
pub fn all_tools(t: &Task) -> Vec<String> {
    let mut v: Vec<String> = t.tools.clone();
    for s in t.script.iter().flatten() {
        for (name, _) in step_tools(s) {
            if !v.contains(&name) {
                v.push(name);
            }
        }
    }
    v
}

/// Checks one task against the rules the schema test pins. `design_tools`
/// are the tool names of DESIGN 6.2; `shipped` those of this build.
pub fn validate(t: &Task, design_tools: &[String], shipped: &[&str]) -> Vec<String> {
    let mut errs = Vec::new();
    let mut e = |s: String| errs.push(format!("{}: {s}", t.id));
    if t.title.trim().is_empty() || t.prompt.trim().is_empty() {
        e("title and prompt must not be empty".into());
    }
    if !(1..=2).contains(&t.milestone) {
        e(format!("milestone {} is not 1 or 2", t.milestone));
    }
    if t.checker.is_empty() {
        e("has no checker".into());
    }
    if t.surfaces.is_empty() || t.surfaces.iter().any(|s| s != "mac" && s != "browser") {
        e(format!(
            "surfaces {:?} must be mac and/or browser",
            t.surfaces
        ));
    }
    if t.tools.is_empty() {
        e("lists no tools".into());
    }
    for name in all_tools(t) {
        if let Some(b) = name.strip_prefix(BROWSER_PREFIX) {
            if b.is_empty() || !t.surfaces.iter().any(|s| s == "browser") {
                e(format!(
                    "browser tool {name} in a task without the browser surface"
                ));
            }
            continue;
        }
        if !design_tools.contains(&name) {
            e(format!("tool {name} is not in DESIGN 6.2"));
        } else if !shipped.contains(&name.as_str()) && t.milestone < 2 {
            e(format!(
                "tool {name} is not shipped in M1, so the task must be milestone 2"
            ));
        }
        if name == "mac_clipboard" {
            e("mac_clipboard is out of this round (blocked on the M0 pasteboard spike)".into());
        }
    }
    if t.group == Group::Fixture {
        if t.app != FIXTURE_APP {
            e(format!("a fixture task must act on {FIXTURE_APP}"));
        }
        match &t.script {
            None => e("a fixture task needs a script".into()),
            Some(s) if s.is_empty() => e("the script is empty".into()),
            _ => {}
        }
        if !t.checker.files.is_empty() {
            e("a fixture task checks the fixture log, not files".into());
        }
        // By name, a second Familiar Fixture on the Mac could be the target.
        for (i, s) in t.script.iter().flatten().enumerate() {
            for (tool, args) in step_tools(s) {
                if let Some(app) = args.get("app")
                    && app != "$app"
                {
                    e(format!(
                        "step {} ({tool}) targets {app}; a fixture script targets \"$app\" (this run's fixture pid)",
                        i + 1
                    ));
                }
            }
        }
    }
    for (i, s) in t.script.iter().flatten().enumerate() {
        if !s.args.is_object() && !s.args.is_null() {
            e(format!("step {} args must be an object", i + 1));
        }
        for (k, v) in &s.bind {
            if !(v.starts_with("m:") || v.starts_with("w:")) || v.len() < 3 {
                e(format!(
                    "step {} binds {k} to {v:?}; use m:<needle> or w:<needle>",
                    i + 1
                ));
            }
        }
    }
    for k in t.seed.keys() {
        if k.starts_with('/') || k.split('/').any(|p| p == "..") {
            e(format!("seed path {k:?} must stay inside $EVAL_DIR"));
        }
    }
    for m in t.checker.log.iter().chain(&t.checker.log_absent) {
        if m.get("event").and_then(Value::as_str).is_none() {
            e(format!("log matcher {m} has no event"));
        }
    }
    errs
}

/// The tool names in the table of DESIGN 6.2 (rows starting with a
/// backticked `mac_` name).
pub fn design_tools(design_md: &str) -> Vec<String> {
    let Some(start) = design_md.find("### 6.2 ") else {
        return Vec::new();
    };
    let rest = &design_md[start..];
    let end = rest[4..]
        .find("\n### ")
        .map(|i| i + 4)
        .unwrap_or(rest.len());
    rest[..end]
        .lines()
        .filter_map(|l| l.strip_prefix("| `"))
        .filter_map(|l| l.split('`').next())
        .filter(|n| n.starts_with("mac_"))
        .map(String::from)
        .collect()
}
