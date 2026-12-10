//! Putting the bundle in `~/Applications`, swapping it on update, and
//! starting it (DESIGN 14.2 steps 4 and 6, 14.3 steps 4 to 6).

use std::path::Path;
use std::time::Duration;

use crate::appstatus;
use crate::ctx::{Ctx, tool};
use crate::sys::Cmd;

/// How long setup waits for the Accessibility grant.
pub const GRANT_WAIT_S: u64 = 300;
/// How often it asks the app.
pub const GRANT_POLL_S: u64 = 2;
/// How often it prints that it is still waiting.
pub const GRANT_PROGRESS_S: u64 = 30;

fn ditto(ctx: &Ctx, from: &Path, to: &Path) -> Result<(), String> {
    let o = ctx.run(Cmd::new(tool::DITTO).arg(from).arg(to));
    if o.ok() {
        Ok(())
    } else {
        Err(format!(
            "ditto to {} failed: {}",
            to.display(),
            o.first_error_line()
        ))
    }
}

/// First install: `ditto` the built bundle to `~/Applications/Familiar for Mac.app`.
pub fn install_fresh(ctx: &Ctx, built: &Path) -> Result<(), String> {
    let dest = ctx.installed_app();
    if let Some(parent) = dest.parent() {
        ctx.fs
            .create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    ditto(ctx, built, &dest)
}

/// Replaces the installed bundle in one step: `ditto` to the staging folder
/// on the same volume, `renamex_np(staged, installed, RENAME_SWAP)`, then the
/// old copy (now at the staged path) goes to the Trash.
pub fn swap_install(ctx: &Ctx, built: &Path) -> Result<(), String> {
    let installed = ctx.installed_app();
    let staging = ctx.env.staging_dir();
    let staged = staging.join(
        installed
            .file_name()
            .ok_or("the installed path has no file name")?,
    );
    if ctx.fs.exists(&staged) {
        // A leftover from an interrupted update.
        ctx.trash.trash(&staged).map_err(|e| {
            format!(
                "cannot move the leftover {} to the Trash: {e}",
                staged.display()
            )
        })?;
    }
    ctx.fs
        .create_dir_all(&staging)
        .map_err(|e| format!("cannot create {}: {e}", staging.display()))?;
    ditto(ctx, built, &staged)?;
    ctx.fs.swap(&staged, &installed).map_err(|e| {
        format!(
            "swapping {} into place failed: {e}; the installed copy is unchanged",
            staged.display()
        )
    })?;
    let went = ctx.trash.trash(&staged).map_err(|e| {
        format!(
            "installed, but the old copy at {} could not go to the Trash: {e}",
            staged.display()
        )
    })?;
    let _ = ctx.fs.remove_empty_dir(&staging);
    let note = went
        .map(|p| format!(" ({})", p.display()))
        .unwrap_or_default();
    ctx.say(
        "fixed",
        &format!(
            "installed {} (swapped in place; the old copy is in the Trash{note})",
            installed.display()
        ),
    );
    Ok(())
}

/// Asks the running app to finish in-flight calls and quit (up to 10 s).
/// An error means the app may still be running (it did not quit in time, or
/// something answers on its socket that the helper could not talk to): the
/// caller must not replace the bundle, or the old copy keeps serving from the
/// Trash while the new one exits because the socket is taken.
pub fn quit_app(ctx: &Ctx) -> Result<(), String> {
    let helper = ctx.installed_helper();
    if !ctx.fs.exists(&helper) {
        return Ok(());
    }
    let o = ctx.run(Cmd::new(helper.to_string_lossy()).arg("quit"));
    if o.ok() {
        if o.stdout.contains("not running") {
            ctx.say("ok", "Familiar for Mac was not running");
        } else {
            ctx.say("ok", "asked Familiar for Mac to finish its calls and quit");
        }
        return Ok(());
    }
    let why = match o.first_error_line() {
        s if s.is_empty() => format!("familiar-mac quit exited with {}", o.code),
        s => s,
    };
    Err(format!("Familiar for Mac did not quit ({why})"))
}

/// `open -g -j -a <installed path>`: in the background, by path, never by id.
pub fn launch(ctx: &Ctx) -> Result<(), String> {
    let app = ctx.installed_app();
    let o = ctx.run(Cmd::new(tool::OPEN).args(["-g", "-j", "-a"]).arg(&app));
    if o.ok() {
        ctx.say(
            "ok",
            &format!("started {} in the background", app.display()),
        );
        Ok(())
    } else {
        Err(format!(
            "open -g -j -a '{}' failed: {}",
            app.display(),
            o.first_error_line()
        ))
    }
}

/// Waits up to `limit_s` for the app to report Accessibility, printing
/// progress. The answer always comes from the app.
pub fn wait_for_accessibility(ctx: &Ctx, limit_s: u64) -> bool {
    wait_for_accessibility_step(
        ctx,
        limit_s,
        crate::first_grant::wait_step(&crate::first_grant::Armed::NoTerminal),
    )
}

/// [`wait_for_accessibility`] with the step to print while it waits.
pub fn wait_for_accessibility_step(ctx: &Ctx, limit_s: u64, step: &str) -> bool {
    let helper = ctx.installed_helper();
    let start = ctx.clock.now();
    let mut next_note = GRANT_PROGRESS_S;
    let mut answered = false;
    let mut first = true;
    loop {
        if let Ok(st) = appstatus::query(ctx, &helper) {
            answered = true;
            if st.grants.is_some_and(|g| g.accessibility) {
                ctx.say("ok", "Accessibility: on (as Familiar for Mac reports it)");
                return true;
            }
        }
        if first {
            first = false;
            ctx.more(&format!(
                "waiting up to {} minutes for Accessibility: {step}",
                limit_s / 60
            ));
        }
        let waited = ctx.clock.now().saturating_sub(start);
        if waited >= limit_s {
            break;
        }
        if waited >= next_note {
            next_note += GRANT_PROGRESS_S;
            ctx.more(&format!(
                "still waiting for Accessibility ({waited} s of {limit_s} s){}",
                if answered {
                    ""
                } else {
                    "; the app has not answered yet"
                }
            ));
        }
        ctx.clock.sleep(Duration::from_secs(GRANT_POLL_S));
    }
    ctx.say(
        "todo",
        "Accessibility is not on yet: switch Familiar for Mac on in System Settings > Privacy & Security > Accessibility (not in that list? its menu bar icon, Permissions > Fix..., Grant), then run ./familiar-mac doctor",
    );
    false
}

/// Without a terminal (or with `--no-wait`): no wait. Gives the app a few
/// seconds to start, then asks it once; not on yet is a todo with `step`
/// ([`crate::first_grant::wait_step`], so a person whose start prompts is
/// not told to click Grant).
pub fn accessibility_now(ctx: &Ctx, step: &str) -> bool {
    let helper = ctx.installed_helper();
    let _ = wait_for_app(ctx, 10);
    if appstatus::query(ctx, &helper).is_ok_and(|st| st.grants.is_some_and(|g| g.accessibility)) {
        ctx.say("ok", "Accessibility: on (as Familiar for Mac reports it)");
        return true;
    }
    ctx.say(
        "todo",
        &format!("Accessibility is not on yet: {step}; ./familiar-mac doctor checks it"),
    );
    false
}

/// Waits up to `limit_s` for the app to answer at all (after a relaunch).
pub fn wait_for_app(ctx: &Ctx, limit_s: u64) -> bool {
    let helper = ctx.installed_helper();
    let start = ctx.clock.now();
    loop {
        if appstatus::query(ctx, &helper).is_ok() {
            return true;
        }
        if ctx.clock.now().saturating_sub(start) >= limit_s {
            return false;
        }
        ctx.clock.sleep(Duration::from_secs(1));
    }
}
