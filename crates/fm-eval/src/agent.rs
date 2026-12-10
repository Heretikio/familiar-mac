//! `fm-eval agent`: headless agent runs of the task prompts (DESIGN 15.4).
//!
//! - Claude Code: `claude -p` with a scratch `--mcp-config` naming only
//!   familiar-mac and familiar, plus `--strict-mcp-config`, stream-json output.
//! - pi: `pi -p --mode json` with `--agent-dir` set to a scratch folder that
//!   holds its own `models.json` (a local model through an OpenAI-compatible gateway) and
//!   `mcp.json` (the same two servers).
//!
//! Neither run reads or writes the real `~/.claude.json`, `~/.claude` or
//! `~/.pi`: every config is a file under
//! `$FM_TEST_SCRATCH/fm-eval/agent-<runner>/<task>/`. Claude runs with
//! `CLAUDE_CONFIG_DIR` there (so its own state, settings, hooks and plugins
//! are a fresh scratch set), `--setting-sources project` (the scratch cwd
//! has none), `--tools ""` (no Bash, Edit, Write or other built-in tool, so
//! only the Mac and browser tools can do the task) and
//! `--no-session-persistence`. It authenticates from `ANTHROPIC_API_KEY` or
//! `CLAUDE_CODE_OAUTH_TOKEN` in the environment, never printed. With
//! `--dry-run` nothing is written at all; the commands and configs are
//! printed. A real run drives the live app, so it also needs `FM_EVAL_LIVE=1`.
//!
//! Transcripts (Claude's stream-json, pi's json mode) and the app's audit
//! log for the run's session are turned into the 15.4 metrics, and the M2
//! exit targets are checked.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::cli::{Opts, repo_root};
use crate::live::{self, Fixture};
use crate::run::{check_answer, check_log, error_code};
use crate::task::{Group, Task};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Runner {
    Claude,
    Pi,
}

impl Runner {
    pub fn parse(s: &str) -> Option<Runner> {
        match s {
            "claude" => Some(Runner::Claude),
            "pi" => Some(Runner::Pi),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Runner::Claude => "claude",
            Runner::Pi => "pi",
        }
    }

    /// The M2 success target (DESIGN 15.4).
    pub fn target(self) -> f64 {
        match self {
            Runner::Claude => 0.9,
            Runner::Pi => 0.7,
        }
    }
}

/// The pi provider name in the scratch models.json.
pub const PI_PROVIDER: &str = "llm-lan";
/// The gateway's OpenAI-compatible endpoint: a local LiteLLM-style proxy by
/// default; set FM_EVAL_LLM_BASE_URL to point pi at your own.
pub const LLM_BASE_URL: &str = "http://localhost:4000/v1";
/// The gateway model pi uses by default (`--model` overrides).
pub const PI_MODEL: &str = "chat";
/// The environment variable pi reads the gateway key from (never printed).
/// models.json names it as `$LLM_LAN_API_KEY`: pi reads only `$NAME` or
/// `${NAME}` from the environment and sends any other value literally.
pub const PI_KEY_ENV: &str = "LLM_LAN_API_KEY";
/// The variables a Claude run can authenticate from with a scratch
/// `CLAUDE_CONFIG_DIR` (the login in the keychain belongs to the real one).
pub const CLAUDE_AUTH_ENV: [&str; 2] = ["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN"];
/// Stands for the fixture's pid in a fixture task's prompt until the run
/// has launched the fixture (dry runs print it as is).
pub const FIXTURE_PID: &str = "$FIXTURE_PID";
/// A run's time limit.
const RUN_LIMIT: Duration = Duration::from_secs(600);

/// Everything one agent run needs: files to write and the command.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub task: String,
    pub dir: PathBuf,
    /// Files to write before the run (path, JSON).
    pub files: Vec<(PathBuf, Value)>,
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Where the transcript (stdout) goes.
    pub transcript: PathBuf,
    pub session: String,
}

/// Where agent runs keep their files.
pub fn scratch(runner: Runner) -> PathBuf {
    live::scratch().join(format!("agent-{}", runner.name()))
}

/// The helper of the dev bundle (the one a registered agent would run).
pub fn default_helper() -> PathBuf {
    repo_root().join("target/bundle/dev/Familiar for Mac (dev).app/Contents/Helpers/familiar-mac")
}

/// The familiar (browser) server's command: `FM_EVAL_FAMILIAR_CMD` (words
/// split on spaces), else the `familiar` entry of pi's mcp.json, read only
/// for its command and args. None when neither is there.
pub fn familiar_command(home: Option<&Path>) -> Option<(String, Vec<String>)> {
    if let Ok(cmd) = std::env::var("FM_EVAL_FAMILIAR_CMD") {
        let mut w = cmd.split_whitespace().map(String::from);
        let program = w.next()?;
        return Some((program, w.collect()));
    }
    let path = home?.join(".pi/agent/mcp.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let e = v.pointer("/mcpServers/familiar")?;
    let program = e.get("command")?.as_str()?.to_string();
    let args = e
        .get("args")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    Some((program, args))
}

/// `eval-<task>-<stamp>`, at most 64 characters: a fresh session per run,
/// so no run sees an earlier run's refs or audit lines.
pub fn session_for(task: &str, stamp: u64) -> String {
    let tail = format!("-{stamp}");
    let head: String = format!("eval-{task}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let head: String = head.chars().take(64 - tail.len()).collect();
    head + &tail
}

/// The prompt line that names this run's fixture instance.
fn fixture_line() -> String {
    format!(
        "This task's Familiar Fixture is the instance with pid {FIXTURE_PID} (another one may be running): pass \"app\": \"pid:{FIXTURE_PID}\" to the tools, and act only on that instance's windows."
    )
}

/// The plan's arguments with the launched fixture's pid filled in.
pub fn with_fixture_pid(args: &[String], pid: i32) -> Vec<String> {
    args.iter()
        .map(|a| a.replace(FIXTURE_PID, &pid.to_string()))
        .collect()
}

/// The two MCP servers, in the shape each runner wants.
fn servers(
    runner: Runner,
    helper: &Path,
    familiar: Option<&(String, Vec<String>)>,
    session: &str,
    task: &str,
) -> Value {
    let env =
        json!({"FAMILIAR_SESSION": session, "FAMILIAR_SESSION_NAME": format!("fm-eval {task}")});
    let mut m = serde_json::Map::new();
    let mac = match runner {
        Runner::Claude => json!({
            "type": "stdio", "command": helper.display().to_string(), "args": ["mcp"],
            "env": env, "timeout": 190000
        }),
        Runner::Pi => json!({
            "command": helper.display().to_string(), "args": ["mcp"], "env": env,
            "timeout": 190, "exposure": "direct"
        }),
    };
    m.insert("familiar-mac".into(), mac);
    if let Some((program, args)) = familiar {
        let e = match runner {
            Runner::Claude => json!({"type": "stdio", "command": program, "args": args}),
            Runner::Pi => {
                json!({"command": program, "args": args, "timeout": 190, "exposure": "direct"})
            }
        };
        m.insert("familiar".into(), e);
    }
    json!({ "mcpServers": Value::Object(m) })
}

/// Builds the plan for one task. Pure: nothing is read or written.
#[allow(clippy::too_many_arguments)]
pub fn plan(
    runner: Runner,
    t: &Task,
    root: &Path,
    helper: &Path,
    familiar: Option<&(String, Vec<String>)>,
    model: &str,
    base_url: &str,
    stamp: u64,
) -> Plan {
    let dir = root.join(&t.id);
    let session = session_for(&t.id, stamp);
    let cfg = servers(runner, helper, familiar, &session, &t.id);
    let mut prompt = format!(
        "{}\n\n(Evaluation task {}. Work in the background with the familiar-mac tools; files for this task go in {}.)",
        t.prompt
            .replace("$EVAL_DIR", &dir.join("files").display().to_string()),
        t.id,
        dir.join("files").display()
    );
    if t.app == crate::task::FIXTURE_APP {
        prompt.push_str(&format!("\n{}", fixture_line()));
    }
    match runner {
        Runner::Claude => {
            let mcp = dir.join("mcp.json");
            let args = vec![
                "-p".into(),
                prompt,
                "--mcp-config".into(),
                mcp.display().to_string(),
                "--strict-mcp-config".into(),
                "--setting-sources".into(),
                "project".into(),
                "--tools".into(),
                String::new(),
                "--no-session-persistence".into(),
                "--output-format".into(),
                "stream-json".into(),
                "--verbose".into(),
                "--allowedTools".into(),
                "mcp__familiar-mac".into(),
                "mcp__familiar".into(),
            ];
            Plan {
                task: t.id.clone(),
                files: vec![(mcp, cfg)],
                program: "claude".into(),
                args,
                env: vec![
                    (
                        "CLAUDE_CONFIG_DIR".into(),
                        dir.join("claude-config").display().to_string(),
                    ),
                    // With no built-in tools there is no ToolSearch, so
                    // the MCP tools load up front.
                    ("ENABLE_TOOL_SEARCH".into(), "false".into()),
                ],
                transcript: dir.join("transcript.jsonl"),
                session,
                dir,
            }
        }
        Runner::Pi => {
            let agent = dir.join("pi-agent");
            let models = json!({
                "providers": {
                    PI_PROVIDER: {
                        "baseUrl": base_url,
                        "api": "openai-completions",
                        "apiKey": format!("${PI_KEY_ENV}"),
                        "models": [{"id": model}]
                    }
                }
            });
            let args = vec![
                "--agent-dir".into(),
                agent.display().to_string(),
                "--no-session".into(),
                "--no-extensions".into(),
                "--no-builtin-tools".into(),
                "--provider".into(),
                PI_PROVIDER.into(),
                "--model".into(),
                model.into(),
                "--mode".into(),
                "json".into(),
                "-p".into(),
                prompt,
            ];
            Plan {
                task: t.id.clone(),
                files: vec![
                    (agent.join("models.json"), models),
                    (agent.join("mcp.json"), cfg),
                ],
                program: "pi".into(),
                args,
                env: vec![("PI_CODING_AGENT_DIR".into(), agent.display().to_string())],
                transcript: dir.join("transcript.jsonl"),
                session,
                dir,
            }
        }
    }
}

/// A word quoted for a POSIX shell when it needs it.
pub fn shell_quote(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:@,+".contains(c));
    if plain {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// The plan as text: the files with their JSON, then the command.
pub fn render(p: &Plan) -> String {
    let mut out = vec![format!("# {}", p.task)];
    for (path, v) in &p.files {
        out.push(format!("write {}:", path.display()));
        out.push(serde_json::to_string_pretty(v).expect("configs serialize"));
    }
    let mut cmd: Vec<String> = Vec::new();
    if !p.env.is_empty() || !p.dir.as_os_str().is_empty() {
        cmd.push(format!(
            "cd {} &&",
            shell_quote(&p.dir.display().to_string())
        ));
    }
    for (k, v) in &p.env {
        cmd.push(format!("{k}={}", shell_quote(v)));
    }
    cmd.push(shell_quote(&p.program));
    cmd.extend(p.args.iter().map(|a| shell_quote(a)));
    cmd.push(format!(
        "> {}",
        shell_quote(&p.transcript.display().to_string())
    ));
    out.push(cmd.join(" "));
    out.join("\n")
}

// ---------------------------------------------------------------------------
// Transcripts.

/// One tool call an agent made.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolUse {
    pub name: String,
    pub input: Value,
}

/// One tool result it got.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolResult {
    pub text: String,
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Transcript {
    pub calls: Vec<ToolUse>,
    pub results: Vec<ToolResult>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub final_text: String,
    pub duration_ms: Option<u64>,
}

fn content_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .filter_map(|b| {
                (b.get("type").and_then(Value::as_str) == Some("text"))
                    .then(|| b.get("text").and_then(Value::as_str))
                    .flatten()
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(o) => o.get("content").map(content_text).unwrap_or_default(),
        _ => String::new(),
    }
}

/// Claude Code's `--output-format stream-json` (one JSON object per line).
pub fn parse_claude(text: &str) -> Transcript {
    let mut t = Transcript::default();
    let mut last_text = String::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                let msg = &v["message"];
                for b in msg["content"].as_array().into_iter().flatten() {
                    match b.get("type").and_then(Value::as_str) {
                        Some("tool_use") => t.calls.push(ToolUse {
                            name: b["name"].as_str().unwrap_or_default().to_string(),
                            input: b["input"].clone(),
                        }),
                        Some("text") => last_text = b["text"].as_str().unwrap_or_default().into(),
                        _ => {}
                    }
                }
            }
            Some("user") => {
                for b in v["message"]["content"].as_array().into_iter().flatten() {
                    if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                        t.results.push(ToolResult {
                            text: content_text(&b["content"]),
                            is_error: b["is_error"].as_bool().unwrap_or(false),
                        });
                    }
                }
            }
            Some("result") => {
                if let Some(r) = v["result"].as_str() {
                    last_text = r.to_string();
                }
                let u = &v["usage"];
                t.input_tokens = [
                    "input_tokens",
                    "cache_creation_input_tokens",
                    "cache_read_input_tokens",
                ]
                .iter()
                .filter_map(|k| u[k].as_u64())
                .sum();
                t.output_tokens = u["output_tokens"].as_u64().unwrap_or(0);
                t.duration_ms = v["duration_ms"].as_u64();
            }
            _ => {}
        }
    }
    t.final_text = last_text;
    t
}

/// pi's `--mode json` event stream (one JSON object per line).
pub fn parse_pi(text: &str) -> Transcript {
    let mut t = Transcript::default();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("tool_execution_start") => t.calls.push(ToolUse {
                name: v["toolName"].as_str().unwrap_or_default().to_string(),
                input: v["args"].clone(),
            }),
            Some("tool_execution_end") => t.results.push(ToolResult {
                text: content_text(&v["result"]),
                is_error: v["isError"].as_bool().unwrap_or(false),
            }),
            Some("message_end") => {
                let m = &v["message"];
                if m["role"].as_str() == Some("assistant") {
                    let u = &m["usage"];
                    t.input_tokens += u["input"].as_u64().unwrap_or(0)
                        + u["cacheRead"].as_u64().unwrap_or(0)
                        + u["cacheWrite"].as_u64().unwrap_or(0);
                    t.output_tokens += u["output"].as_u64().unwrap_or(0);
                    let text = content_text(&m["content"]);
                    if !text.trim().is_empty() {
                        t.final_text = text;
                    }
                }
            }
            _ => {}
        }
    }
    t
}

/// The Familiar browser tools (the 6.2 "browser analogue" column and the
/// rest of Familiar's surface), for telling browser calls from Mac calls.
const BROWSER_TOOLS: &[&str] = &[
    "tabs_context_mcp",
    "tabs_create_mcp",
    "tabs_close_mcp",
    "browser_status",
    "navigate",
    "read_page",
    "find",
    "get_page_text",
    "form_input",
    "computer",
    "resize_window",
    "wait_for",
    "browser_batch",
    "javascript_tool",
    "read_console_messages",
    "read_network_requests",
    "file_upload",
    "upload_image",
    "gif_creator",
];

/// The bare tool name: `mcp__familiar-mac__mac_read` and
/// `familiar-mac_mac_read` are `mac_read`; `mcp__familiar__read_page` is
/// `read_page`.
pub fn bare(name: &str) -> &str {
    let last = name.rsplit("__").next().unwrap_or(name);
    last.strip_prefix("familiar-mac_")
        .or_else(|| last.strip_prefix("familiar_"))
        .unwrap_or(last)
}

pub fn is_mac_tool(name: &str) -> bool {
    bare(name).starts_with("mac_")
}

pub fn is_browser_tool(name: &str) -> bool {
    !is_mac_tool(name)
        && (name.contains("familiar__")
            || name.starts_with("familiar_")
            || BROWSER_TOOLS.contains(&bare(name)))
}

/// The 15.4 metrics of one agent run.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct AgentMetrics {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    pub tool_calls: usize,
    pub mac_calls: usize,
    pub browser_calls: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub wall_ms: u64,
    pub error_codes: Vec<String>,
    pub screenshots: usize,
    /// Browser tools used where the task is Mac only, plus `browser_ref` errors.
    pub confusion: usize,
    pub result_bytes: usize,
    /// Verdicts from the audit log: verified, no_change, unverifiable.
    pub audit_verdicts: BTreeMap<String, usize>,
    pub audit_lines: usize,
}

/// Counts the metrics a transcript gives for task `t`.
pub fn metrics(t: &Task, tr: &Transcript) -> AgentMetrics {
    let browser_ok = t.surfaces.iter().any(|s| s == "browser");
    let mut m = AgentMetrics {
        tool_calls: tr.calls.len(),
        input_tokens: tr.input_tokens,
        output_tokens: tr.output_tokens,
        wall_ms: tr.duration_ms.unwrap_or(0),
        ..AgentMetrics::default()
    };
    for c in &tr.calls {
        let b = bare(&c.name);
        if is_mac_tool(&c.name) {
            m.mac_calls += 1;
            let action = c.input.get("action").and_then(Value::as_str);
            if b == "mac_computer" && matches!(action, Some("screenshot") | Some("zoom")) {
                m.screenshots += 1;
            }
        } else if is_browser_tool(&c.name) {
            m.browser_calls += 1;
            if !browser_ok {
                m.confusion += 1;
            }
            let action = c.input.get("action").and_then(Value::as_str);
            if b == "computer" && matches!(action, Some("screenshot") | Some("zoom")) {
                m.screenshots += 1;
            }
        }
    }
    for r in &tr.results {
        m.result_bytes += r.text.len();
        if let Some(code) = error_code(&r.text) {
            if code == "browser_ref" {
                m.confusion += 1;
            }
            m.error_codes.push(code.to_string());
        }
    }
    m
}

/// Adds the audit log of the run's session (`mac-actions.jsonl`).
pub fn add_audit(m: &mut AgentMetrics, jsonl: &str) {
    for l in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<Value>(l) else {
            continue;
        };
        m.audit_lines += 1;
        if let Some(x) = v.get("verdict").and_then(Value::as_str) {
            *m.audit_verdicts.entry(x.to_string()).or_default() += 1;
        }
    }
}

/// One M2 exit target.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExitTarget {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

/// The M2 exit targets over the fixture and TextEdit tasks.
pub fn exit_targets(runner: Runner, results: &[(Group, AgentMetrics)]) -> Vec<ExitTarget> {
    let counted: Vec<&AgentMetrics> = results
        .iter()
        .filter(|(g, _)| g.in_exit_targets())
        .map(|(_, m)| m)
        .collect();
    let n = counted.len();
    let ok = counted.iter().filter(|m| m.success).count();
    let no_shot = counted.iter().filter(|m| m.screenshots == 0).count();
    let rate = |k: usize| if n == 0 { 0.0 } else { k as f64 / n as f64 };
    vec![
        ExitTarget {
            name: format!(
                "{} succeeds on at least {:.0}% of fixture and TextEdit tasks",
                runner.name(),
                runner.target() * 100.0
            ),
            ok: n > 0 && rate(ok) >= runner.target(),
            detail: format!("{ok} of {n} ({:.0}%)", rate(ok) * 100.0),
        },
        ExitTarget {
            name: "over 80% of those tasks without a screenshot".into(),
            ok: n > 0 && rate(no_shot) > 0.8,
            detail: format!("{no_shot} of {n} ({:.0}%)", rate(no_shot) * 100.0),
        },
    ]
}

// ---------------------------------------------------------------------------
// Running.

/// Why a real run cannot authenticate, if it cannot. Only whether each
/// variable is set is asked; no value is read.
pub fn auth_missing(runner: Runner, is_set: impl Fn(&str) -> bool) -> Option<String> {
    match runner {
        Runner::Pi => (!is_set(PI_KEY_ENV))
            .then(|| format!("{PI_KEY_ENV} is not set (the gateway key for pi)")),
        Runner::Claude => (!CLAUDE_AUTH_ENV.iter().any(|k| is_set(k))).then(|| {
            format!(
                "set {} or {} (claude runs with a scratch CLAUDE_CONFIG_DIR, so the keychain login is not used; `claude setup-token` makes a token)",
                CLAUDE_AUTH_ENV[0], CLAUDE_AUTH_ENV[1]
            )
        }),
    }
}

pub fn main(runner: Runner, tasks: &[Task], o: &Opts) -> u8 {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let familiar = familiar_command(home.as_deref());
    let helper = o.helper.clone().unwrap_or_else(default_helper);
    let model = o.model.clone().unwrap_or_else(|| PI_MODEL.to_string());
    let base = std::env::var("FM_EVAL_LLM_BASE_URL").unwrap_or_else(|_| LLM_BASE_URL.into());
    let root = scratch(runner);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let plans: Vec<Plan> = tasks
        .iter()
        .map(|t| {
            plan(
                runner,
                t,
                &root,
                &helper,
                familiar.as_ref(),
                &model,
                &base,
                stamp,
            )
        })
        .collect();
    if familiar.is_none() {
        println!(
            "note: the familiar (browser) server is left out: set FM_EVAL_FAMILIAR_CMD, or register it in pi's mcp.json"
        );
    }
    if o.dry_run {
        println!(
            "# fm-eval agent --runner {} --dry-run: nothing is written; a real run writes these files under {}",
            runner.name(),
            root.display()
        );
        for p in &plans {
            println!("{}\n", render(p));
        }
        return 0;
    }
    if !live::enabled() {
        eprintln!(
            "fm-eval agent: refused. A real agent run drives the live app; set FM_EVAL_LIVE=1, or use --dry-run."
        );
        return 2;
    }
    if let Some(why) = auth_missing(runner, |k| std::env::var_os(k).is_some()) {
        eprintln!("fm-eval agent: {why}");
        return 2;
    }
    let mut results = Vec::new();
    let mut report = Vec::new();
    for (t, p) in tasks.iter().zip(&plans) {
        let m = run_one(runner, t, p, o);
        println!(
            "{} {:<34} calls={} tokens={}/{} ms={} errors={} screenshots={} confusion={} bytes={}{}",
            if m.success { "PASS" } else { "FAIL" },
            t.id,
            m.tool_calls,
            m.input_tokens,
            m.output_tokens,
            m.wall_ms,
            if m.error_codes.is_empty() {
                "-".to_string()
            } else {
                m.error_codes.join(",")
            },
            m.screenshots,
            m.confusion,
            m.result_bytes,
            m.failure
                .as_ref()
                .map(|f| format!("\n     {f}"))
                .unwrap_or_default()
        );
        report.push(json!({"task": t.id, "group": t.group, "metrics": m}));
        results.push((t.group, m));
    }
    let targets = exit_targets(runner, &results);
    for x in &targets {
        println!(
            "{} {}: {}",
            if x.ok { "MET " } else { "MISS" },
            x.name,
            x.detail
        );
    }
    let v = json!({"runner": runner, "tasks": report, "exit_targets": targets});
    match crate::report::write(&root, "agent", &v) {
        Ok(p) => println!("report: {}", p.display()),
        Err(e) => eprintln!("fm-eval: {e}"),
    }
    u8::from(results.iter().any(|(_, m)| !m.success))
}

fn run_one(runner: Runner, t: &Task, p: &Plan, o: &Opts) -> AgentMetrics {
    let fail = |why: String| AgentMetrics {
        failure: Some(why),
        ..AgentMetrics::default()
    };
    if let Err(e) = std::fs::create_dir_all(p.dir.join("files")) {
        return fail(format!("cannot create {}: {e}", p.dir.display()));
    }
    // The scratch config folders (CLAUDE_CONFIG_DIR, PI_CODING_AGENT_DIR).
    for (k, v) in &p.env {
        if k.ends_with("_DIR")
            && let Err(e) = std::fs::create_dir_all(v)
        {
            return fail(format!("cannot create {v}: {e}"));
        }
    }
    for (path, v) in &p.files {
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let text = serde_json::to_string_pretty(v).expect("configs serialize");
        if let Err(e) = std::fs::write(path, text) {
            return fail(format!("cannot write {}: {e}", path.display()));
        }
    }
    for (rel, content) in &t.seed {
        let path = p.dir.join("files").join(rel.trim_end_matches('/'));
        let made = if rel.ends_with('/') {
            std::fs::create_dir_all(&path)
        } else {
            path.parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|_| std::fs::write(&path, content))
        };
        if let Err(e) = made {
            return fail(format!("cannot seed {}: {e}", path.display()));
        }
    }
    // Fixture tasks get a fresh fixture with its log in the run folder.
    let fixture = if t.app == crate::task::FIXTURE_APP {
        let app = o
            .fixture
            .clone()
            .unwrap_or_else(|| repo_root().join("target/bundle/dev/Familiar Fixture.app"));
        match Fixture::launch(&app, p.dir.join("fixture.jsonl")) {
            Ok(f) => Some(f),
            Err(e) => return fail(format!("fixture: {e}")),
        }
    } else {
        None
    };
    let out = match std::fs::File::create(&p.transcript) {
        Ok(f) => f,
        Err(e) => return fail(format!("cannot create {}: {e}", p.transcript.display())),
    };
    let args = match &fixture {
        Some(f) => with_fixture_pid(&p.args, f.pid),
        None => p.args.clone(),
    };
    let start = Instant::now();
    let mut cmd = Command::new(&p.program);
    cmd.args(&args)
        .current_dir(&p.dir)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(Stdio::null());
    for (k, v) in &p.env {
        cmd.env(k, v);
    }
    let status = match cmd.spawn() {
        Ok(mut child) => loop {
            match child.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) if start.elapsed() > RUN_LIMIT => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(200)),
                Err(_) => break None,
            }
        },
        Err(e) => {
            if let Some(f) = &fixture {
                f.stop();
            }
            return fail(format!("cannot start {}: {e}", p.program));
        }
    };
    let wall = start.elapsed().as_millis() as u64;
    let text = std::fs::read_to_string(&p.transcript).unwrap_or_default();
    let tr = match runner {
        Runner::Claude => parse_claude(&text),
        Runner::Pi => parse_pi(&text),
    };
    let mut m = metrics(t, &tr);
    m.wall_ms = wall;
    let audit = fm_proto::paths::Env::from_process()
        .audit_root()
        .join(&p.session)
        .join("mac-actions.jsonl");
    add_audit(&mut m, &std::fs::read_to_string(audit).unwrap_or_default());
    let mut verdict = check_answer(&t.checker, &tr.final_text);
    if let Some(f) = &fixture {
        let lines = live::read_log(&f.log);
        verdict = verdict.and_then(|_| check_log(&t.checker, &lines));
        f.stop();
    }
    for fc in &t.checker.files {
        let path = PathBuf::from(
            fc.path
                .replace("$EVAL_DIR", &p.dir.join("files").display().to_string()),
        );
        let ok = path.exists() == fc.exists
            && fc.contains.as_ref().is_none_or(|c| {
                std::fs::read_to_string(&path).is_ok_and(|s| s.contains(c.as_str()))
            });
        if !ok {
            verdict = verdict.and(Err(format!("file check failed for {}", path.display())));
        }
    }
    match (status, verdict) {
        (None, _) => m.failure = Some(format!("no exit within {} s", RUN_LIMIT.as_secs())),
        (Some(_), Err(e)) => m.failure = Some(e),
        (Some(_), Ok(())) => m.success = true,
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(group: &str, surfaces: &[&str]) -> Task {
        serde_json::from_value(json!({
            "id": "t1", "title": "t", "group": group, "app": "Familiar Fixture",
            "milestone": 1, "surfaces": surfaces, "prompt": "Do it in $EVAL_DIR.",
            "tools": ["mac_read"], "checker": {"answer_contains": ["done"]}
        }))
        .unwrap()
    }

    #[test]
    fn claude_plan_uses_only_scratch_config() {
        let t = task("fixture", &["mac"]);
        let root = PathBuf::from("/private/tmp/scratch/fm-eval/agent-claude");
        let fam = ("node".to_string(), vec!["/x/mcp-server.js".to_string()]);
        let p = plan(
            Runner::Claude,
            &t,
            &root,
            Path::new("/h/familiar-mac"),
            Some(&fam),
            "chat",
            LLM_BASE_URL,
            1765000000,
        );
        assert_eq!(p.program, "claude");
        let i = p.args.iter().position(|a| a == "--mcp-config").unwrap();
        assert!(p.args[i + 1].starts_with("/private/tmp/scratch/"));
        assert!(p.args.contains(&"--strict-mcp-config".to_string()));
        let cfg = &p.files[0].1;
        let names: Vec<&String> = cfg["mcpServers"].as_object().unwrap().keys().collect();
        assert_eq!(names, vec!["familiar", "familiar-mac"]);
        assert_eq!(
            cfg["mcpServers"]["familiar-mac"]["env"]["FAMILIAR_SESSION"],
            "eval-t1-1765000000"
        );
        assert!(p.files.iter().all(|(f, _)| f.starts_with(&root)));
        assert!(p.args[1].contains("/private/tmp/scratch/fm-eval/agent-claude/t1/files"));
        let text = render(&p);
        assert!(text.contains("--strict-mcp-config"), "{text}");
    }

    #[test]
    fn claude_plan_keeps_out_of_home_and_has_no_builtin_tools() {
        let t = task("fixture", &["mac"]);
        let root = PathBuf::from("/private/tmp/scratch/fm-eval/agent-claude");
        let p = plan(
            Runner::Claude,
            &t,
            &root,
            Path::new("/h/familiar-mac"),
            None,
            "chat",
            LLM_BASE_URL,
            1,
        );
        let env: BTreeMap<&str, &str> = p
            .env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert!(
            Path::new(env["CLAUDE_CONFIG_DIR"]).starts_with(&root),
            "{env:?}"
        );
        let after = |flag: &str| {
            let i = p.args.iter().position(|a| a == flag).unwrap();
            p.args[i + 1].clone()
        };
        assert_eq!(after("--tools"), "", "no Bash, Edit, Write or Read");
        assert_eq!(after("--setting-sources"), "project");
        assert!(p.args.contains(&"--no-session-persistence".to_string()));
        assert!(render(&p).contains("--tools ''"));
    }

    #[test]
    fn claude_and_pi_need_their_credentials() {
        let none = |_: &str| false;
        assert!(auth_missing(Runner::Pi, none).unwrap().contains(PI_KEY_ENV));
        assert!(auth_missing(Runner::Claude, none).is_some());
        assert!(auth_missing(Runner::Claude, |k| k == "CLAUDE_CODE_OAUTH_TOKEN").is_none());
        assert!(auth_missing(Runner::Claude, |k| k == "ANTHROPIC_API_KEY").is_none());
        assert!(auth_missing(Runner::Pi, |k| k == PI_KEY_ENV).is_none());
    }

    #[test]
    fn each_run_has_its_own_session() {
        assert_eq!(session_for("t1", 5), "eval-t1-5");
        assert_ne!(session_for("t1", 5), session_for("t1", 6));
        let long = "x".repeat(100);
        let s = session_for(&long, 1765000000);
        assert_eq!(s.len(), 64);
        assert!(s.ends_with("-1765000000"), "{s}");
        assert_eq!(session_for("a b/c", 1), "eval-a-b-c-1");
    }

    #[test]
    fn fixture_prompts_name_the_launched_instance_by_pid() {
        let t = task("fixture", &["mac"]);
        let root = PathBuf::from("/private/tmp/scratch/fm-eval/agent-pi");
        for runner in [Runner::Claude, Runner::Pi] {
            let p = plan(
                runner,
                &t,
                &root,
                Path::new("/h/familiar-mac"),
                None,
                "chat",
                LLM_BASE_URL,
                1,
            );
            assert!(p.args.iter().any(|a| a.contains("pid:$FIXTURE_PID")));
            let args = with_fixture_pid(&p.args, 4242);
            let prompt = args.iter().find(|a| a.contains("Evaluation task")).unwrap();
            assert!(prompt.contains("\"app\": \"pid:4242\""), "{prompt}");
            assert!(!prompt.contains(FIXTURE_PID));
        }
        let mut other = task("textedit", &["mac"]);
        other.app = "TextEdit".into();
        let p = plan(
            Runner::Pi,
            &other,
            &root,
            Path::new("/h/familiar-mac"),
            None,
            "chat",
            LLM_BASE_URL,
            1,
        );
        assert!(!p.args.iter().any(|a| a.contains(FIXTURE_PID)));
    }

    #[test]
    fn pi_plan_has_its_own_agent_dir() {
        let t = task("textedit", &["mac"]);
        let root = PathBuf::from("/private/tmp/scratch/fm-eval/agent-pi");
        let p = plan(
            Runner::Pi,
            &t,
            &root,
            Path::new("/h/familiar-mac"),
            None,
            "chat",
            LLM_BASE_URL,
            1,
        );
        assert_eq!(p.program, "pi");
        let i = p.args.iter().position(|a| a == "--agent-dir").unwrap();
        assert!(p.args[i + 1].starts_with("/private/tmp/scratch/"));
        assert!(p.files.iter().all(|(f, _)| f.starts_with(&root)));
        let models = &p.files[0].1;
        // pi reads only `$NAME` from the environment; a bare name is sent as the key.
        assert_eq!(
            models["providers"][PI_PROVIDER]["apiKey"],
            "$LLM_LAN_API_KEY"
        );
        let mcp = &p.files[1].1;
        assert_eq!(mcp["mcpServers"]["familiar-mac"]["exposure"], "direct");
        assert!(mcp["mcpServers"].get("familiar").is_none());
    }

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("plain-arg"), "plain-arg");
        assert_eq!(shell_quote("it's here"), "'it'\\''s here'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn claude_transcripts() {
        let text = [
            json!({"type": "system", "subtype": "init"}),
            json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "mcp__familiar-mac__mac_read", "input": {"app": "Familiar Fixture"}}]}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": [{"type": "text", "text": "window \"Fixture Form\" [w1]"}]}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "mcp__familiar__computer", "input": {"action": "screenshot"}}]}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "is_error": true, "content": "Error [browser_ref]: no.\nNext step: x"}]}}),
            json!({"type": "result", "result": "Done: it is $4.00.", "duration_ms": 5123, "usage": {"input_tokens": 10, "cache_read_input_tokens": 90, "output_tokens": 7}}),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        let tr = parse_claude(&text);
        assert_eq!(tr.calls.len(), 2);
        assert_eq!(tr.results.len(), 2);
        assert!(tr.results[1].is_error);
        assert_eq!(tr.input_tokens, 100);
        assert_eq!(tr.output_tokens, 7);
        assert_eq!(tr.final_text, "Done: it is $4.00.");
        let m = metrics(&task("fixture", &["mac"]), &tr);
        assert_eq!((m.mac_calls, m.browser_calls), (1, 1));
        assert_eq!(m.screenshots, 1);
        assert_eq!(
            m.confusion, 2,
            "a browser tool in a Mac task and a browser_ref error"
        );
        assert_eq!(m.error_codes, vec!["browser_ref"]);
        assert_eq!(m.wall_ms, 5123);
    }

    #[test]
    fn pi_transcripts() {
        let text = [
            json!({"type": "agent_start"}),
            json!({"type": "tool_execution_start", "toolName": "mac_find", "args": {"query": "Submit"}}),
            json!({"type": "tool_execution_end", "toolName": "mac_find", "result": {"content": [{"type": "text", "text": "Found 1 element"}]}, "isError": false}),
            json!({"type": "message_end", "message": {"role": "assistant", "content": [{"type": "text", "text": "Submitted."}], "usage": {"input": 50, "output": 5, "cacheRead": 0, "cacheWrite": 0}}}),
            json!({"type": "agent_end"}),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        let tr = parse_pi(&text);
        assert_eq!(tr.calls[0].name, "mac_find");
        assert_eq!(tr.results[0].text, "Found 1 element");
        assert_eq!((tr.input_tokens, tr.output_tokens), (50, 5));
        assert_eq!(tr.final_text, "Submitted.");
    }

    #[test]
    fn tool_names() {
        assert_eq!(bare("mcp__familiar-mac__mac_read"), "mac_read");
        assert_eq!(bare("familiar-mac_mac_press"), "mac_press");
        assert_eq!(bare("mcp__familiar__read_page"), "read_page");
        assert!(is_browser_tool("mcp__familiar__form_input"));
        assert!(is_browser_tool("navigate"));
        assert!(!is_browser_tool("mcp__familiar-mac__mac_find"));
    }

    #[test]
    fn audit_and_exit_targets() {
        let mut m = AgentMetrics::default();
        add_audit(
            &mut m,
            "{\"verdict\":\"verified\"}\n{\"verdict\":\"no_change\"}\n{\"result\":\"ok\"}\nnot json",
        );
        assert_eq!(m.audit_lines, 3);
        assert_eq!(m.audit_verdicts["verified"], 1);
        let ok = AgentMetrics {
            success: true,
            ..AgentMetrics::default()
        };
        let shot = AgentMetrics {
            success: true,
            screenshots: 1,
            ..AgentMetrics::default()
        };
        let bad = AgentMetrics::default();
        let mut r: Vec<(Group, AgentMetrics)> =
            (0..9).map(|_| (Group::Fixture, ok.clone())).collect();
        r.push((Group::Textedit, shot));
        r.push((Group::Finder, bad.clone()));
        let x = exit_targets(Runner::Claude, &r);
        assert!(x[0].ok, "{x:?}");
        assert!(x[1].ok, "9 of 10 without a screenshot");
        r.push((Group::Fixture, bad.clone()));
        r.push((Group::Fixture, bad));
        let x = exit_targets(Runner::Claude, &r);
        assert!(!x[0].ok, "10 of 12 is under 90%: {x:?}");
        assert!(exit_targets(Runner::Pi, &r)[0].ok);
        assert!(!exit_targets(Runner::Pi, &[])[0].ok);
    }
}
