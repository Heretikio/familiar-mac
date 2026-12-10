//! The Familiar browser extension, from this side (DESIGN 14.2 step 8): find
//! its checkout, say whether it is set up, and offer to run its own
//! `familiar setup` (cloning it first when it is not on this Mac), and, at
//! the end of update, its `familiar update`. The browser product's setup and
//! update make the same offers the other way round.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::Opts;
use crate::ctx::{CHAINED_ENV, Ctx, tool};
use crate::register;
use crate::sys::Cmd;

/// Environment variable naming the browser checkout (tests, other layouts).
pub const DIR_ENV: &str = "FAMILIAR_DIR";
/// The browser product's MCP server name in Claude Code and pi.
pub const SERVER: &str = "familiar";
/// What the product is, for lines that say it is missing.
const WHAT: &str = "Familiar, the browser extension (agents use web pages through it)";

/// What was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The checkout, when one was found.
    pub dir: Option<PathBuf>,
    /// The clients whose `familiar` entry runs that checkout ("Claude Code", "pi").
    pub registered: Vec<String>,
}

/// A checkout counts when it has the `familiar` entry script and host/setup.js.
fn is_checkout(ctx: &Ctx, d: &Path) -> bool {
    ctx.fs.exists(&d.join("familiar")) && ctx.fs.exists(&d.join("host").join("setup.js"))
}

/// `<checkout>/host/mcp-server.js` in an entry's args -> `<checkout>`.
pub fn checkout_of(entry: &Value) -> Option<PathBuf> {
    entry
        .get("args")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find(|a| a.ends_with("/host/mcp-server.js"))
        .and_then(|a| Path::new(a).parent()?.parent().map(Path::to_path_buf))
}

/// The browser checkout: FAMILIAR_DIR, then the one Claude Code's or pi's
/// `familiar` entry runs, then `~/git/familiar`.
pub fn find(ctx: &Ctx) -> Found {
    let mut entries: Vec<(&str, PathBuf)> = Vec::new();
    for (client, file) in [("Claude Code", ctx.claude_json()), ("pi", ctx.pi_json())] {
        if let Ok(servers) = register::servers(ctx, &file)
            && let Some(dir) = servers.get(SERVER).and_then(checkout_of)
        {
            entries.push((client, dir));
        }
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    candidates.extend(ctx.browser_dir.clone());
    candidates.extend(entries.iter().map(|(_, d)| d.clone()));
    candidates.push(ctx.env.home.join("git").join("familiar"));
    let dir = candidates.into_iter().find(|d| is_checkout(ctx, d));
    let registered = match &dir {
        Some(d) => entries
            .iter()
            .filter(|(_, e)| same_dir(e, d))
            .map(|(c, _)| c.to_string())
            .collect(),
        None => Vec::new(),
    };
    Found { dir, registered }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    canon(a) == canon(b)
}

/// Where the browser product can be cloned from, guessed from this
/// checkout's remote: ".../familiar-mac.git" -> ".../familiar.git".
pub fn remote_from(url: &str) -> Option<String> {
    let u = url.trim().trim_end_matches('/');
    let stem = u.strip_suffix(".git").unwrap_or(u);
    stem.strip_suffix("familiar-mac")
        .filter(|head| head.ends_with('/') || head.ends_with(':'))
        .map(|head| format!("{head}familiar.git"))
}

fn origin_url(ctx: &Ctx, repo: &Path) -> Option<String> {
    let o = ctx.run(
        Cmd::new(tool::GIT)
            .arg("-C")
            .arg(repo)
            .args(["remote", "get-url", "origin"]),
    );
    o.ok().then(|| o.stdout.trim().to_string())
}

/// `<checkout>/familiar <args>`, run on this terminal (the person talks to
/// it), marked as chained so it does not offer this product back.
fn run_familiar(ctx: &Ctx, dir: &Path, args: &[&str]) -> crate::sys::Output {
    let cmd = dir.join("familiar");
    ctx.more(&format!("running {} {}", cmd.display(), args.join(" ")));
    ctx.run(
        Cmd::new(cmd.to_string_lossy())
            .args(args)
            .cwd(dir)
            .env(CHAINED_ENV, "1")
            .interactive(),
    )
}

/// The browser offer, the last step of setup. Set up already: one ok line.
/// Found but not set up: asks at a terminal (`--yes` or `--with-browser`:
/// no question) and runs its setup. Not on this Mac: the same question, and
/// yes clones it first, from the same host as this checkout's remote, into
/// `~/git/familiar`. No terminal and no `--yes`, or `can_act` false (a dry
/// run): the one command to run, nothing done. Started by the browser's own
/// setup (chained): nothing.
pub fn offer(ctx: &Ctx, repo: &Path, o: &Opts, can_act: bool) {
    if ctx.chained {
        return;
    }
    let found = find(ctx);
    let unasked = o.yes || o.with_browser;
    let dir = match found.dir {
        Some(dir) => {
            let cmd = dir.join("familiar");
            if !found.registered.is_empty() {
                ctx.say(
                    "ok",
                    &format!(
                        "browser: Familiar is set up from {} (registered with {}); its own check: {} doctor",
                        dir.display(),
                        found.registered.join(" and "),
                        cmd.display()
                    ),
                );
                return;
            }
            let later = format!(
                "browser: Familiar is in {} but not set up; set it up with: {} setup",
                dir.display(),
                cmd.display()
            );
            if !can_act {
                ctx.say("next", &later);
                return;
            }
            let go = unasked
                || (ctx.con.interactive()
                    && ctx.con.ask_yes(&format!(
                        "Familiar (the browser extension) is in {} but not set up. Set it up now? [Y/n] ",
                        dir.display()
                    )));
            if !go {
                ctx.say("next", &later);
                return;
            }
            dir
        }
        None => {
            let Some(from) = origin_url(ctx, repo).as_deref().and_then(remote_from) else {
                ctx.say(
                    "next",
                    &format!(
                        "browser: {WHAT} is not on this Mac, and this checkout's remote does not say where to clone it from. Clone it into ~/git/familiar, then run ./familiar setup there"
                    ),
                );
                return;
            };
            let one_command =
                format!("git clone {from} ~/git/familiar && ~/git/familiar/familiar setup");
            let later = format!("browser: {WHAT} is not on this Mac. To add it: {one_command}");
            if !can_act {
                ctx.say("next", &later);
                return;
            }
            let go = unasked
                || (ctx.con.interactive()
                    && ctx.con.ask_yes(&format!(
                        "Familiar (the browser extension) is not on this Mac. Clone it from {from} into ~/git/familiar and set it up? [Y/n] "
                    )));
            if !go {
                ctx.say("next", &later);
                return;
            }
            let target = ctx.env.home.join("git").join("familiar");
            if ctx
                .fs
                .read_dir(&target)
                .is_ok_and(|entries| !entries.is_empty())
            {
                ctx.say(
                    "todo",
                    &format!(
                        "browser: {} exists but is not a Familiar checkout; move it aside, then run setup again",
                        target.display()
                    ),
                );
                return;
            }
            ctx.more(&format!("cloning {from} into {}", target.display()));
            let out = ctx.run(
                Cmd::new(tool::GIT)
                    .arg("clone")
                    .arg(&from)
                    .arg(&target)
                    .interactive(),
            );
            if !out.ok() {
                ctx.say(
                    "todo",
                    &format!(
                        "browser: git clone ended with code {}; see its lines above, then run: {one_command}",
                        out.code
                    ),
                );
                return;
            }
            ctx.say(
                "fixed",
                &format!("browser: cloned Familiar into {}", target.display()),
            );
            target
        }
    };
    // The person said yes (or passed --yes): its setup does not ask again.
    let cmd = dir.join("familiar");
    let out = run_familiar(ctx, &dir, &["setup", "--yes"]);
    match out.code {
        0 => ctx.say("ok", "browser: its setup finished"),
        3 => ctx.say(
            "skip",
            &format!(
                "browser: its setup changed nothing; run {} setup when you want it",
                cmd.display()
            ),
        ),
        n => ctx.say(
            "todo",
            &format!(
                "browser: its setup ended with code {n} ({}); see its lines above, then run {} doctor",
                out.first_error_line(),
                cmd.display()
            ),
        ),
    }
}

/// The last step of update: when the browser product is set up from a
/// checkout on this Mac, offer to run its `familiar update` too (asked at a
/// terminal; `--yes`: no question; otherwise the command). Not set up, or
/// started by the browser's own update (chained): nothing.
pub fn offer_update(ctx: &Ctx, o: &Opts) {
    if ctx.chained {
        return;
    }
    let found = find(ctx);
    let Some(dir) = found.dir.filter(|_| !found.registered.is_empty()) else {
        return;
    };
    let cmd = dir.join("familiar");
    if o.dry_run {
        ctx.say(
            "fixed",
            &format!(
                "would {} the browser extension's update: {} update (dry run)",
                if o.yes { "run" } else { "offer to run" },
                cmd.display()
            ),
        );
        return;
    }
    let go = o.yes
        || (ctx.con.interactive()
            && ctx.con.ask_yes(&format!(
                "Familiar (the browser extension) is set up from {}. Run its update too? It pulls and reloads it in your browsers. [Y/n] ",
                dir.display()
            )));
    if !go {
        ctx.say(
            "next",
            &format!("browser: update it too with: {} update", cmd.display()),
        );
        return;
    }
    let mut args = vec!["update"];
    if o.yes {
        args.push("--yes");
    }
    let out = run_familiar(ctx, &dir, &args);
    if out.ok() {
        ctx.say("ok", "browser: its update finished");
    } else {
        ctx.say(
            "todo",
            &format!(
                "browser: its update ended with code {}; see its lines above, then run {} doctor",
                out.code,
                cmd.display()
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn remote_guess() {
        assert_eq!(
            remote_from("ssh://git@git.example.com/someone/familiar-mac.git").as_deref(),
            Some("ssh://git@git.example.com/someone/familiar.git")
        );
        assert_eq!(
            remote_from("git@host:me/familiar-mac").as_deref(),
            Some("git@host:me/familiar.git")
        );
        assert_eq!(remote_from("https://x/y/not-familiar-mac.git"), None);
        assert_eq!(remote_from("https://x/y/other.git"), None);
    }

    #[test]
    fn checkout_from_an_entry() {
        let e = json!({"command": "/opt/homebrew/bin/node", "args": ["/Users/x/git/familiar/host/mcp-server.js"]});
        assert_eq!(
            checkout_of(&e),
            Some(PathBuf::from("/Users/x/git/familiar"))
        );
        assert_eq!(checkout_of(&json!({"args": ["mcp"]})), None);
    }
}
