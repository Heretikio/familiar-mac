//! The helper's Linux side of the link (LINUX-VIABILITY 4.8). Package 4 owns
//! this file (LINUX-PACKAGES.md).
//!
//! There is no code signature on Linux, so the installed layout decides which
//! daemon a helper talks to: the copy setup installed in
//! `~/.local/lib/familiar/familiar-desktop` is the prod helper and talks to
//! `$XDG_RUNTIME_DIR/familiar/desktop.sock`; any other copy (a build folder, a
//! checkout) is a dev helper and talks to `familiar-dev/desktop.sock`, which
//! no unit serves (a dev daemon binds it itself). `FAMILIAR_MAC_SOCK` still
//! overrides the socket for tests.
//!
//! systemd starts the daemon on the first connection
//! (`familiar-desktop.socket`), so connecting is enough. [`launch`] only
//! covers the socket unit not listening (it is never enabled, so after a
//! login it is not): `systemctl --user start familiar-desktop.socket`, for
//! the installed helper and only when setup wrote the unit.
//!
//! Compiled on every system so the tests run on the Mac; only the Linux build
//! calls it.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use fm_proto::os::Os;
use fm_proto::paths::{Env, Variant};

use crate::link::Target;

/// The socket unit setup writes (fm-install `linux::units`).
pub const SOCKET_UNIT: &str = "familiar-desktop.socket";

/// systemctl, at its usual place and the pre-usrmerge one.
const SYSTEMCTL: &[&str] = &["/usr/bin/systemctl", "/bin/systemctl"];

/// The installed helper: `~/.local/lib/familiar/familiar-desktop`.
pub fn installed_helper(env: &Env) -> PathBuf {
    env.installed_app_on(Os::Linux).join(Os::Linux.helper())
}

/// `~/.config/systemd/user/familiar-desktop.socket`.
pub fn socket_unit_path(env: &Env) -> PathBuf {
    env.home
        .join(".config")
        .join("systemd")
        .join("user")
        .join(SOCKET_UNIT)
}

/// Prod when `exe` is the installed helper (compared after resolving links
/// on both sides), else dev.
pub fn variant_for(exe: Option<&Path>, installed: &Path) -> Variant {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    match exe {
        Some(e) if canon(e) == canon(installed) => Variant::Prod,
        _ => Variant::Dev,
    }
}

/// The target for a helper at `exe` under `env`. The install folder stands
/// in for the Mac's bundle: it is set only for the installed helper, the one
/// that may start the socket unit.
pub fn target_for(exe: Option<&Path>, env: &Env, start_wait: Duration) -> Target {
    let installed = installed_helper(env);
    let variant = variant_for(exe, &installed);
    Target {
        socket: env.socket_path_on(Os::Linux, variant),
        app_id: variant.bundle_id().to_string(),
        bundle: (variant == Variant::Prod).then(|| env.installed_app_on(Os::Linux)),
        start_wait,
    }
}

/// This process's target (`Target::from_process` on Linux).
pub fn target_from_process() -> Target {
    let exe = std::env::current_exe().ok();
    target_for(
        exe.as_deref(),
        &Env::from_process(),
        crate::link::start_wait_from_env(),
    )
}

/// The `systemctl` arguments [`launch`] runs, or `None` when there is
/// nothing to start: a dev helper, or no socket unit written by setup.
pub fn launch_args(target: &Target, unit_present: bool) -> Option<Vec<&'static str>> {
    (target.bundle.is_some() && unit_present).then(|| vec!["--user", "start", SOCKET_UNIT])
}

/// The service unit setup writes beside the socket unit.
pub const SERVICE_UNIT: &str = "familiar-desktop.service";

/// The `systemctl` arguments `quit` runs to stop the installed daemon for
/// good (socket and service), or `None` for a dev helper or no units.
pub fn stop_args(target: &Target, unit_present: bool) -> Option<Vec<&'static str>> {
    (target.bundle.is_some() && unit_present)
        .then(|| vec!["--user", "stop", SOCKET_UNIT, SERVICE_UNIT])
}

/// Starts the socket unit when nothing answers; systemd then starts the
/// daemon on the next connection. A failure is one line on stderr: the
/// caller keeps trying the socket and reports `app_not_running` itself.
pub(crate) fn launch(target: &Target) {
    let env = Env::from_process();
    let Some(args) = launch_args(target, socket_unit_path(&env).exists()) else {
        return;
    };
    let helper = Os::Linux.helper();
    let Some(systemctl) = SYSTEMCTL.iter().find(|p| Path::new(p).exists()) else {
        eprintln!("{helper}: systemctl not found, so {SOCKET_UNIT} cannot be started");
        return;
    };
    let r = Command::new(systemctl)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match r {
        Ok(s) if s.success() => {}
        Ok(s) => eprintln!(
            "{helper}: systemctl --user start {SOCKET_UNIT} exited with {}",
            s.code().unwrap_or(-1)
        ),
        Err(e) => eprintln!("{helper}: cannot run systemctl --user start {SOCKET_UNIT}: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let base = std::env::var_os("FM_TEST_SCRATCH")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let d = base
            .join("fm-helper-link-linux")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    fn env(home: &Path, run: &Path, sock: Option<PathBuf>) -> Env {
        Env {
            home: home.to_path_buf(),
            sock_override: sock,
            user_temp: run.to_path_buf(),
        }
    }

    fn place_helper(e: &Env) -> PathBuf {
        let helper = installed_helper(e);
        std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
        std::fs::write(&helper, "").unwrap();
        helper
    }

    #[test]
    fn the_installed_helper_is_prod_and_may_start_the_socket() {
        let d = scratch("prod");
        let e = env(&d.join("home"), &d.join("run"), None);
        let helper = place_helper(&e);
        assert!(helper.ends_with(".local/lib/familiar/familiar-desktop"));
        let t = target_for(Some(&helper), &e, Duration::from_secs(3));
        assert_eq!(t.socket, d.join("run/familiar/desktop.sock"));
        assert_eq!(t.app_id, Variant::Prod.bundle_id());
        assert_eq!(t.bundle.as_deref(), helper.parent());
        assert_eq!(t.start_wait, Duration::from_secs(3));
        assert_eq!(
            launch_args(&t, false),
            None,
            "no unit written: nothing to start"
        );
        assert_eq!(
            launch_args(&t, true),
            Some(vec!["--user", "start", "familiar-desktop.socket"])
        );
        assert_eq!(stop_args(&t, false), None);
        assert_eq!(
            stop_args(&t, true),
            Some(vec![
                "--user",
                "stop",
                "familiar-desktop.socket",
                "familiar-desktop.service"
            ])
        );
    }

    #[test]
    fn a_link_to_the_installed_helper_is_the_installed_helper() {
        let d = scratch("link");
        let e = env(&d.join("home"), &d.join("run"), None);
        let helper = place_helper(&e);
        let bin = d.join("home/.local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(&helper, bin.join("familiar-desktop")).unwrap();
        assert_eq!(
            variant_for(Some(&bin.join("familiar-desktop")), &helper),
            Variant::Prod
        );
    }

    #[test]
    fn any_other_copy_is_dev_and_starts_nothing() {
        let d = scratch("dev");
        let e = env(&d.join("home"), &d.join("run"), None);
        place_helper(&e);
        let other = d.join("build/x86_64/familiar-desktop");
        let t = target_for(Some(&other), &e, Duration::from_secs(1));
        assert_eq!(t.socket, d.join("run/familiar-dev/desktop.sock"));
        assert_eq!(t.app_id, Variant::Dev.bundle_id());
        assert!(t.bundle.is_none());
        assert_eq!(launch_args(&t, true), None);
        assert_eq!(stop_args(&t, true), None);
        assert!(
            target_for(None, &e, Duration::from_secs(1))
                .bundle
                .is_none()
        );
    }

    #[test]
    fn the_socket_override_wins() {
        let d = scratch("override");
        let e = env(&d.join("home"), &d.join("run"), Some(d.join("t.sock")));
        let helper = place_helper(&e);
        let t = target_for(Some(&helper), &e, Duration::from_secs(1));
        assert_eq!(t.socket, d.join("t.sock"));
        assert!(t.bundle.is_some());
    }

    #[test]
    fn the_unit_path_follows_home() {
        let e = env(Path::new("/home/u"), Path::new("/run/user/1000"), None);
        assert_eq!(
            socket_unit_path(&e),
            PathBuf::from("/home/u/.config/systemd/user/familiar-desktop.socket")
        );
    }
}
