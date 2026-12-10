//! The MCP entries for Claude Code and pi (DESIGN 5.2), each written after a
//! dated backup, and never for a dev build (DESIGN 3.2 rule 7).
//!
//! Claude Code owns `~/.claude.json` and rewrites it as it starts, so setup
//! changes it only through `claude mcp add-json` and `claude mcp remove`, and
//! reads it directly (without starting claude) to see what is registered.
//! pi's `~/.pi/agent/mcp.json` is merged by hand, keeping every other entry.

use std::io;
use std::path::{Path, PathBuf};

use fm_proto::paths::Variant;
use serde_json::{Map, Value, json};

use crate::ctx::Ctx;
use crate::sys::Cmd;
use crate::time;

/// The server name in both clients.
pub const SERVER: &str = "familiar-mac";
/// Claude Code's per-server timeout, milliseconds (a hard limit per call).
pub const CLAUDE_TIMEOUT_MS: u64 = 190_000;
/// pi's per-server timeout, seconds (progress resets it).
pub const PI_TIMEOUT_S: u64 = 190;
/// pi's one-line description of the server.
pub const PI_DESCRIPTION: &str = "Familiar for Mac: operate the Mac's own apps (windows, buttons, fields, menus) through accessibility.";

// --- backups ---------------------------------------------------------------------

/// Copies `file` to `<file>.bak-<UTC stamp>` (a new name each time) and
/// returns it; `Ok(None)` when there is no file to back up.
pub fn backup(ctx: &Ctx, file: &Path) -> io::Result<Option<PathBuf>> {
    if !ctx.fs.exists(file) {
        return Ok(None);
    }
    let base = format!("{}.bak-{}", file.display(), time::stamp(ctx.clock.now()));
    let mut dest = PathBuf::from(&base);
    let mut n = 2;
    while ctx.fs.exists(&dest) {
        dest = PathBuf::from(format!("{base}-{n}"));
        n += 1;
    }
    ctx.fs.copy(file, &dest)?;
    Ok(Some(dest))
}

fn tilde(ctx: &Ctx, p: &Path) -> String {
    match p.strip_prefix(&ctx.env.home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

// --- the dev guard -----------------------------------------------------------------

/// Refuses any helper but the installed prod copy: a dev build (other bundle
/// id, its own socket and grants) must never end up as an agent's server.
pub fn refuse_dev(ctx: &Ctx, helper: &Path) -> Result<(), String> {
    let shown = helper.display();
    if is_dev_command(&helper.to_string_lossy()) {
        return Err(format!(
            "refusing to register {shown}: it is a dev build; only {} is registered",
            ctx.installed_helper().display()
        ));
    }
    if helper != ctx.installed_helper() {
        return Err(format!(
            "refusing to register {shown}: only the installed copy {} is registered",
            ctx.installed_helper().display()
        ));
    }
    if ctx.fs.exists(helper)
        && let Some(id) = fm_sec::static_identifier(helper)
        && id != Variant::Prod.helper_id()
    {
        return Err(format!(
            "refusing to register {shown}: it is signed as {id}, not {}",
            Variant::Prod.helper_id()
        ));
    }
    Ok(())
}

/// Whether an MCP entry's command points into a dev build.
pub fn is_dev_command(cmd: &str) -> bool {
    cmd.contains(&Variant::Dev.bundle_name())
        || cmd.ends_with("/target/release/familiar-mac")
        || cmd.ends_with("/target/debug/familiar-mac")
}

// --- reading the client files -----------------------------------------------------

fn read_json(ctx: &Ctx, p: &Path) -> Result<Option<Value>, String> {
    if !ctx.fs.exists(p) {
        return Ok(None);
    }
    let text = ctx
        .read_string(p)
        .ok_or_else(|| format!("cannot read {}", p.display()))?;
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|e| format!("{} is not valid JSON ({e})", p.display()))
}

/// Every `mcpServers` entry of a client file, by name.
pub fn servers(ctx: &Ctx, p: &Path) -> Result<Map<String, Value>, String> {
    Ok(read_json(ctx, p)?
        .and_then(|v| v.get("mcpServers").and_then(Value::as_object).cloned())
        .unwrap_or_default())
}

/// The user-scope `familiar-mac` entry in `~/.claude.json`.
pub fn claude_entry(ctx: &Ctx) -> Result<Option<Value>, String> {
    Ok(servers(ctx, &ctx.claude_json())?.remove(SERVER))
}

/// The `familiar-mac` entry in `~/.pi/agent/mcp.json`.
pub fn pi_entry_now(ctx: &Ctx) -> Result<Option<Value>, String> {
    Ok(servers(ctx, &ctx.pi_json())?.remove(SERVER))
}

// --- Claude Code -------------------------------------------------------------------

/// The JSON given to `claude mcp add-json`, keys in this order.
pub fn claude_entry_json(helper: &Path) -> String {
    let command = Value::String(helper.to_string_lossy().into_owned());
    format!(
        "{{\"type\":\"stdio\",\"command\":{command},\"args\":[\"mcp\"],\"timeout\":{CLAUDE_TIMEOUT_MS}}}"
    )
}

/// `claude mcp add-json --scope user familiar-mac <json>`
pub fn claude_add_args(helper: &Path) -> Vec<String> {
    ["mcp", "add-json", "--scope", "user", SERVER]
        .iter()
        .map(|s| s.to_string())
        .chain([claude_entry_json(helper)])
        .collect()
}

/// `claude mcp remove --scope user familiar-mac`
pub fn claude_remove_args() -> Vec<String> {
    ["mcp", "remove", "--scope", "user", SERVER]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// Whether a Claude Code entry is exactly what setup writes for `helper`.
pub fn claude_entry_ok(entry: &Value, helper: &Path) -> bool {
    let ty = entry.get("type").and_then(Value::as_str).unwrap_or("stdio");
    ty == "stdio"
        && entry.get("command").and_then(Value::as_str) == helper.to_str()
        && entry.get("args") == Some(&json!(["mcp"]))
        && entry.get("timeout").and_then(Value::as_u64) == Some(CLAUDE_TIMEOUT_MS)
}

fn claude_shell_line(helper: &Path) -> String {
    format!(
        "claude mcp add-json --scope user {SERVER} '{}'",
        claude_entry_json(helper)
    )
}

/// Registers `helper` with Claude Code (user scope), after a dated backup of
/// `~/.claude.json`, removing an older entry first.
pub fn register_claude(ctx: &Ctx, helper: &Path, dry: bool) {
    if let Err(e) = refuse_dev(ctx, helper) {
        ctx.say("todo", &format!("Claude Code: {e}"));
        return;
    }
    let Some(claude) = ctx.claude.clone() else {
        ctx.say(
            "skip",
            "Claude Code: the claude command is not installed (looked on PATH, in ~/.local/bin and ~/.claude/local)",
        );
        return;
    };
    let existing = match claude_entry(ctx) {
        Ok(e) => e,
        Err(e) => {
            ctx.say(
                "todo",
                &format!("Claude Code: {e}; fix the file, then run setup again"),
            );
            return;
        }
    };
    if existing
        .as_ref()
        .is_some_and(|e| claude_entry_ok(e, helper))
    {
        ctx.say(
            "ok",
            &format!("Claude Code: \"{SERVER}\" registered (unchanged)"),
        );
        return;
    }
    if dry {
        ctx.say(
            "fixed",
            &format!(
                "Claude Code: would register \"{SERVER}\" (user scope, timeout {} s) after backing up ~/.claude.json (dry run)",
                CLAUDE_TIMEOUT_MS / 1000
            ),
        );
        return;
    }
    let saved = match backup(ctx, &ctx.claude_json()) {
        Ok(s) => s,
        Err(e) => {
            ctx.say(
                "todo",
                &format!(
                    "Claude Code: could not back up ~/.claude.json ({e}); nothing was changed. Run: {}",
                    claude_shell_line(helper)
                ),
            );
            return;
        }
    };
    if existing.is_some() {
        let r = ctx.run(Cmd::new(claude.to_string_lossy()).args(claude_remove_args()));
        if !r.ok() {
            ctx.say(
                "todo",
                &format!(
                    "Claude Code: removing the old \"{SERVER}\" entry failed ({}); run: claude mcp remove --scope user {SERVER}, then setup again",
                    r.first_error_line()
                ),
            );
            return;
        }
    }
    let r = ctx.run(Cmd::new(claude.to_string_lossy()).args(claude_add_args(helper)));
    if !r.ok() {
        ctx.say(
            "todo",
            &format!(
                "Claude Code: registering failed ({}); run: {}",
                r.first_error_line(),
                claude_shell_line(helper)
            ),
        );
        return;
    }
    let note = saved
        .map(|p| format!("; the old file was backed up to {}", tilde(ctx, &p)))
        .unwrap_or_default();
    ctx.say(
        "fixed",
        &format!(
            "Claude Code: registered \"{SERVER}\" (user scope, timeout {} s){note}",
            CLAUDE_TIMEOUT_MS / 1000
        ),
    );
}

/// Removes the Claude Code entry, after a dated backup.
pub fn unregister_claude(ctx: &Ctx, dry: bool) {
    let present = match claude_entry(ctx) {
        Ok(e) => e.is_some(),
        Err(e) => {
            ctx.say("todo", &format!("Claude Code: {e}; nothing was changed"));
            return;
        }
    };
    if !present {
        ctx.say("ok", &format!("Claude Code: no \"{SERVER}\" entry"));
        return;
    }
    let Some(claude) = ctx.claude.clone() else {
        ctx.say(
            "todo",
            &format!(
                "Claude Code: the claude command was not found; run: claude mcp remove --scope user {SERVER}"
            ),
        );
        return;
    };
    if dry {
        ctx.say(
            "fixed",
            &format!(
                "Claude Code: would remove \"{SERVER}\" after backing up ~/.claude.json (dry run)"
            ),
        );
        return;
    }
    let saved = match backup(ctx, &ctx.claude_json()) {
        Ok(s) => s,
        Err(e) => {
            ctx.say(
                "todo",
                &format!(
                    "Claude Code: could not back up ~/.claude.json ({e}); nothing was changed"
                ),
            );
            return;
        }
    };
    let r = ctx.run(Cmd::new(claude.to_string_lossy()).args(claude_remove_args()));
    if r.ok() {
        let note = saved
            .map(|p| format!("; backed up to {}", tilde(ctx, &p)))
            .unwrap_or_default();
        ctx.say("fixed", &format!("Claude Code: removed \"{SERVER}\"{note}"));
    } else {
        ctx.say(
            "todo",
            &format!(
                "Claude Code: removing failed ({}); run: claude mcp remove --scope user {SERVER}",
                r.first_error_line()
            ),
        );
    }
}

// --- pi -----------------------------------------------------------------------------

/// The pi entry setup wants, keeping any other keys of an existing entry
/// (and its description and a longer timeout, when the person set them).
pub fn pi_entry(existing: Option<&Value>, helper: &Path) -> Value {
    let mut e = existing
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let timeout = e
        .get("timeout")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .max(PI_TIMEOUT_S);
    e.insert(
        "command".into(),
        Value::String(helper.to_string_lossy().into_owned()),
    );
    e.insert("args".into(), json!(["mcp"]));
    e.insert("timeout".into(), json!(timeout));
    e.insert("exposure".into(), json!("direct"));
    if !e.get("description").is_some_and(Value::is_string) {
        e.insert("description".into(), json!(PI_DESCRIPTION));
    }
    Value::Object(e)
}

/// Whether a pi entry points at `helper` with a long enough timeout and direct exposure.
pub fn pi_entry_ok(entry: &Value, helper: &Path) -> bool {
    entry.get("command").and_then(Value::as_str) == helper.to_str()
        && entry.get("args") == Some(&json!(["mcp"]))
        && entry
            .get("timeout")
            .and_then(Value::as_u64)
            .is_some_and(|t| t >= PI_TIMEOUT_S)
        && entry.get("exposure").and_then(Value::as_str) == Some("direct")
}

fn pretty(v: &Value) -> String {
    let mut s = serde_json::to_string_pretty(v).expect("JSON value serializes");
    s.push('\n');
    s
}

/// Merges the `familiar-mac` entry into pi's mcp.json after a dated backup.
pub fn register_pi(ctx: &Ctx, helper: &Path, dry: bool) {
    if let Err(e) = refuse_dev(ctx, helper) {
        ctx.say("todo", &format!("pi: {e}"));
        return;
    }
    if !ctx.fs.is_dir(&ctx.pi_dir()) {
        ctx.say("skip", "pi: ~/.pi/agent does not exist");
        return;
    }
    let file = ctx.pi_json();
    let before = match read_json(ctx, &file) {
        Ok(v) => v.unwrap_or_else(|| json!({})),
        Err(e) => {
            ctx.say(
                "todo",
                &format!("pi: {e}; fix the file, then run setup again"),
            );
            return;
        }
    };
    let Some(root) = before.as_object() else {
        ctx.say(
            "todo",
            &format!(
                "pi: {} is not a JSON object; fix it, then run setup again",
                file.display()
            ),
        );
        return;
    };
    let mut servers = root
        .get("mcpServers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let want = pi_entry(servers.get(SERVER), helper);
    if servers.get(SERVER) == Some(&want) {
        ctx.say(
            "ok",
            &format!("pi: \"{SERVER}\" in ~/.pi/agent/mcp.json (unchanged)"),
        );
        return;
    }
    if dry {
        ctx.say(
            "fixed",
            &format!(
                "pi: would add \"{SERVER}\" to ~/.pi/agent/mcp.json (timeout {PI_TIMEOUT_S} s, direct) after a backup (dry run)"
            ),
        );
        return;
    }
    let saved = match backup(ctx, &file) {
        Ok(s) => s,
        Err(e) => {
            ctx.say(
                "todo",
                &format!(
                    "pi: could not back up {} ({e}); nothing was changed",
                    file.display()
                ),
            );
            return;
        }
    };
    servers.insert(SERVER.into(), want);
    let mut after = root.clone();
    after.insert("mcpServers".into(), Value::Object(servers));
    match ctx
        .fs
        .write(&file, pretty(&Value::Object(after)).as_bytes())
    {
        Ok(()) => {
            let note = saved
                .map(|p| format!("; the old file was backed up to {}", tilde(ctx, &p)))
                .unwrap_or_default();
            ctx.say(
                "fixed",
                &format!(
                    "pi: \"{SERVER}\" in ~/.pi/agent/mcp.json (timeout {PI_TIMEOUT_S} s, direct){note}"
                ),
            );
        }
        Err(e) => ctx.say(
            "todo",
            &format!("pi: writing {} failed ({e})", file.display()),
        ),
    }
}

/// Removes the `familiar-mac` entry from pi's mcp.json after a dated backup.
pub fn unregister_pi(ctx: &Ctx, dry: bool) {
    let file = ctx.pi_json();
    let before = match read_json(ctx, &file) {
        Ok(Some(v)) => v,
        Ok(None) => {
            ctx.say("ok", "pi: no ~/.pi/agent/mcp.json");
            return;
        }
        Err(e) => {
            ctx.say("todo", &format!("pi: {e}; nothing was changed"));
            return;
        }
    };
    let mut root = before.as_object().cloned().unwrap_or_default();
    let mut servers = root
        .get("mcpServers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if servers.remove(SERVER).is_none() {
        ctx.say("ok", &format!("pi: no \"{SERVER}\" entry"));
        return;
    }
    if dry {
        ctx.say(
            "fixed",
            &format!(
                "pi: would remove \"{SERVER}\" from ~/.pi/agent/mcp.json after a backup (dry run)"
            ),
        );
        return;
    }
    let saved = match backup(ctx, &file) {
        Ok(s) => s,
        Err(e) => {
            ctx.say(
                "todo",
                &format!("pi: could not back up ({e}); nothing was changed"),
            );
            return;
        }
    };
    root.insert("mcpServers".into(), Value::Object(servers));
    match ctx.fs.write(&file, pretty(&Value::Object(root)).as_bytes()) {
        Ok(()) => {
            let note = saved
                .map(|p| format!("; backed up to {}", tilde(ctx, &p)))
                .unwrap_or_default();
            ctx.say("fixed", &format!("pi: removed \"{SERVER}\"{note}"));
        }
        Err(e) => ctx.say(
            "todo",
            &format!("pi: writing {} failed ({e})", file.display()),
        ),
    }
}
