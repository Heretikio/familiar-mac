//! `familiar-desktop update` (LINUX-VIABILITY 4.8): install a newer copied
//! build over the installed one. Run it from the new build's folder (or name
//! it with `--repo`). It stops the socket and the daemon (which finishes its
//! calls in flight), swaps the folder in one step, refreshes the units,
//! starts the socket again and runs doctor. Settings in
//! `~/.config/familiar/linux` are not touched; there is no grant to keep.

use crate::ctx::Ctx;
use crate::{Opts, finish};

use super::layout::{HELPER, Layout, SOCKET_UNIT};
use super::probe::Session;
use super::{doctor, install, record, units};

pub fn run(ctx: &Ctx, s: &Session, l: &Layout, o: &Opts) -> i32 {
    super::ignored_options(ctx, o);
    let recorded = match record::read(ctx, l) {
        Ok(r) => r,
        Err(e) => {
            ctx.say(
                "todo",
                &format!("{e}; run {HELPER} setup to record it again"),
            );
            return finish(ctx);
        }
    };
    if !install::has_build(ctx, &l.install_dir) {
        ctx.say(
            "todo",
            &format!(
                "nothing is installed in {}: run {HELPER} setup first",
                l.tilde(&l.install_dir)
            ),
        );
        return finish(ctx);
    }
    let src = match install::find_source(ctx, s, o.repo.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            ctx.say("todo", &e);
            return finish(ctx);
        }
    };
    if install::same_dir(&src, &l.install_dir) {
        ctx.say(
            "todo",
            &format!("this is the installed copy: run update from the new build's folder (for example ~/familiar-build/{HELPER} update)"),
        );
        return finish(ctx);
    }
    let (version, commit) = match install::source_version(ctx, &src) {
        Ok(v) => v,
        Err(e) => {
            ctx.say("todo", &e);
            return finish(ctx);
        }
    };
    let was = recorded
        .as_ref()
        .map(|r| format!("{} (commit {})", r.version, r.commit))
        .unwrap_or_else(|| "an unrecorded build".into());
    let unchanged = install::same_as_installed(ctx, l, &src);
    if o.dry_run {
        ctx.say("dry", "a dry run: nothing is written.");
        if unchanged {
            ctx.say(
                "ok",
                &format!("already installed: {version} (commit {commit})"),
            );
        } else {
            ctx.say(
                "fixed",
                &format!("would stop {SOCKET_UNIT} and the daemon, swap in {version} (commit {commit}) over {was}, and start the socket again (dry run)"),
            );
        }
        let _ = units::write(ctx, l, true);
        ctx.say("dry", "nothing was changed.");
        return finish(ctx);
    }

    let present = units::any_present(ctx, l);
    if unchanged {
        ctx.say(
            "ok",
            &format!("already installed: {version} (commit {commit})"),
        );
    } else {
        if present && let Err(e) = units::stop_both(ctx) {
            ctx.say(
                "warn",
                &format!("{e}; a daemon still running keeps the old build until it exits"),
            );
        }
        if let Err(e) = install::swap_install(ctx, l, &src) {
            ctx.say("todo", &e);
            if present {
                units::run_or_todo(
                    ctx,
                    &["start", SOCKET_UNIT],
                    &format!("{SOCKET_UNIT} is listening again"),
                );
            }
            return finish(ctx);
        }
        ctx.say(
            "ok",
            &format!("updated from {was} to {version} (commit {commit})"),
        );
    }
    let info = record::Installed {
        version,
        commit,
        source: src.display().to_string(),
        installed_at: crate::time::iso(ctx.clock.now()),
        toolkit_accessibility_changed: recorded
            .as_ref()
            .is_some_and(|r| r.toolkit_accessibility_changed),
        created_dirs: recorded.map(|r| r.created_dirs).unwrap_or_default(),
    };
    if let Err(e) = record::write(ctx, l, &info) {
        ctx.say("todo", &e);
    }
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
    let checks = doctor::checks(ctx, s, l);
    crate::doctor::report(ctx, &checks, false);
    finish(ctx)
}
