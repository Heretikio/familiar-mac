//! `familiar-mac update` (DESIGN 14.3): pull, build and sign, check the
//! signing requirement, drain the app, swap the bundle in one step, relaunch,
//! doctor and selftest, then offer the browser product's update.

use std::path::{Path, PathBuf};

use crate::ctx::{Ctx, tool};
use crate::sys::Cmd;
use crate::{Opts, browser, buildinfo, doctor, dr, finish, install, make};

/// How long update waits for the relaunched app to answer.
pub const RELAUNCH_WAIT_S: u64 = 15;

/// Refuses when tracked files have local changes; says how to proceed.
pub fn check_clean(ctx: &Ctx, repo: &Path) -> Result<(), String> {
    let s = ctx.run(Cmd::new(tool::GIT).arg("-C").arg(repo).args([
        "status",
        "--porcelain",
        "--untracked-files=no",
    ]));
    if !s.ok() {
        return Err(format!(
            "{} is not a git checkout ({})",
            repo.display(),
            s.first_error_line()
        ));
    }
    let changed: Vec<&str> = s.stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    if changed.is_empty() {
        return Ok(());
    }
    let shown: Vec<String> = changed
        .iter()
        .take(5)
        .map(|l| l.trim().to_string())
        .collect();
    Err(format!(
        "{} has local changes ({}{}); nothing was pulled. Commit them, or set them aside with: git -C '{}' stash, then run update again",
        repo.display(),
        shown.join(", "),
        if changed.len() > 5 { ", ..." } else { "" },
        repo.display()
    ))
}

/// `git pull --ff-only`; a diverged checkout is refused with the way out.
pub fn pull(ctx: &Ctx, repo: &Path) -> Result<String, String> {
    let p = ctx.run(
        Cmd::new(tool::GIT)
            .arg("-C")
            .arg(repo)
            .args(["pull", "--ff-only"]),
    );
    if p.ok() {
        let first = p
            .stdout
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("done")
            .to_string();
        return Ok(first);
    }
    Err(format!(
        "git pull --ff-only failed ({}); nothing was changed. If this checkout has commits of its own, it has diverged from origin: rebase them with git -C '{}' pull --rebase (or move them to a branch), then run update again",
        p.first_error_line(),
        repo.display()
    ))
}

pub fn run(ctx: &Ctx, o: &Opts) -> i32 {
    let recorded = match buildinfo::read(ctx, &ctx.build_json()) {
        Ok(r) => r,
        Err(e) => {
            ctx.say(
                "todo",
                &format!("{e}; run ./familiar-mac setup to record it again"),
            );
            return finish(ctx);
        }
    };
    let repo: Option<PathBuf> = o.repo.clone().or_else(|| {
        recorded
            .as_ref()
            .map(|b| PathBuf::from(&b.checkout))
            .filter(|p| !p.as_os_str().is_empty())
    });
    let Some(repo) = repo else {
        ctx.say(
            "todo",
            "no checkout known: run update from it (cd ~/git/familiar-mac && ./familiar-mac update)",
        );
        return finish(ctx);
    };
    if !ctx.fs.exists(&ctx.installed_app()) {
        ctx.say(
            "todo",
            "Familiar for Mac is not installed: run ./familiar-mac setup first",
        );
        return finish(ctx);
    }

    // 1. Pull.
    if let Err(e) = check_clean(ctx, &repo) {
        ctx.say("todo", &e);
        return finish(ctx);
    }
    if o.dry_run {
        ctx.say(
            "dry",
            "a dry run: update would pull, build, check the signing requirement, swap the bundle and relaunch; nothing is written.",
        );
        ctx.say(
            "fixed",
            &format!(
                "would run git -C '{}' pull --ff-only (dry run)",
                repo.display()
            ),
        );
        browser::offer_update(ctx, o);
        ctx.say("dry", "nothing was changed.");
        return finish(ctx);
    }
    match pull(ctx, &repo) {
        Ok(line) => ctx.say("ok", &format!("git pull --ff-only: {line}")),
        Err(e) => {
            ctx.say("todo", &e);
            return finish(ctx);
        }
    }

    // 2. Build and sign with the recorded identity (or --identity).
    let wanted = o
        .identity
        .clone()
        .or_else(|| recorded.as_ref().map(|b| b.identity.clone()))
        .filter(|s| !s.is_empty());
    let Some(identity) = make::pick_identity(ctx, wanted.as_deref()) else {
        return finish(ctx);
    };
    let built = match make::build_and_sign(ctx, &repo, &identity) {
        Ok(b) => b,
        Err(e) => {
            ctx.say("todo", &e);
            return finish(ctx);
        }
    };

    // 3. The signing-requirement guard.
    let guard = crate::ask_regrant(
        ctx,
        dr::guard(
            recorded.as_ref().map(|b| b.dr.as_str()),
            &built.dr,
            o.accept_regrant,
        ),
    );
    match &guard {
        dr::Guard::Refused { message } => {
            ctx.say("todo", &format!("not installed: {message}"));
            return finish(ctx);
        }
        dr::Guard::Same => ctx.say("ok", "signing requirement unchanged: the grants carry over"),
        dr::Guard::First => ctx.say(
            "ok",
            "no signing requirement recorded before; recording this one",
        ),
        dr::Guard::Regrant { .. } => ctx.say(
            "ok",
            "signing requirement changed; installing anyway, as you chose",
        ),
    }

    // 4. Drain; 5. swap.
    if let Err(e) = install::quit_app(ctx) {
        ctx.say(
            "todo",
            &format!("{e}, so nothing was replaced: quit it from its menu bar icon, then run this command again"),
        );
        return finish(ctx);
    }
    if let Err(e) = install::swap_install(ctx, &built.app) {
        ctx.say("todo", &e);
        return finish(ctx);
    }
    let expiry = make::cert_expiry(ctx, &identity)
        .or_else(|| recorded.as_ref().and_then(|b| b.cert_expiry.clone()));
    let info = built.info(&identity, expiry, &repo, ctx.clock.now());
    if let Err(e) = buildinfo::write(ctx, &ctx.build_json(), &info) {
        ctx.say(
            "todo",
            &format!("writing {} failed: {e}", ctx.build_json().display()),
        );
    }
    if let dr::Guard::Regrant { rows } = &guard {
        ctx.say("todo", "switch these back on for the new signature:");
        for r in rows {
            ctx.more(r);
        }
    }

    // 6. Relaunch; 7. doctor and selftest.
    if let Err(e) = install::launch(ctx) {
        ctx.say("todo", &e);
        return finish(ctx);
    }
    if !install::wait_for_app(ctx, RELAUNCH_WAIT_S) {
        ctx.say(
            "todo",
            &format!("the app did not answer within {RELAUNCH_WAIT_S} s of the relaunch"),
        );
    }
    let checks = doctor::checks(ctx, Some(&repo));
    doctor::report(ctx, &checks, false);
    let helper = ctx.installed_helper();
    let st = ctx.run(Cmd::new(helper.to_string_lossy()).arg("selftest"));
    if st.ok() {
        ctx.say("ok", "selftest passed (background only)");
    } else {
        ctx.say(
            "todo",
            &format!(
                "selftest failed: {}; run familiar-mac selftest for details",
                st.first_error_line()
            ),
        );
    }

    // 8. The browser product's update, when it is set up on this Mac.
    browser::offer_update(ctx, o);
    finish(ctx)
}
