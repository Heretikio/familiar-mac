//! Names, ids and paths (DESIGN 4.1, 11.1, 12, 19.3). Everything under the
//! user's folder follows `HOME`, so tests run with a scratch `HOME`. The socket
//! lives in the per-user temp folder from `confstr(_CS_DARWIN_USER_TEMP_DIR)`,
//! which both ends compute the same way regardless of `TMPDIR`; tests point it
//! elsewhere with `FAMILIAR_MAC_SOCK`.
//!
//! Per system (LINUX-VIABILITY 4.5): every path has an `_on(Os, ..)` form,
//! and the plain form uses [`Os::CURRENT`], so the Mac build's paths are the
//! ones above and the Linux layout is fixed and tested here too. On Linux
//! the socket is `$XDG_RUNTIME_DIR/familiar/desktop.sock`, settings are
//! under `~/.config/familiar/linux`, logs under `~/.local/state/familiar`,
//! caches under `~/.cache/familiar` and the install under
//! `~/.local/lib/familiar`. The audit root stays shared with the browser
//! product on both.

use std::ffi::CStr;
use std::path::{Path, PathBuf};

use crate::os::Os;

/// Bundle id of the fixture app.
pub const FIXTURE_BUNDLE_ID: &str = "io.heretik.familiar-mac.fixture";
/// Bundle folder name of the fixture app.
pub const FIXTURE_BUNDLE_NAME: &str = "Familiar Fixture.app";
/// The helper's file name inside `Contents/Helpers`.
pub const HELPER_NAME: &str = "familiar-mac";
/// The app's executable name inside `Contents/MacOS`.
pub const APP_EXECUTABLE: &str = "familiar-mac-app";
/// Environment variable that overrides the socket path (tests).
pub const SOCK_ENV: &str = "FAMILIAR_MAC_SOCK";
/// Environment variable that sets the pause after each take-over event in
/// milliseconds (the live interrupt test makes a step long enough for a
/// person to stop it). Honored by the dev variant only.
pub const TAKEOVER_GAP_ENV: &str = "FM_TAKEOVER_GAP_MS";
/// The file in the app's state folder that lists the keys and buttons a
/// take-over holds down (removed when nothing is down).
pub const TAKEOVER_PRESSED_FILE: &str = "takeover-pressed.json";

/// Installed or dev build. Decided at run time from the signing identifier
/// or bundle id; an unsigned binary behaves as dev.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Variant {
    Prod,
    Dev,
}

impl Variant {
    pub fn bundle_id(self) -> &'static str {
        match self {
            Variant::Prod => "io.heretik.familiar-mac",
            Variant::Dev => "io.heretik.familiar-mac.dev",
        }
    }

    pub fn helper_id(self) -> &'static str {
        match self {
            Variant::Prod => "io.heretik.familiar-mac.helper",
            Variant::Dev => "io.heretik.familiar-mac.dev.helper",
        }
    }

    /// The display name, also the bundle folder name without `.app`.
    pub fn app_name(self) -> &'static str {
        self.app_name_on(Os::CURRENT)
    }

    /// [`Variant::app_name`] on `os`.
    pub fn app_name_on(self, os: Os) -> &'static str {
        match (os, self) {
            (Os::Mac, Variant::Prod) => "Familiar for Mac",
            (Os::Mac, Variant::Dev) => "Familiar for Mac (dev)",
            (Os::Linux, Variant::Prod) => "Familiar for Linux",
            (Os::Linux, Variant::Dev) => "Familiar for Linux (dev)",
        }
    }

    pub fn bundle_name(self) -> String {
        format!("{}.app", self.app_name())
    }

    /// Folder of the socket under the per-user temp folder.
    pub fn socket_folder(self) -> &'static str {
        self.socket_folder_on(Os::CURRENT)
    }

    /// [`Variant::socket_folder`] on `os` (Linux: under `$XDG_RUNTIME_DIR`).
    pub fn socket_folder_on(self, os: Os) -> &'static str {
        match (os, self) {
            (Os::Mac, Variant::Prod) => "familiar-mac",
            (Os::Mac, Variant::Dev) => "familiar-mac-dev",
            (Os::Linux, Variant::Prod) => "familiar",
            (Os::Linux, Variant::Dev) => "familiar-dev",
        }
    }

    /// Folder of settings and build.json under `~/.config/familiar/`.
    pub fn config_folder(self) -> &'static str {
        self.config_folder_on(Os::CURRENT)
    }

    /// [`Variant::config_folder`] on `os`; also the folder name under
    /// `~/.local/state/familiar` and `~/.cache/familiar` on Linux.
    pub fn config_folder_on(self, os: Os) -> &'static str {
        match (os, self) {
            (Os::Mac, Variant::Prod) => "mac",
            (Os::Mac, Variant::Dev) => "mac-dev",
            (Os::Linux, Variant::Prod) => "linux",
            (Os::Linux, Variant::Dev) => "linux-dev",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Variant::Prod => "prod",
            Variant::Dev => "dev",
        }
    }

    /// The variant for a signing identifier or bundle id: the prod app and
    /// helper ids give Prod; everything else (dev ids, unsigned, unknown) Dev.
    pub fn from_identifier(id: Option<&str>) -> Variant {
        match id {
            Some(i) if i == Variant::Prod.bundle_id() || i == Variant::Prod.helper_id() => {
                Variant::Prod
            }
            _ => Variant::Dev,
        }
    }

    /// The app identifier a helper with identifier `helper_id` must talk to.
    pub fn app_id_for_helper(helper_id: &str) -> Option<&'static str> {
        [Variant::Prod, Variant::Dev]
            .into_iter()
            .find(|v| v.helper_id() == helper_id)
            .map(|v| v.bundle_id())
    }
}

/// The parts of the process environment paths depend on. Built once from the
/// process with [`Env::from_process`], or by hand in tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Env {
    pub home: PathBuf,
    /// `FAMILIAR_MAC_SOCK`, when set and not empty.
    pub sock_override: Option<PathBuf>,
    /// The per-user temp folder from confstr (Linux: `$XDG_RUNTIME_DIR`).
    pub user_temp: PathBuf,
}

impl Env {
    /// Reads `HOME` (falling back to the password database), `FAMILIAR_MAC_SOCK`
    /// and the confstr temp folder.
    pub fn from_process() -> Env {
        let home = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
            .or_else(home_from_passwd)
            .unwrap_or_else(|| PathBuf::from("/"));
        let sock_override = std::env::var_os(SOCK_ENV)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        Env {
            home,
            sock_override,
            user_temp: user_temp_dir(),
        }
    }

    /// The environment of the app. `HOME` is followed only when
    /// `trust_home` (the dev variant, or a fake backend: test runs with a
    /// scratch HOME). The installed app takes its home from the password
    /// database: a HOME set by whoever launched it (`open --env HOME=...`)
    /// would otherwise point it at settings, a baseline and an audit folder
    /// someone else wrote, unsealed.
    /// `FAMILIAR_MAC_SOCK` is followed under the same rule: the installed
    /// app always binds its own socket path.
    pub fn for_app(trust_home: bool) -> Env {
        let home = app_home(trust_home, std::env::var_os("HOME"), home_from_passwd());
        let base = Env::from_process();
        Env {
            home,
            sock_override: app_sock_override(trust_home, base.sock_override.clone()),
            ..base
        }
    }

    /// Same as `from_process` but with another home (tests, scratch HOME).
    pub fn with_home(home: impl Into<PathBuf>) -> Env {
        Env {
            home: home.into(),
            ..Env::from_process()
        }
    }

    /// `<confstr temp>/familiar-mac[-dev]/mac.sock`, or `FAMILIAR_MAC_SOCK`.
    pub fn socket_path(&self, v: Variant) -> PathBuf {
        self.socket_path_on(Os::CURRENT, v)
    }

    /// [`Env::socket_path`] on `os`; Linux:
    /// `$XDG_RUNTIME_DIR/familiar[-dev]/desktop.sock`.
    pub fn socket_path_on(&self, os: Os, v: Variant) -> PathBuf {
        let file = match os {
            Os::Mac => "mac.sock",
            Os::Linux => "desktop.sock",
        };
        match &self.sock_override {
            Some(p) => p.clone(),
            None => self.user_temp.join(v.socket_folder_on(os)).join(file),
        }
    }

    /// `~/.config/familiar` (shared with the browser product).
    pub fn familiar_config_root(&self) -> PathBuf {
        self.home.join(".config").join("familiar")
    }

    /// `~/.config/familiar/mac` (dev: `mac-dev`).
    pub fn config_dir(&self, v: Variant) -> PathBuf {
        self.config_dir_on(Os::CURRENT, v)
    }

    /// [`Env::config_dir`] on `os`; Linux: `~/.config/familiar/linux[-dev]`.
    pub fn config_dir_on(&self, os: Os, v: Variant) -> PathBuf {
        self.familiar_config_root().join(v.config_folder_on(os))
    }

    pub fn settings_path(&self, v: Variant) -> PathBuf {
        self.config_dir(v).join("settings.json")
    }

    /// `build.json` with the signing identity name and DR (DESIGN 3.2).
    pub fn build_json_path(&self, v: Variant) -> PathBuf {
        self.config_dir(v).join("build.json")
    }

    /// `~/.config/familiar/audits`, the browser product's audit root (DESIGN 12).
    pub fn audit_root(&self) -> PathBuf {
        self.familiar_config_root().join("audits")
    }

    /// `~/Library/Logs/Familiar for Mac` (dev: `Familiar for Mac (dev)`).
    pub fn logs_dir(&self, v: Variant) -> PathBuf {
        self.logs_dir_on(Os::CURRENT, v)
    }

    /// [`Env::logs_dir`] on `os`; Linux: `~/.local/state/familiar/linux[-dev]`.
    pub fn logs_dir_on(&self, os: Os, v: Variant) -> PathBuf {
        match os {
            Os::Mac => self
                .home
                .join("Library")
                .join("Logs")
                .join(v.app_name_on(os)),
            Os::Linux => self
                .home
                .join(".local")
                .join("state")
                .join("familiar")
                .join(v.config_folder_on(os)),
        }
    }

    /// `~/Library/Caches/Familiar for Mac` (dev: `Familiar for Mac (dev)`).
    pub fn caches_dir(&self, v: Variant) -> PathBuf {
        self.caches_dir_on(Os::CURRENT, v)
    }

    /// [`Env::caches_dir`] on `os`; Linux: `~/.cache/familiar/linux[-dev]`.
    pub fn caches_dir_on(&self, os: Os, v: Variant) -> PathBuf {
        match os {
            Os::Mac => self
                .home
                .join("Library")
                .join("Caches")
                .join(v.app_name_on(os)),
            Os::Linux => self
                .home
                .join(".cache")
                .join("familiar")
                .join(v.config_folder_on(os)),
        }
    }

    /// `~/Library/Caches/Familiar for Mac/shots`: screenshots saved with
    /// `save_to_disk`, one folder per session, cleared after 7 days at app
    /// start (DESIGN 9.1). Not synced, not backed up.
    pub fn shots_dir(&self, v: Variant) -> PathBuf {
        self.shots_dir_on(Os::CURRENT, v)
    }

    /// [`Env::shots_dir`] on `os`; Linux: `~/.cache/familiar/linux[-dev]/shots`.
    pub fn shots_dir_on(&self, os: Os, v: Variant) -> PathBuf {
        self.caches_dir_on(os, v).join("shots")
    }

    /// `~/Applications/Familiar for Mac.app`, where setup installs.
    pub fn installed_app(&self) -> PathBuf {
        self.installed_app_on(Os::CURRENT)
    }

    /// [`Env::installed_app`] on `os`; Linux: the folder
    /// `~/.local/lib/familiar` (no bundle).
    pub fn installed_app_on(&self, os: Os) -> PathBuf {
        match os {
            Os::Mac => self
                .home
                .join("Applications")
                .join(format!("{}.app", Variant::Prod.app_name_on(os))),
            Os::Linux => self.home.join(".local").join("lib").join("familiar"),
        }
    }

    /// `~/Applications/.familiar-mac-staging`, same volume as the install (DESIGN 14.3).
    pub fn staging_dir(&self) -> PathBuf {
        self.staging_dir_on(Os::CURRENT)
    }

    /// [`Env::staging_dir`] on `os`; Linux: `~/.local/lib/.familiar-staging`.
    pub fn staging_dir_on(&self, os: Os) -> PathBuf {
        match os {
            Os::Mac => self.home.join("Applications").join(".familiar-mac-staging"),
            Os::Linux => self
                .home
                .join(".local")
                .join("lib")
                .join(".familiar-staging"),
        }
    }
}

/// `<confstr temp>/familiar-mac[-dev]/mac.sock`, or `FAMILIAR_MAC_SOCK`.
pub fn socket_path(v: Variant) -> PathBuf {
    Env::from_process().socket_path(v)
}

pub fn config_dir(v: Variant) -> PathBuf {
    Env::from_process().config_dir(v)
}

pub fn audit_root() -> PathBuf {
    Env::from_process().audit_root()
}

pub fn logs_dir(v: Variant) -> PathBuf {
    Env::from_process().logs_dir(v)
}

/// `confstr(_CS_DARWIN_USER_TEMP_DIR)`, else `TMPDIR`, else `/tmp`.
/// Linux: `$XDG_RUNTIME_DIR` (0700 and owned by the user), else `TMPDIR`,
/// else `/tmp`.
pub fn user_temp_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    if let Some(p) = darwin_user_temp() {
        return p;
    }
    #[cfg(not(target_os = "macos"))]
    if let Some(p) = std::env::var_os("XDG_RUNTIME_DIR").filter(|t| !t.is_empty()) {
        return PathBuf::from(p);
    }
    std::env::var_os("TMPDIR")
        .filter(|t| !t.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

#[cfg(target_os = "macos")]
fn darwin_user_temp() -> Option<PathBuf> {
    let mut buf = vec![0u8; 1024];
    // SAFETY: the buffer is valid for `buf.len()` bytes; confstr writes at most
    // that many, NUL-terminated, and returns the needed size.
    let n = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if n > 0
        && n <= buf.len()
        && let Ok(c) = CStr::from_bytes_until_nul(&buf)
        && let Ok(s) = c.to_str()
        && !s.is_empty()
    {
        return Some(PathBuf::from(s));
    }
    None
}

/// [`Env::for_app`]'s socket override: `FAMILIAR_MAC_SOCK` only when the
/// environment is trusted (the dev variant or a fake backend). The installed
/// app ignores it, so whoever launches it cannot move its socket.
pub fn app_sock_override(trust_home: bool, var: Option<PathBuf>) -> Option<PathBuf> {
    var.filter(|_| trust_home)
}

/// [`Env::for_app`]'s home: `HOME` when trusted and set, else the password
/// database's, else `HOME` (a user without a passwd entry), else `/`.
pub fn app_home(
    trust_home: bool,
    var: Option<std::ffi::OsString>,
    passwd: Option<PathBuf>,
) -> PathBuf {
    let var = var.filter(|h| !h.is_empty()).map(PathBuf::from);
    let first = if trust_home {
        var.clone().or(passwd.clone())
    } else {
        passwd.clone()
    };
    first.or(var).unwrap_or_else(|| PathBuf::from("/"))
}

pub fn home_from_passwd() -> Option<PathBuf> {
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let mut buf = vec![0 as libc::c_char; 4096];
    // SAFETY: all pointers are valid for the call; the strings in `pwd` point
    // into `buf`, which outlives their use below.
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    // SAFETY: pw_dir is a NUL-terminated string inside `buf`.
    let dir = unsafe { CStr::from_ptr(pwd.pw_dir) };
    dir.to_str().ok().map(PathBuf::from)
}

/// The bundle a helper runs from: `<bundle>/Contents/Helpers/familiar-mac` gives
/// `<bundle>`, or `None` when the binary is not inside a bundle (cargo run).
pub fn bundle_of_helper(helper: &Path) -> Option<PathBuf> {
    let helpers = helper.parent()?;
    let contents = helpers.parent()?;
    let bundle = contents.parent()?;
    let ok = helpers.file_name()? == "Helpers"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app";
    ok.then(|| bundle.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_env(home: &str, sock: Option<&str>) -> Env {
        Env {
            home: PathBuf::from(home),
            sock_override: sock.map(PathBuf::from),
            user_temp: user_temp_dir(),
        }
    }

    #[test]
    fn the_installed_app_ignores_home_from_its_environment() {
        let fake = Some(std::ffi::OsString::from("/tmp/x"));
        let real = Some(PathBuf::from("/Users/someone"));
        // Installed (prod, real backend): the password database wins.
        assert_eq!(
            app_home(false, fake.clone(), real.clone()),
            PathBuf::from("/Users/someone")
        );
        // Dev variant or fake backend: a scratch HOME is followed.
        assert_eq!(
            app_home(true, fake.clone(), real.clone()),
            PathBuf::from("/tmp/x")
        );
        // Fallbacks.
        assert_eq!(
            app_home(true, Some("".into()), real.clone()),
            PathBuf::from("/Users/someone")
        );
        assert_eq!(app_home(false, fake, None), PathBuf::from("/tmp/x"));
        assert_eq!(app_home(false, None, None), PathBuf::from("/"));
        // The real process: whatever HOME says, the app's home is the
        // password database's.
        if let Some(pw) = home_from_passwd() {
            assert_eq!(Env::for_app(false).home, pw);
        }
    }

    #[test]
    fn the_installed_app_ignores_the_socket_override() {
        let sock = Some(PathBuf::from("/tmp/elsewhere/mac.sock"));
        assert_eq!(app_sock_override(false, sock.clone()), None);
        assert_eq!(app_sock_override(true, sock.clone()), sock);
        assert_eq!(app_sock_override(true, None), None);
        assert_eq!(Env::for_app(false).sock_override, None);
    }

    #[test]
    fn socket_path_uses_confstr_and_the_override() {
        let e = scratch_env("/private/tmp/scratch-home", None);
        let prod = e.socket_path(Variant::Prod);
        assert!(prod.ends_with("familiar-mac/mac.sock"), "{prod:?}");
        let dev = e.socket_path(Variant::Dev);
        assert!(dev.ends_with("familiar-mac-dev/mac.sock"), "{dev:?}");
        assert!(prod.starts_with(user_temp_dir()));
        // Changing HOME does not move the socket: both ends agree by construction.
        let other = scratch_env("/somewhere/else", None);
        assert_eq!(other.socket_path(Variant::Prod), prod);
        let o = scratch_env("/x", Some("/private/tmp/t/mac.sock"));
        assert_eq!(
            o.socket_path(Variant::Prod),
            PathBuf::from("/private/tmp/t/mac.sock")
        );
        assert_eq!(
            o.socket_path(Variant::Dev),
            PathBuf::from("/private/tmp/t/mac.sock")
        );
    }

    #[test]
    fn process_env_reads_home_and_sock() {
        let e = Env::from_process();
        assert!(e.home.is_absolute());
        match std::env::var_os(SOCK_ENV).filter(|s| !s.is_empty()) {
            Some(s) => assert_eq!(e.socket_path(Variant::Dev), PathBuf::from(s)),
            None => assert!(
                e.socket_path(Variant::Dev)
                    .ends_with("familiar-mac-dev/mac.sock")
            ),
        }
        let h = Env::with_home("/private/tmp/h");
        assert_eq!(h.home, PathBuf::from("/private/tmp/h"));
    }

    #[test]
    fn user_paths_follow_home() {
        let e = scratch_env("/private/tmp/h", None);
        assert_eq!(
            e.config_dir(Variant::Prod),
            PathBuf::from("/private/tmp/h/.config/familiar/mac")
        );
        assert_eq!(
            e.config_dir(Variant::Dev),
            PathBuf::from("/private/tmp/h/.config/familiar/mac-dev")
        );
        assert_eq!(
            e.settings_path(Variant::Dev),
            PathBuf::from("/private/tmp/h/.config/familiar/mac-dev/settings.json")
        );
        assert_eq!(
            e.build_json_path(Variant::Prod),
            PathBuf::from("/private/tmp/h/.config/familiar/mac/build.json")
        );
        assert_eq!(
            e.audit_root(),
            PathBuf::from("/private/tmp/h/.config/familiar/audits")
        );
        assert_eq!(
            e.logs_dir(Variant::Prod),
            PathBuf::from("/private/tmp/h/Library/Logs/Familiar for Mac")
        );
        assert_eq!(
            e.logs_dir(Variant::Dev),
            PathBuf::from("/private/tmp/h/Library/Logs/Familiar for Mac (dev)")
        );
        assert_eq!(
            e.installed_app(),
            PathBuf::from("/private/tmp/h/Applications/Familiar for Mac.app")
        );
        assert!(e.staging_dir().starts_with("/private/tmp/h/Applications"));
        assert!(
            e.caches_dir(Variant::Prod)
                .starts_with("/private/tmp/h/Library/Caches")
        );
        assert_eq!(
            e.shots_dir_on(Os::Mac, Variant::Dev),
            PathBuf::from("/private/tmp/h/Library/Caches/Familiar for Mac (dev)/shots")
        );
    }

    #[test]
    fn the_mac_paths_are_the_plain_ones_here() {
        let e = scratch_env("/private/tmp/h", Some("/private/tmp/t/mac.sock"));
        let none = scratch_env("/private/tmp/h", None);
        for v in [Variant::Prod, Variant::Dev] {
            if Os::CURRENT == Os::Mac {
                assert_eq!(none.socket_path(v), none.socket_path_on(Os::Mac, v));
                assert_eq!(e.config_dir(v), e.config_dir_on(Os::Mac, v));
                assert_eq!(e.logs_dir(v), e.logs_dir_on(Os::Mac, v));
                assert_eq!(e.caches_dir(v), e.caches_dir_on(Os::Mac, v));
                assert_eq!(v.app_name(), v.app_name_on(Os::Mac));
            }
            // The override wins on both systems.
            assert_eq!(
                e.socket_path_on(Os::Linux, v),
                PathBuf::from("/private/tmp/t/mac.sock")
            );
        }
        if Os::CURRENT == Os::Mac {
            assert_eq!(e.installed_app(), e.installed_app_on(Os::Mac));
            assert_eq!(e.staging_dir(), e.staging_dir_on(Os::Mac));
        }
    }

    #[test]
    fn linux_paths_follow_the_xdg_layout() {
        let e = Env {
            home: PathBuf::from("/home/u"),
            sock_override: None,
            user_temp: PathBuf::from("/run/user/1000"),
        };
        let l = Os::Linux;
        assert_eq!(
            e.socket_path_on(l, Variant::Prod),
            PathBuf::from("/run/user/1000/familiar/desktop.sock")
        );
        assert_eq!(
            e.socket_path_on(l, Variant::Dev),
            PathBuf::from("/run/user/1000/familiar-dev/desktop.sock")
        );
        assert_eq!(
            e.config_dir_on(l, Variant::Prod),
            PathBuf::from("/home/u/.config/familiar/linux")
        );
        assert_eq!(
            e.config_dir_on(l, Variant::Dev),
            PathBuf::from("/home/u/.config/familiar/linux-dev")
        );
        assert_eq!(
            e.logs_dir_on(l, Variant::Prod),
            PathBuf::from("/home/u/.local/state/familiar/linux")
        );
        assert_eq!(
            e.caches_dir_on(l, Variant::Dev),
            PathBuf::from("/home/u/.cache/familiar/linux-dev")
        );
        assert_eq!(
            e.installed_app_on(l),
            PathBuf::from("/home/u/.local/lib/familiar")
        );
        assert_eq!(
            e.staging_dir_on(l),
            PathBuf::from("/home/u/.local/lib/.familiar-staging")
        );
        // Shared with the browser product on every system.
        assert_eq!(
            e.audit_root(),
            PathBuf::from("/home/u/.config/familiar/audits")
        );
        assert_eq!(Variant::Dev.app_name_on(l), "Familiar for Linux (dev)");
        // The Mac layout, spelled out, for comparison.
        assert_eq!(
            e.installed_app_on(Os::Mac),
            PathBuf::from("/home/u/Applications/Familiar for Mac.app")
        );
        assert_eq!(
            e.socket_path_on(Os::Mac, Variant::Dev),
            PathBuf::from("/run/user/1000/familiar-mac-dev/mac.sock")
        );
    }

    #[test]
    fn variants_and_ids() {
        assert_eq!(Variant::Prod.bundle_id(), "io.heretik.familiar-mac");
        assert_eq!(Variant::Dev.bundle_id(), "io.heretik.familiar-mac.dev");
        assert_eq!(Variant::Prod.helper_id(), "io.heretik.familiar-mac.helper");
        assert_eq!(
            Variant::Dev.helper_id(),
            "io.heretik.familiar-mac.dev.helper"
        );
        assert_eq!(Variant::Dev.bundle_name(), "Familiar for Mac (dev).app");
        assert_eq!(
            Variant::from_identifier(Some("io.heretik.familiar-mac")),
            Variant::Prod
        );
        assert_eq!(
            Variant::from_identifier(Some("io.heretik.familiar-mac.helper")),
            Variant::Prod
        );
        assert_eq!(
            Variant::from_identifier(Some("io.heretik.familiar-mac.dev.helper")),
            Variant::Dev
        );
        assert_eq!(Variant::from_identifier(None), Variant::Dev);
        assert_eq!(
            Variant::app_id_for_helper("io.heretik.familiar-mac.dev.helper"),
            Some("io.heretik.familiar-mac.dev")
        );
        assert_eq!(Variant::app_id_for_helper("x"), None);
    }

    #[test]
    fn helper_bundle_detection() {
        let p =
            Path::new("/Users/u/Applications/Familiar for Mac.app/Contents/Helpers/familiar-mac");
        assert_eq!(
            bundle_of_helper(p),
            Some(PathBuf::from("/Users/u/Applications/Familiar for Mac.app"))
        );
        assert_eq!(
            bundle_of_helper(Path::new("/repo/target/release/familiar-mac")),
            None
        );
    }
}
