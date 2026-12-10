//! The MCP entries for Claude Code and pi on Linux: the same files, rules
//! and backups as the Mac ([`crate::register`]: `claude mcp add-json` and
//! `claude mcp remove` for `~/.claude.json`, a hand merge of
//! `~/.pi/agent/mcp.json`), under the server name `familiar-desktop`
//! (provisional decision 10) and only ever for the installed helper.

use std::path::Path;

use serde_json::{Value, json};

use crate::ctx::Ctx;
use crate::register::{
    CLAUDE_TIMEOUT_MS, PI_TIMEOUT_S, backup, claude_entry_json, claude_entry_ok, pi_entry,
    pi_entry_ok, servers,
};
use crate::sys::Cmd;

use super::layout::{Layout, SERVER};

/// pi's one-line description of the server on Linux.
pub const PI_DESCRIPTION: &str = "Familiar for Linux: operate the desktop's own apps (windows, buttons, fields, menus) through accessibility.";

fn refuse_other(l: &Layout, helper: &Path) -> Result<(), String> {
    if helper == l.helper {
        Ok(())
    } else {
        Err(format!(
            "refusing to register {}: only the installed copy {} is registered",
            helper.display(),
            l.helper.display()
        ))
    }
}

fn add_args(helper: &Path) -> Vec<String> {
    ["mcp", "add-json", "--scope", "user", SERVER]
        .iter()
        .map(|s| s.to_string())
        .chain([claude_entry_json(helper)])
        .collect()
}

fn remove_args() -> Vec<String> {
    ["mcp", "remove", "--scope", "user", SERVER]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

fn add_line(helper: &Path) -> String {
    format!(
        "claude mcp add-json --scope user {SERVER} '{}'",
        claude_entry_json(helper)
    )
}

/// The user-scope `familiar-desktop` entry in `~/.claude.json`.
pub fn claude_entry(ctx: &Ctx) -> Result<Option<Value>, String> {
    Ok(servers(ctx, &ctx.claude_json())?.remove(SERVER))
}

/// The `familiar-desktop` entry in `~/.pi/agent/mcp.json`.
pub fn pi_entry_now(ctx: &Ctx) -> Result<Option<Value>, String> {
    Ok(servers(ctx, &ctx.pi_json())?.remove(SERVER))
}

/// Registers the installed helper with Claude Code (user scope) after a
/// dated backup of `~/.claude.json`, replacing an older entry.
pub fn register_claude(ctx: &Ctx, l: &Layout, dry: bool) {
    let helper = &l.helper;
    if let Err(e) = refuse_other(l, helper) {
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
    let secs = CLAUDE_TIMEOUT_MS / 1000;
    if dry {
        ctx.say(
            "fixed",
            &format!("Claude Code: would register \"{SERVER}\" (user scope, timeout {secs} s) after backing up ~/.claude.json (dry run)"),
        );
        return;
    }
    let saved = match backup(ctx, &ctx.claude_json()) {
        Ok(s) => s,
        Err(e) => {
            ctx.say(
                "todo",
                &format!("Claude Code: could not back up ~/.claude.json ({e}); nothing was changed. Run: {}", add_line(helper)),
            );
            return;
        }
    };
    if existing.is_some() {
        let r = ctx.run(Cmd::new(claude.to_string_lossy()).args(remove_args()));
        if !r.ok() {
            ctx.say(
                "todo",
                &format!("Claude Code: removing the old \"{SERVER}\" entry failed ({}); run: claude mcp remove --scope user {SERVER}, then setup again", r.first_error_line()),
            );
            return;
        }
    }
    let r = ctx.run(Cmd::new(claude.to_string_lossy()).args(add_args(helper)));
    if !r.ok() {
        ctx.say(
            "todo",
            &format!(
                "Claude Code: registering failed ({}); run: {}",
                r.first_error_line(),
                add_line(helper)
            ),
        );
        return;
    }
    let note = saved
        .map(|p| format!("; the old file was backed up to {}", l.tilde(&p)))
        .unwrap_or_default();
    ctx.say(
        "fixed",
        &format!("Claude Code: registered \"{SERVER}\" (user scope, timeout {secs} s){note}"),
    );
}

/// Removes the Claude Code entry after a dated backup.
pub fn unregister_claude(ctx: &Ctx, l: &Layout, dry: bool) {
    match claude_entry(ctx) {
        Ok(Some(_)) => {}
        Ok(None) => {
            ctx.say("ok", &format!("Claude Code: no \"{SERVER}\" entry"));
            return;
        }
        Err(e) => {
            ctx.say("todo", &format!("Claude Code: {e}; nothing was changed"));
            return;
        }
    }
    let Some(claude) = ctx.claude.clone() else {
        ctx.say(
            "todo",
            &format!("Claude Code: the claude command was not found; run: claude mcp remove --scope user {SERVER}"),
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
    let r = ctx.run(Cmd::new(claude.to_string_lossy()).args(remove_args()));
    if r.ok() {
        let note = saved
            .map(|p| format!("; backed up to {}", l.tilde(&p)))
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

fn pretty(v: &Value) -> String {
    let mut s = serde_json::to_string_pretty(v).expect("JSON value serializes");
    s.push('\n');
    s
}

fn read_root(ctx: &Ctx, file: &Path) -> Result<Option<serde_json::Map<String, Value>>, String> {
    if !ctx.fs.exists(file) {
        return Ok(None);
    }
    let text = ctx
        .read_string(file)
        .ok_or_else(|| format!("cannot read {}", file.display()))?;
    let v: Value = serde_json::from_str(&text)
        .map_err(|e| format!("{} is not valid JSON ({e})", file.display()))?;
    match v {
        Value::Object(m) => Ok(Some(m)),
        _ => Err(format!("{} is not a JSON object", file.display())),
    }
}

/// The entry setup wants: [`pi_entry`] (keeping other keys, a longer
/// timeout and the person's own description) with the Linux description.
pub fn wanted_pi_entry(existing: Option<&Value>, helper: &Path) -> Value {
    let seeded;
    let base = match existing {
        Some(e) => Some(e),
        None => {
            seeded = json!({"description": PI_DESCRIPTION});
            Some(&seeded)
        }
    };
    pi_entry(base, helper)
}

/// Merges the `familiar-desktop` entry into pi's mcp.json after a backup.
pub fn register_pi(ctx: &Ctx, l: &Layout, dry: bool) {
    let helper = &l.helper;
    if let Err(e) = refuse_other(l, helper) {
        ctx.say("todo", &format!("pi: {e}"));
        return;
    }
    if !ctx.fs.is_dir(&ctx.pi_dir()) {
        ctx.say("skip", "pi: ~/.pi/agent does not exist");
        return;
    }
    let file = ctx.pi_json();
    let root = match read_root(ctx, &file) {
        Ok(r) => r.unwrap_or_default(),
        Err(e) => {
            ctx.say(
                "todo",
                &format!("pi: {e}; fix the file, then run setup again"),
            );
            return;
        }
    };
    let mut servers = root
        .get("mcpServers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let want = wanted_pi_entry(servers.get(SERVER), helper);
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
            &format!("pi: would add \"{SERVER}\" to ~/.pi/agent/mcp.json (timeout {PI_TIMEOUT_S} s, direct) after a backup (dry run)"),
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
    let mut after = root;
    after.insert("mcpServers".into(), Value::Object(servers));
    match ctx
        .fs
        .write(&file, pretty(&Value::Object(after)).as_bytes())
    {
        Ok(()) => {
            let note = saved
                .map(|p| format!("; the old file was backed up to {}", l.tilde(&p)))
                .unwrap_or_default();
            ctx.say(
                "fixed",
                &format!("pi: \"{SERVER}\" in ~/.pi/agent/mcp.json (timeout {PI_TIMEOUT_S} s, direct){note}"),
            );
        }
        Err(e) => ctx.say(
            "todo",
            &format!("pi: writing {} failed ({e})", file.display()),
        ),
    }
}

/// Removes the `familiar-desktop` entry from pi's mcp.json after a backup.
pub fn unregister_pi(ctx: &Ctx, l: &Layout, dry: bool) {
    let file = ctx.pi_json();
    let mut root = match read_root(ctx, &file) {
        Ok(Some(r)) => r,
        Ok(None) => {
            ctx.say("ok", "pi: no ~/.pi/agent/mcp.json");
            return;
        }
        Err(e) => {
            ctx.say("todo", &format!("pi: {e}; nothing was changed"));
            return;
        }
    };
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
                .map(|p| format!("; backed up to {}", l.tilde(&p)))
                .unwrap_or_default();
            ctx.say("fixed", &format!("pi: removed \"{SERVER}\"{note}"));
        }
        Err(e) => ctx.say(
            "todo",
            &format!("pi: writing {} failed ({e})", file.display()),
        ),
    }
}

/// Doctor: whether a client entry is what setup writes.
pub fn claude_ok(ctx: &Ctx, l: &Layout) -> Result<Option<bool>, String> {
    Ok(claude_entry(ctx)?.map(|e| claude_entry_ok(&e, &l.helper)))
}

/// Doctor: whether the pi entry is what setup writes.
pub fn pi_ok(ctx: &Ctx, l: &Layout) -> Result<Option<bool>, String> {
    Ok(pi_entry_now(ctx)?.map(|e| pi_entry_ok(&e, &l.helper)))
}
