//! The two systemd user units (`packaging/systemd/`), written verbatim to
//! `~/.config/systemd/user/`, and the few `systemctl --user` calls around
//! them. The units have no `[Install]` section: nothing here ever enables a
//! unit. Setup starts the socket; after a login the helper starts it on the
//! first call (fm-helper `link_linux`).

use crate::ctx::Ctx;
use crate::sys::{Cmd, Output};

use super::layout::{Layout, SERVICE_UNIT, SOCKET_UNIT, tool};

/// `familiar-desktop.socket`, as shipped in `packaging/systemd/`.
pub const SOCKET_TEXT: &str = include_str!("../../../../packaging/systemd/familiar-desktop.socket");
/// `familiar-desktop.service`, as shipped in `packaging/systemd/`.
pub const SERVICE_TEXT: &str =
    include_str!("../../../../packaging/systemd/familiar-desktop.service");

/// Both units, socket first.
pub const UNITS: [(&str, &str); 2] = [(SOCKET_UNIT, SOCKET_TEXT), (SERVICE_UNIT, SERVICE_TEXT)];

/// What a unit file on disk looks like next to what this build writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitState {
    Missing,
    Same,
    Different,
}

pub fn state(ctx: &Ctx, l: &Layout, name: &str, text: &str) -> UnitState {
    match ctx.read_string(&l.unit(name)) {
        None if !ctx.fs.exists(&l.unit(name)) => UnitState::Missing,
        Some(t) if t == text => UnitState::Same,
        _ => UnitState::Different,
    }
}

/// Whether setup wrote at least one of the units (uninstall and update
/// only talk to systemd then).
pub fn any_present(ctx: &Ctx, l: &Layout) -> bool {
    UNITS.iter().any(|(n, _)| ctx.fs.exists(&l.unit(n)))
}

/// Writes the units that are missing or differ. Returns how many were
/// written (a dry run writes none and says what it would do).
pub fn write(ctx: &Ctx, l: &Layout, dry: bool) -> Result<usize, String> {
    let mut written = 0;
    for (name, text) in UNITS {
        let p = l.unit(name);
        match state(ctx, l, name, text) {
            UnitState::Same => {
                ctx.say("ok", &format!("unit {name}: unchanged"));
                continue;
            }
            s if dry => {
                let verb = if s == UnitState::Missing {
                    "write"
                } else {
                    "update"
                };
                ctx.say(
                    "fixed",
                    &format!("unit {name}: would {verb} {} (dry run)", l.tilde(&p)),
                );
                continue;
            }
            _ => {}
        }
        ctx.fs
            .write(&p, text.as_bytes())
            .map_err(|e| format!("writing {} failed: {e}", p.display()))?;
        ctx.say("fixed", &format!("unit {name}: wrote {}", l.tilde(&p)));
        written += 1;
    }
    Ok(written)
}

/// `systemctl --user <args>`.
pub fn systemctl(ctx: &Ctx, args: &[&str]) -> Output {
    ctx.run(Cmd::new(tool::SYSTEMCTL).arg("--user").args(args))
}

/// The same as a line a person can run.
pub fn shell_line(args: &[&str]) -> String {
    format!("systemctl --user {}", args.join(" "))
}

/// Runs `systemctl --user <args>`; a failure is a todo line naming the
/// command to run by hand. Returns whether it worked.
pub fn run_or_todo(ctx: &Ctx, args: &[&str], what: &str) -> bool {
    let o = systemctl(ctx, args);
    if o.ok() {
        ctx.say("ok", what);
        return true;
    }
    ctx.say(
        "todo",
        &format!(
            "{} failed ({}); run it yourself: {}",
            shell_line(args),
            o.first_error_line(),
            shell_line(args)
        ),
    );
    false
}

/// `systemctl --user is-active <unit>`: `active`, `inactive`, `failed`,
/// ..., or `None` when systemctl could not answer at all.
pub fn is_active(ctx: &Ctx, unit: &str) -> Option<String> {
    let o = systemctl(ctx, &["is-active", unit]);
    let word = o.stdout.trim().to_string();
    // is-active exits 3 for inactive and still prints the state.
    (!word.is_empty() && o.code != 127).then_some(word)
}

/// Stops the socket first (so no connection starts the daemon again), then
/// the daemon, which finishes its calls in flight on SIGTERM.
pub fn stop_both(ctx: &Ctx) -> Result<(), String> {
    let args = ["stop", SOCKET_UNIT, SERVICE_UNIT];
    let o = systemctl(ctx, &args);
    if o.ok() {
        Ok(())
    } else {
        Err(format!(
            "{} failed ({})",
            shell_line(&args),
            o.first_error_line()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_units_are_never_enabled_and_use_the_linux_layout() {
        for (name, text) in UNITS {
            let directives = || text.lines().filter(|l| !l.starts_with('#'));
            assert!(
                !directives().any(|l| l.trim() == "[Install]" || l.starts_with("WantedBy")),
                "{name} must not be enableable"
            );
            assert!(text.contains("PartOf=graphical-session.target"), "{name}");
        }
        assert!(SOCKET_TEXT.contains("ListenStream=%t/familiar/desktop.sock"));
        assert!(SOCKET_TEXT.contains("SocketMode=0600"));
        assert!(SOCKET_TEXT.contains("DirectoryMode=0700"));
        assert!(SOCKET_TEXT.contains("RemoveOnStop=yes"));
        assert!(SERVICE_TEXT.contains("ExecStart=%h/.local/lib/familiar/familiar-desktop-app\n"));
        assert!(SERVICE_TEXT.contains("Requires=familiar-desktop.socket"));
        // No network: Unix sockets only (no ListenStream with a port).
        assert!(
            !SOCKET_TEXT
                .lines()
                .any(|l| l.starts_with("ListenStream=") && !l.starts_with("ListenStream=%t/"))
        );
    }

    #[test]
    fn the_socket_path_matches_fm_proto() {
        let env = fm_proto::paths::Env {
            home: "/home/u".into(),
            sock_override: None,
            user_temp: "/run/user/1000".into(),
        };
        let sock = Layout::of(&env).socket;
        let rel = sock
            .strip_prefix("/run/user/1000")
            .unwrap()
            .display()
            .to_string();
        assert!(
            SOCKET_TEXT.contains(&format!("ListenStream=%t/{rel}\n")),
            "{rel}"
        );
    }
}
