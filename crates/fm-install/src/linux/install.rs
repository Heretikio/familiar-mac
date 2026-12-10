//! Putting a build in `~/.local/lib/familiar` and swapping it on update
//! (LINUX-VIABILITY 4.8). A build is a folder holding `familiar-desktop` and
//! `familiar-desktop-app`: the one `scripts/build-linux.sh` makes on the Mac
//! and `scripts/linux-live.sh` copies over. Nothing is built here: the Linux
//! machine needs no toolchain.

use std::path::{Path, PathBuf};

use crate::ctx::Ctx;
use crate::sys::Cmd;

use super::layout::{BINARIES, HELPER, Layout, tool};
use super::probe::Session;
use super::record;

/// Whether `dir` holds both binaries.
pub fn has_build(ctx: &Ctx, dir: &Path) -> bool {
    BINARIES.iter().all(|b| ctx.fs.exists(&dir.join(b)))
}

/// The build to install: `--repo <folder>` (the folder itself, or a
/// checkout's `target/linux/<arch>`), else the folder this helper runs from.
pub fn find_source(ctx: &Ctx, s: &Session, repo: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(r) = repo {
        let in_checkout = r.join("target").join("linux").join(&s.arch);
        for cand in [r.to_path_buf(), in_checkout] {
            if has_build(ctx, &cand) {
                return Ok(cand);
            }
        }
        return Err(format!(
            "{} holds no Linux build (looked for {} there and in target/linux/{}); build one on the Mac with scripts/build-linux.sh and copy it here",
            r.display(),
            BINARIES.join(" and "),
            s.arch
        ));
    }
    if let Some(dir) = s.exe.as_deref().and_then(Path::parent)
        && has_build(ctx, dir)
    {
        return Ok(dir.to_path_buf());
    }
    Err(format!(
        "no build to install: run the {HELPER} in the folder the build was copied to (for example ~/familiar-build/{HELPER} setup), or name the folder with --repo <folder>"
    ))
}

/// Whether `a` and `b` are the same folder (after resolving links).
pub fn same_dir(a: &Path, b: &Path) -> bool {
    let c = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    c(a) == c(b)
}

/// The version and commit the build's helper reports.
pub fn source_version(ctx: &Ctx, dir: &Path) -> Result<(String, String), String> {
    let helper = dir.join(HELPER);
    let o = ctx.run(Cmd::new(helper.to_string_lossy()).arg("version"));
    if !o.ok() {
        return Err(format!(
            "{} version failed ({}); the build may be for another machine (scripts/build-linux.sh --arch)",
            helper.display(),
            o.first_error_line()
        ));
    }
    record::parse_version_line(&o.stdout)
        .ok_or_else(|| format!("{} version printed {:?}", helper.display(), o.stdout.trim()))
}

/// Whether both binaries in `dir` are byte for byte the installed ones.
pub fn same_as_installed(ctx: &Ctx, l: &Layout, dir: &Path) -> bool {
    BINARIES.iter().all(|b| {
        match (
            ctx.fs.read(&dir.join(b)),
            ctx.fs.read(&l.install_dir.join(b)),
        ) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        }
    })
}

fn copy_build(ctx: &Ctx, from: &Path, to: &Path) -> Result<(), String> {
    ctx.fs
        .create_dir_all(to)
        .map_err(|e| format!("cannot create {}: {e}", to.display()))?;
    for b in BINARIES {
        // std::fs::copy keeps the executable bits.
        ctx.fs
            .copy(&from.join(b), &to.join(b))
            .map_err(|e| format!("copying {b} to {} failed: {e}", to.display()))?;
    }
    Ok(())
}

/// First install: copy both binaries into the install folder.
pub fn install_fresh(ctx: &Ctx, l: &Layout, from: &Path) -> Result<(), String> {
    copy_build(ctx, from, &l.install_dir)?;
    ctx.say(
        "fixed",
        &format!(
            "installed {} and {} in {}",
            BINARIES[0],
            BINARIES[1],
            l.tilde(&l.install_dir)
        ),
    );
    Ok(())
}

/// Replaces the install in one step: copy to the staging folder on the same
/// file system, exchange it with the install (`renameat2` with
/// `RENAME_EXCHANGE`), then the old copy goes to the Trash. A running daemon
/// keeps its open file; the next start runs the new one.
pub fn swap_install(ctx: &Ctx, l: &Layout, from: &Path) -> Result<(), String> {
    if ctx.fs.exists(&l.staged) {
        ctx.trash.trash(&l.staged).map_err(|e| {
            format!(
                "cannot move the leftover {} to the Trash: {e}",
                l.staged.display()
            )
        })?;
    }
    copy_build(ctx, from, &l.staged)?;
    ctx.fs.swap(&l.staged, &l.install_dir).map_err(|e| {
        format!(
            "swapping {} into place failed: {e}; the installed copy is unchanged",
            l.staged.display()
        )
    })?;
    let went = ctx.trash.trash(&l.staged).map_err(|e| {
        format!(
            "installed, but the old copy at {} could not go to the Trash: {e}",
            l.staged.display()
        )
    })?;
    let _ = ctx.fs.remove_empty_dir(&l.staging_dir);
    let note = went
        .map(|p| format!(" ({})", p.display()))
        .unwrap_or_default();
    ctx.say(
        "fixed",
        &format!(
            "installed {} (swapped in place; the old copy is in the Trash{note})",
            l.tilde(&l.install_dir)
        ),
    );
    Ok(())
}

/// What is at `~/.local/bin/familiar-desktop`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Missing,
    /// A link to the installed helper.
    Ours,
    /// Anything else: left alone.
    Other(String),
}

pub fn link_state(l: &Layout) -> Link {
    match std::fs::symlink_metadata(&l.bin_link) {
        Err(_) => Link::Missing,
        Ok(m) if m.file_type().is_symlink() => match std::fs::read_link(&l.bin_link) {
            Ok(t) if t == l.helper => Link::Ours,
            Ok(t) => Link::Other(format!("a link to {}", t.display())),
            Err(e) => Link::Other(e.to_string()),
        },
        Ok(_) => Link::Other("a file".into()),
    }
}

/// Makes `~/.local/bin/familiar-desktop` a link to the installed helper,
/// so a terminal finds the command. Something else there is left alone.
pub fn link_bin(ctx: &Ctx, l: &Layout, dry: bool) {
    let shown = l.tilde(&l.bin_link);
    match link_state(l) {
        Link::Ours => ctx.say("ok", &format!("{shown} links to the installed helper")),
        Link::Other(what) => ctx.say(
            "warn",
            &format!(
                "{shown} is {what}, not Familiar's link: left alone (run {} by its full path)",
                l.tilde(&l.helper)
            ),
        ),
        Link::Missing if dry => ctx.say(
            "fixed",
            &format!("would link {shown} to the installed helper (dry run)"),
        ),
        Link::Missing => {
            if let Some(dir) = l.bin_link.parent()
                && let Err(e) = ctx.fs.create_dir_all(dir)
            {
                ctx.say("todo", &format!("cannot create {}: {e}", dir.display()));
                return;
            }
            let o = ctx.run(Cmd::new(tool::LN).arg("-s").arg(&l.helper).arg(&l.bin_link));
            if o.ok() {
                ctx.say("fixed", &format!("linked {shown} to the installed helper"));
            } else {
                ctx.say(
                    "todo",
                    &format!(
                        "linking {shown} failed ({}); run {} by its full path",
                        o.first_error_line(),
                        l.tilde(&l.helper)
                    ),
                );
            }
        }
    }
}
