//! Names and paths of a Linux install (LINUX-VIABILITY 4.5 and 4.8), all
//! from [`fm_proto::paths`] on [`Os::Linux`], so they follow `HOME` and
//! `XDG_RUNTIME_DIR` and the tests can compute them on the Mac.

use std::path::{Path, PathBuf};

use fm_proto::os::Os;
use fm_proto::paths::{Env, Variant};

/// The helper agents and people run.
pub const HELPER: &str = Os::Linux.helper();
/// The daemon systemd starts.
pub const DAEMON: &str = Os::Linux.app_executable();
/// The two binaries an install holds.
pub const BINARIES: [&str; 2] = [HELPER, DAEMON];
/// The MCP server name in Claude Code and pi (provisional decision 10).
pub const SERVER: &str = HELPER;
/// "Familiar for Linux".
pub const PRODUCT: &str = Os::Linux.product();
/// The two user units, in the order they are written.
pub const SOCKET_UNIT: &str = "familiar-desktop.socket";
pub const SERVICE_UNIT: &str = "familiar-desktop.service";

/// Fixed tool paths, absolute so nothing on PATH can stand in for them.
pub mod tool {
    pub const SYSTEMCTL: &str = "/usr/bin/systemctl";
    pub const BUSCTL: &str = "/usr/bin/busctl";
    pub const GSETTINGS: &str = "/usr/bin/gsettings";
    pub const RPM: &str = "/usr/bin/rpm";
    pub const DPKG_QUERY: &str = "/usr/bin/dpkg-query";
    /// `/bin` is `/usr/bin` on merged-usr systems and holds `ln` on the others.
    pub const LN: &str = "/bin/ln";
}

/// Every path setup, update, doctor and uninstall touch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub home: PathBuf,
    /// `~/.local/lib/familiar`
    pub install_dir: PathBuf,
    pub helper: PathBuf,
    pub daemon: PathBuf,
    /// `~/.local/lib/.familiar-staging`, same file system as the install.
    pub staging_dir: PathBuf,
    /// Where an update is assembled before the swap.
    pub staged: PathBuf,
    /// `~/.config/systemd/user`
    pub units_dir: PathBuf,
    /// `~/.local/bin/familiar-desktop`, a link to the installed helper.
    pub bin_link: PathBuf,
    /// `~/.config/familiar/linux` (settings and build.json)
    pub config_dir: PathBuf,
    pub build_json: PathBuf,
    /// `~/.local/state/familiar/linux`
    pub logs_dir: PathBuf,
    /// `~/.cache/familiar/linux`
    pub cache_dir: PathBuf,
    /// `$XDG_RUNTIME_DIR/familiar/desktop.sock`
    pub socket: PathBuf,
    /// `~/.config/environment.d`, where a session-wide `GNOME_ACCESSIBILITY=1` goes.
    pub environment_d: PathBuf,
}

impl Layout {
    pub fn of(env: &Env) -> Layout {
        let os = Os::Linux;
        let v = Variant::Prod;
        let install_dir = env.installed_app_on(os);
        let staging_dir = env.staging_dir_on(os);
        let config_dir = env.config_dir_on(os, v);
        let dot_config = env.home.join(".config");
        Layout {
            home: env.home.clone(),
            helper: install_dir.join(HELPER),
            daemon: install_dir.join(DAEMON),
            staged: staging_dir.join("familiar"),
            staging_dir,
            install_dir,
            units_dir: dot_config.join("systemd").join("user"),
            bin_link: env.home.join(".local").join("bin").join(HELPER),
            build_json: config_dir.join("build.json"),
            config_dir,
            logs_dir: env.logs_dir_on(os, v),
            cache_dir: env.caches_dir_on(os, v),
            socket: env.socket_path_on(os, v),
            environment_d: dot_config.join("environment.d"),
        }
    }

    pub fn unit(&self, name: &str) -> PathBuf {
        self.units_dir.join(name)
    }

    /// `~/x` for a path under the home folder, for messages.
    pub fn tilde(&self, p: &Path) -> String {
        match p.strip_prefix(&self.home) {
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => p.display().to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_xdg_layout() {
        let env = Env {
            home: "/home/u".into(),
            sock_override: None,
            user_temp: "/run/user/1000".into(),
        };
        let l = Layout::of(&env);
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(l.helper, p("/home/u/.local/lib/familiar/familiar-desktop"));
        assert_eq!(
            l.daemon,
            p("/home/u/.local/lib/familiar/familiar-desktop-app")
        );
        assert_eq!(l.staged, p("/home/u/.local/lib/.familiar-staging/familiar"));
        assert_eq!(
            l.unit(SOCKET_UNIT),
            p("/home/u/.config/systemd/user/familiar-desktop.socket")
        );
        assert_eq!(l.bin_link, p("/home/u/.local/bin/familiar-desktop"));
        assert_eq!(l.build_json, p("/home/u/.config/familiar/linux/build.json"));
        assert_eq!(l.logs_dir, p("/home/u/.local/state/familiar/linux"));
        assert_eq!(l.cache_dir, p("/home/u/.cache/familiar/linux"));
        assert_eq!(l.socket, p("/run/user/1000/familiar/desktop.sock"));
        assert_eq!(l.tilde(&l.helper), "~/.local/lib/familiar/familiar-desktop");
        assert_eq!(SERVER, "familiar-desktop");
        assert_eq!(PRODUCT, "Familiar for Linux");
    }
}
