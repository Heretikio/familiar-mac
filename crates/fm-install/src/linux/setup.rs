//! `familiar-desktop setup` (LINUX-VIABILITY 4.8): from a copied build to a
//! registered, checked install. Safe to run again: each step is checked
//! first and only written when it differs.
//!
//! It never enables a unit and leaves `toolkit-accessibility` as it is
//! (LINUX-SPIKES spike 3, provisional decision 11): doctor explains
//! `GNOME_ACCESSIBILITY=1` for Firefox instead.

use crate::ctx::Ctx;
use crate::{EXIT_NOT_APPLIED, Opts, finish};

use super::layout::{HELPER, Layout, SERVER, SOCKET_UNIT};
use super::probe::Session;
use super::{confirm, doctor, install, record, register, units};

/// The line setup ends with when everything is in place.
pub fn next_step() -> String {
    format!("In Claude Code, ask: use {SERVER} to list my open apps")
}

pub fn plan(l: &Layout) -> Vec<String> {
    vec![
        format!(
            "copy {HELPER} and its daemon from this build into {} (and link {})",
            l.tilde(&l.install_dir),
            l.tilde(&l.bin_link)
        ),
        format!(
            "write the systemd user units {SOCKET_UNIT} and .service in {} and start the socket (never enabled; the daemon starts on the first call)",
            l.tilde(&l.units_dir)
        ),
        format!("register \"{SERVER}\" with Claude Code and pi (each file backed up first)"),
        "leave the accessibility setting as it is, then check everything".into(),
    ]
}

pub fn run(ctx: &Ctx, s: &Session, l: &Layout, o: &Opts) -> i32 {
    super::ignored_options(ctx, o);
    let src = match install::find_source(ctx, s, o.repo.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            ctx.say("todo", &e);
            return finish(ctx);
        }
    };
    if !confirm(ctx, "setup", &plan(l), o) {
        return EXIT_NOT_APPLIED;
    }
    let dry = o.dry_run;
    let from_install = install::same_dir(&src, &l.install_dir);
    let (version, commit) = match install::source_version(ctx, &src) {
        Ok(v) => v,
        Err(e) => {
            ctx.say("todo", &e);
            return finish(ctx);
        }
    };
    ctx.say(
        "ok",
        &format!(
            "build: {HELPER} {version} (commit {commit}) in {}",
            src.display()
        ),
    );
    let previous = match record::read(ctx, l) {
        Ok(r) => r,
        Err(e) => {
            ctx.say(
                "todo",
                &format!("{e}; move it to the Trash if it is damaged, then run setup again"),
            );
            return finish(ctx);
        }
    };

    if dry {
        if from_install {
            ctx.say("ok", "install: this is the installed copy; nothing to copy");
        } else {
            ctx.say(
                "fixed",
                &format!(
                    "install: would copy the build into {} (dry run)",
                    l.tilde(&l.install_dir)
                ),
            );
        }
        install::link_bin(ctx, l, true);
        let _ = units::write(ctx, l, true);
        register::register_claude(ctx, l, true);
        register::register_pi(ctx, l, true);
        ctx.say("dry", "nothing was changed.");
        return finish(ctx);
    }

    // Folders this setup is about to create, so uninstall can leave the
    // home folder as it found it.
    let mut created_dirs = previous
        .as_ref()
        .map(|p| p.created_dirs.clone())
        .unwrap_or_default();
    for d in super::standard_dirs(l) {
        if !ctx.fs.exists(&d)
            && let Ok(rel) = d.strip_prefix(&l.home)
        {
            let rel = rel.display().to_string();
            if !created_dirs.contains(&rel) {
                created_dirs.push(rel);
            }
        }
    }

    // 1. The binaries.
    let placed = if from_install {
        ctx.say("ok", "install: this is the installed copy; nothing to copy");
        Ok(())
    } else if install::has_build(ctx, &l.install_dir) {
        if install::same_as_installed(ctx, l, &src) {
            ctx.say(
                "ok",
                &format!(
                    "install: {} already holds this build",
                    l.tilde(&l.install_dir)
                ),
            );
            Ok(())
        } else {
            if units::any_present(ctx, l)
                && let Err(e) = units::stop_both(ctx)
            {
                ctx.say(
                    "warn",
                    &format!("{e}; a daemon still running keeps the old build until it exits"),
                );
            }
            install::swap_install(ctx, l, &src)
        }
    } else {
        install::install_fresh(ctx, l, &src)
    };
    if let Err(e) = placed {
        ctx.say("todo", &e);
        return finish(ctx);
    }
    install::link_bin(ctx, l, false);

    // 2. The record (keeping what an earlier setup changed).
    let info = record::Installed {
        version,
        commit,
        source: src.display().to_string(),
        installed_at: crate::time::iso(ctx.clock.now()),
        toolkit_accessibility_changed: previous.is_some_and(|p| p.toolkit_accessibility_changed),
        created_dirs,
    };
    match record::write(ctx, l, &info) {
        Ok(()) => ctx.say("fixed", &format!("recorded {}", l.tilde(&l.build_json))),
        Err(e) => ctx.say("todo", &e),
    }

    // 3. The units; the socket is started, never enabled.
    match units::write(ctx, l, false) {
        Ok(n) => {
            if n > 0 {
                units::run_or_todo(ctx, &["daemon-reload"], "systemd reloaded the user units");
            }
            units::run_or_todo(
                ctx,
                &["start", SOCKET_UNIT],
                &format!("{SOCKET_UNIT} is listening"),
            );
        }
        Err(e) => ctx.say("todo", &e),
    }

    // 4. Register.
    register::register_claude(ctx, l, false);
    register::register_pi(ctx, l, false);

    // 5. The accessibility setting stays as it is; doctor and the next step.
    ctx.say(
        "ok",
        "toolkit-accessibility left as it is (GTK 4 and LibreOffice need nothing; Firefox needs GNOME_ACCESSIBILITY=1, see doctor)",
    );
    let checks = doctor::checks(ctx, s, l);
    if crate::doctor::report(ctx, &checks, false) {
        ctx.say("next", &next_step());
    } else {
        ctx.say(
            "next",
            &format!("fix the lines above, then run {HELPER} doctor"),
        );
    }
    finish(ctx)
}
