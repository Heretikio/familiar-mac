//! `familiar-mac setup` (DESIGN 14.2): one command from a fresh checkout to
//! a granted, registered, checked install. Safe to run again: each step is
//! checked first and only written when it differs.

use std::path::Path;

use crate::ctx::Ctx;
use crate::{
    EXIT_NOT_APPLIED, EXIT_USAGE, Opts, browser, buildinfo, confirm, doctor, dr, finish,
    first_grant, install, make, register,
};

/// The line setup ends with when everything is in place.
pub const NEXT_STEP: &str = "In Claude Code, ask: use familiar-mac to list my open apps";

pub fn plan(ctx: &Ctx, repo: &Path) -> Vec<String> {
    vec![
        format!(
            "build and sign Familiar for Mac from {} (a few minutes; it checks the tools first and never installs them)",
            repo.display()
        ),
        format!(
            "install it in {} and register it with Claude Code and pi (each file backed up first)",
            ctx.installed_app()
                .parent()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        ),
        "start it (macOS asks for Accessibility) and, at a terminal, wait while you switch it on"
            .into(),
        "check everything, then offer to set up the Familiar browser extension too".into(),
    ]
}

pub fn run(ctx: &Ctx, o: &Opts) -> i32 {
    let Some(repo) = o.repo.clone() else {
        ctx.say(
            "todo",
            "setup runs from the checkout: cd ~/git/familiar-mac && ./familiar-mac setup",
        );
        return EXIT_USAGE;
    };
    if !confirm(ctx, "setup", &plan(ctx, &repo), o) {
        return EXIT_NOT_APPLIED;
    }
    let dry = o.dry_run;

    // 1. Prerequisites; 2. identity.
    if !make::prerequisites(ctx) {
        return finish(ctx);
    }
    let Some(identity) = make::pick_identity(ctx, o.identity.as_deref()) else {
        return finish(ctx);
    };
    let helper = ctx.installed_helper();

    if dry {
        ctx.say(
            "fixed",
            "build: would run scripts/bundle.sh --variant prod (cargo build --release --workspace --bins, assemble, sign, verify) (dry run)",
        );
        ctx.say(
            "fixed",
            &format!(
                "install: would copy the bundle to {} and record {} (dry run)",
                ctx.installed_app().display(),
                ctx.build_json().display()
            ),
        );
        register::register_claude(ctx, &helper, true);
        register::register_pi(ctx, &helper, true);
        ctx.say("skip", "launch and grant: not in a dry run");
        browser::offer(ctx, &repo, o, false);
        ctx.say("dry", "nothing was changed.");
        return finish(ctx);
    }

    // 3. Build and sign.
    let built = match make::build_and_sign(ctx, &repo, &identity) {
        Ok(b) => b,
        Err(e) => {
            ctx.say("todo", &e);
            return finish(ctx);
        }
    };

    // The grants follow the signing requirement: same guard as update.
    let recorded = match buildinfo::read(ctx, &ctx.build_json()) {
        Ok(r) => r,
        Err(e) => {
            ctx.say(
                "todo",
                &format!("{e}; move it to the Trash if it is damaged, then run setup again"),
            );
            return finish(ctx);
        }
    };
    let guard = crate::ask_regrant(
        ctx,
        dr::guard(
            recorded.as_ref().map(|b| b.dr.as_str()),
            &built.dr,
            o.accept_regrant,
        ),
    );
    if let dr::Guard::Refused { message } = &guard {
        ctx.say("todo", &format!("not installed: {message}"));
        return finish(ctx);
    }

    // 4. Install and record.
    if ctx.fs.exists(&ctx.installed_app()) {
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
    } else {
        if let Err(e) = install::install_fresh(ctx, &built.app) {
            ctx.say("todo", &e);
            return finish(ctx);
        }
        ctx.say(
            "fixed",
            &format!("installed {}", ctx.installed_app().display()),
        );
    }
    let expiry = make::cert_expiry(ctx, &identity);
    let info = built.info(&identity, expiry.clone(), &repo, ctx.clock.now());
    match buildinfo::write(ctx, &ctx.build_json(), &info) {
        Ok(()) => ctx.say(
            "fixed",
            &format!(
                "recorded {} (identity name, certificate valid until {}, signing requirement)",
                ctx.build_json().display(),
                expiry.as_deref().unwrap_or("unknown")
            ),
        ),
        Err(e) => ctx.say(
            "todo",
            &format!("writing {} failed: {e}", ctx.build_json().display()),
        ),
    }
    if let dr::Guard::Regrant { rows } = &guard {
        ctx.say(
            "todo",
            "the signing requirement changed: switch these back on",
        );
        for r in rows {
            ctx.more(r);
        }
    }

    // 5. Register.
    register::register_claude(ctx, &helper, false);
    register::register_pi(ctx, &helper, false);

    // 6. Launch and, at a terminal, wait for the grant. A person at a
    // terminal gets the system prompt from the app's first start (the
    // marker), so only the switch is left. A script or an agent gets one
    // look and the step.
    let armed = first_grant::arm(ctx);
    if let first_grant::Armed::Failed(e) = &armed {
        ctx.say(
            "warn",
            &format!("{e}; click Grant in the Familiar for Mac window instead"),
        );
    }
    match install::launch(ctx) {
        Ok(()) if o.no_wait || !ctx.con.interactive() => {
            install::accessibility_now(ctx, first_grant::wait_step(&armed));
        }
        Ok(()) => {
            install::wait_for_accessibility_step(
                ctx,
                install::GRANT_WAIT_S,
                first_grant::wait_step(&armed),
            );
        }
        Err(e) => ctx.say("todo", &e),
    }

    // 7. Doctor and the next step; 8. the browser offer.
    let checks = doctor::checks(ctx, Some(&repo));
    let all_ok = doctor::report(ctx, &checks, false);
    if all_ok {
        ctx.say("next", NEXT_STEP);
    } else {
        ctx.say(
            "next",
            "fix the lines above, then run ./familiar-mac doctor",
        );
    }
    browser::offer(ctx, &repo, o, true);
    finish(ctx)
}
