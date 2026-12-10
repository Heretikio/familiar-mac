//! `familiar-desktop uninstall`: stop the socket and the daemon, remove both
//! MCP entries (with backups), move the units, the install, the link, the
//! settings, logs and caches to the Trash, keep the audits unless `--purge`,
//! and switch `toolkit-accessibility` off again only if setup switched it on
//! (by default it does not, LINUX-SPIKES spike 3).

use std::path::Path;

use crate::ctx::Ctx;
use crate::uninstall::MAC_AUDIT_FILES;
use crate::{EXIT_NOT_APPLIED, Opts, finish};

use super::layout::{Layout, PRODUCT, SERVER, tool};
use super::{confirm, install, record, register, units};
use crate::sys::Cmd;

pub fn plan(ctx: &Ctx, l: &Layout, o: &Opts) -> Vec<String> {
    vec![
        "stop the socket and the daemon (it finishes its calls first)".into(),
        format!("remove \"{SERVER}\" from Claude Code and pi (each file backed up first)"),
        format!(
            "move the units, {}, {}, and the settings, logs and caches to the Trash",
            l.tilde(&l.install_dir),
            l.tilde(&l.bin_link)
        ),
        if o.purge {
            format!(
                "move this product's audit files in {} to the Trash (--purge; the browser's stay)",
                l.tilde(&ctx.env.audit_root())
            )
        } else {
            format!("keep the audits in {}", l.tilde(&ctx.env.audit_root()))
        },
        "switch toolkit-accessibility off again only if setup switched it on".into(),
    ]
}

fn trash_path(ctx: &Ctx, l: &Layout, p: &Path, what: &str, dry: bool) -> bool {
    if !ctx.fs.exists(p) {
        ctx.say("ok", &format!("{what}: {} is not there", l.tilde(p)));
        return false;
    }
    if dry {
        ctx.say(
            "fixed",
            &format!("{what}: would move {} to the Trash (dry run)", l.tilde(p)),
        );
        return false;
    }
    match ctx.trash.trash(p) {
        Ok(_) => {
            ctx.say(
                "fixed",
                &format!("{what}: moved {} to the Trash", l.tilde(p)),
            );
            true
        }
        Err(e) => {
            ctx.say(
                "todo",
                &format!(
                    "{what}: could not move {} to the Trash ({e}); move it yourself",
                    l.tilde(p)
                ),
            );
            false
        }
    }
}

pub fn run(ctx: &Ctx, l: &Layout, o: &Opts) -> i32 {
    super::ignored_options(ctx, o);
    if !confirm(ctx, "uninstall", &plan(ctx, l, o), o) {
        return EXIT_NOT_APPLIED;
    }
    let dry = o.dry_run;
    // Read before the settings folder goes to the Trash.
    let rec = record::read(ctx, l).ok().flatten();

    // 1. Stop.
    if units::any_present(ctx, l) {
        if dry {
            ctx.say("fixed", "would stop the socket and the daemon (dry run)");
        } else {
            match units::stop_both(ctx) {
                Ok(()) => ctx.say("ok", &format!("stopped {PRODUCT} (socket and daemon)")),
                Err(e) => ctx.say(
                    "todo",
                    &format!("{e}: the daemon may keep running until you log out"),
                ),
            }
        }
    }

    // 2. The MCP entries.
    register::unregister_claude(ctx, l, dry);
    register::unregister_pi(ctx, l, dry);

    // 3. The accessibility setting: only what setup changed.
    if rec
        .as_ref()
        .is_some_and(|r| r.toolkit_accessibility_changed)
    {
        if dry {
            ctx.say(
                "fixed",
                "would switch toolkit-accessibility off again, as it was before setup (dry run)",
            );
        } else {
            let r = ctx.run(Cmd::new(tool::GSETTINGS).args([
                "set",
                "org.gnome.desktop.interface",
                "toolkit-accessibility",
                "false",
            ]));
            if r.ok() {
                ctx.say(
                    "fixed",
                    "switched toolkit-accessibility off again, as it was before setup",
                );
            } else {
                ctx.say(
                    "todo",
                    &format!("switching toolkit-accessibility off failed ({}); run: gsettings set org.gnome.desktop.interface toolkit-accessibility false", r.first_error_line()),
                );
            }
        }
    } else {
        ctx.say(
            "ok",
            "toolkit-accessibility left as it is (setup did not change it)",
        );
    }

    // 4. Units, link, install, staging leftovers.
    let mut units_gone = false;
    for (name, _) in units::UNITS {
        units_gone |= trash_path(ctx, l, &l.unit(name), &format!("unit {name}"), dry);
    }
    if units_gone {
        units::run_or_todo(ctx, &["daemon-reload"], "systemd reloaded the user units");
    }
    match install::link_state(l) {
        install::Link::Ours => {
            trash_path(ctx, l, &l.bin_link, "link", dry);
        }
        install::Link::Missing => {}
        install::Link::Other(what) => ctx.say(
            "ok",
            &format!(
                "{} is {what}, not Familiar's link: left alone",
                l.tilde(&l.bin_link)
            ),
        ),
    }
    trash_path(ctx, l, &l.install_dir, "install", dry);
    if ctx.fs.exists(&l.staging_dir) {
        trash_path(ctx, l, &l.staging_dir, "update staging folder", dry);
    }

    // 5. Settings, logs, caches; their shared parents only when empty.
    trash_path(ctx, l, &l.config_dir, "settings", dry);
    trash_path(ctx, l, &l.logs_dir, "logs", dry);
    trash_path(ctx, l, &l.cache_dir, "caches", dry);

    // 6. Audits.
    let audits = ctx.env.audit_root();
    if o.purge {
        let mut n = 0;
        for s in ctx
            .fs
            .read_dir(&audits)
            .unwrap_or_default()
            .iter()
            .filter(|s| ctx.fs.is_dir(s))
        {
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
                "audits: {} {n} audit file(s) of {PRODUCT} in {} to the Trash; the browser's files stay{}",
                if dry { "would move" } else { "moved" },
                l.tilde(&audits),
                if dry { " (dry run)" } else { "" }
            ),
        );
    } else {
        ctx.say(
            "ok",
            &format!(
                "audits kept in {} (uninstall --purge moves them to the Trash)",
                l.tilde(&audits)
            ),
        );
    }

    if !dry {
        // Empty folders only: shared with the browser product and other apps.
        let familiar = |p: &Path| p.parent().map(Path::to_path_buf);
        for p in [
            familiar(&l.config_dir),
            familiar(&l.logs_dir),
            familiar(&l.cache_dir),
        ]
        .into_iter()
        .flatten()
        .chain(l.socket.parent().map(Path::to_path_buf))
        {
            if ctx.fs.is_dir(&p) && ctx.fs.read_dir(&p).is_ok_and(|v| v.is_empty()) {
                let _ = ctx.fs.remove_empty_dir(&p);
            }
        }
        // Folders setup created, deepest first, when they are empty.
        let mut created: Vec<std::path::PathBuf> = rec
            .as_ref()
            .map(|r| r.created_dirs.iter().map(|d| l.home.join(d)).collect())
            .unwrap_or_default();
        created.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        for p in created {
            if p.starts_with(&l.home)
                && ctx.fs.is_dir(&p)
                && ctx.fs.read_dir(&p).is_ok_and(|v| v.is_empty())
            {
                let _ = ctx.fs.remove_empty_dir(&p);
            }
        }
    }
    if dry {
        ctx.say("dry", "nothing was changed.");
    }
    finish(ctx)
}
