//! `familiar-mac uninstall` (DESIGN 14.5): quit the app, remove both MCP
//! entries (with backups), move the bundle and `~/.config/familiar/mac` to
//! the Trash, keep the audits unless `--purge`, and print the two `tccutil`
//! commands for the person to run themselves.

use fm_proto::paths::Variant;

use crate::ctx::Ctx;
use crate::{EXIT_NOT_APPLIED, Opts, confirm, finish, install, register};

/// Files the Mac app writes into each audit session folder (the browser's
/// files in the same folders are never touched).
pub const MAC_AUDIT_FILES: &[&str] = &["mac-session.json", "mac-actions.jsonl"];

/// The commands that clear the grants; uninstall only prints them.
pub fn tccutil_lines() -> Vec<String> {
    ["Accessibility", "ScreenCapture"]
        .iter()
        .map(|s| format!("tccutil reset {s} {}", Variant::Prod.bundle_id()))
        .collect()
}

pub fn plan(ctx: &Ctx, o: &Opts) -> Vec<String> {
    vec![
        "ask Familiar for Mac to finish its calls and quit".into(),
        "remove \"familiar-mac\" from Claude Code and pi (each file backed up first)".into(),
        format!("move {} to the Trash", ctx.installed_app().display()),
        format!(
            "move {} (settings, build.json) to the Trash",
            ctx.env.config_dir(Variant::Prod).display()
        ),
        if o.purge {
            format!(
                "move the Mac audit files in {} to the Trash (--purge; the browser's stay)",
                ctx.env.audit_root().display()
            )
        } else {
            format!("keep the audits in {}", ctx.env.audit_root().display())
        },
        "print the tccutil commands that clear the grants, for you to run".into(),
    ]
}

fn trash_path(ctx: &Ctx, p: &std::path::Path, what: &str, dry: bool) {
    if !ctx.fs.exists(p) {
        ctx.say("ok", &format!("{what}: {} is not there", p.display()));
        return;
    }
    if dry {
        ctx.say(
            "fixed",
            &format!("{what}: would move {} to the Trash (dry run)", p.display()),
        );
        return;
    }
    match ctx.trash.trash(p) {
        Ok(_) => ctx.say(
            "fixed",
            &format!("{what}: moved {} to the Trash", p.display()),
        ),
        Err(e) => ctx.say(
            "todo",
            &format!(
                "{what}: could not move {} to the Trash ({e}); move it yourself",
                p.display()
            ),
        ),
    }
}

pub fn run(ctx: &Ctx, o: &Opts) -> i32 {
    if !confirm(ctx, "uninstall", &plan(ctx, o), o) {
        return EXIT_NOT_APPLIED;
    }
    let dry = o.dry_run;
    if dry {
        if ctx.fs.exists(&ctx.installed_helper()) {
            ctx.say("fixed", "would ask Familiar for Mac to quit (dry run)");
        }
    } else {
        if let Err(e) = install::quit_app(ctx) {
            ctx.say(
                "todo",
                &format!(
                    "{e}: it keeps running from the Trash until you quit it from its menu bar icon"
                ),
            );
        }
    }
    register::unregister_claude(ctx, dry);
    register::unregister_pi(ctx, dry);
    ctx.say("skip", "start at login: not used before M4");
    trash_path(ctx, &ctx.installed_app(), "app", dry);
    let staging = ctx.env.staging_dir();
    if ctx.fs.exists(&staging) {
        trash_path(ctx, &staging, "update staging folder", dry);
    }
    trash_path(ctx, &ctx.env.config_dir(Variant::Prod), "settings", dry);

    let audits = ctx.env.audit_root();
    if o.purge {
        let sessions = ctx.fs.read_dir(&audits).unwrap_or_default();
        let mut n = 0;
        for s in sessions.iter().filter(|s| ctx.fs.is_dir(s)) {
            for f in MAC_AUDIT_FILES {
                let p = s.join(f);
                if ctx.fs.exists(&p) {
                    n += 1;
                    if !dry && let Err(e) = ctx.trash.trash(&p) {
                        ctx.say(
                            "todo",
                            &format!("audit: could not move {} to the Trash ({e})", p.display()),
                        );
                    }
                }
            }
        }
        ctx.say(
            "fixed",
            &format!(
                "audits: {} {n} Mac audit file(s) in {} to the Trash; the browser's files stay{}",
                if dry { "would move" } else { "moved" },
                audits.display(),
                if dry { " (dry run)" } else { "" }
            ),
        );
    } else {
        ctx.say(
            "ok",
            &format!(
                "audits kept in {} (uninstall --purge moves the Mac audit files to the Trash)",
                audits.display()
            ),
        );
    }

    ctx.say("next", "to clear the grants as well, run these yourself:");
    for l in tccutil_lines() {
        ctx.more(&l);
    }
    if dry {
        ctx.say("dry", "nothing was changed.");
    }
    finish(ctx)
}
