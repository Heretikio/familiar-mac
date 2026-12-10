//! What every command runs with: the paths (from `HOME`), the effect traits,
//! and the report lines in the browser setup's style.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use fm_proto::paths::{Env, HELPER_NAME, Variant};

use crate::sys::{Clock, Cmd, Console, Fs, Output, Runner, Trash};

/// Environment variable naming the `claude` binary (tests point it at a recorder).
pub const CLAUDE_ENV: &str = "FAMILIAR_MAC_CLAUDE";
/// Set by each product when it runs the other one's setup or update, so the
/// other one does not offer this one back (the two would loop).
pub const CHAINED_ENV: &str = "FAMILIAR_CHAINED";

/// Fixed tool paths. Absolute, so nothing on PATH can stand in for them.
pub mod tool {
    pub const CODESIGN: &str = "/usr/bin/codesign";
    pub const DITTO: &str = "/usr/bin/ditto";
    pub const OPEN: &str = "/usr/bin/open";
    pub const PLUTIL: &str = "/usr/bin/plutil";
    pub const SECURITY: &str = "/usr/bin/security";
    pub const OPENSSL: &str = "/usr/bin/openssl";
    pub const UNAME: &str = "/usr/bin/uname";
    pub const SW_VERS: &str = "/usr/bin/sw_vers";
    pub const XCODE_SELECT: &str = "/usr/bin/xcode-select";
    pub const GIT: &str = "/usr/bin/git";
    pub const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";
}

/// Everything a command needs from the outside world.
pub struct Ctx<'a> {
    pub env: Env,
    pub runner: &'a dyn Runner,
    pub fs: &'a dyn Fs,
    pub trash: &'a dyn Trash,
    pub clock: &'a dyn Clock,
    pub con: &'a dyn Console,
    /// The `claude` binary, when one was found (or named by FAMILIAR_MAC_CLAUDE).
    pub claude: Option<PathBuf>,
    /// The `cargo` binary, when one was found.
    pub cargo: Option<PathBuf>,
    /// The browser product's checkout named by FAMILIAR_DIR, if any.
    pub browser_dir: Option<PathBuf>,
    /// Started by the browser product's own setup or update
    /// ([`CHAINED_ENV`] set): do not offer it back.
    pub chained: bool,
    /// Lines said so far.
    pub lines: RefCell<Vec<(String, String)>>,
}

impl<'a> Ctx<'a> {
    pub fn new(
        env: Env,
        runner: &'a dyn Runner,
        fs: &'a dyn Fs,
        trash: &'a dyn Trash,
        clock: &'a dyn Clock,
        con: &'a dyn Console,
    ) -> Ctx<'a> {
        Ctx {
            env,
            runner,
            fs,
            trash,
            clock,
            con,
            claude: None,
            cargo: None,
            browser_dir: None,
            chained: false,
            lines: RefCell::new(Vec::new()),
        }
    }

    /// One report line: `ok`, `fixed`, `todo`, `skip`, `fail`, `warn`, `dry`
    /// or `next`, padded like the browser setup's lines.
    pub fn say(&self, state: &str, text: &str) {
        self.lines
            .borrow_mut()
            .push((state.to_string(), text.to_string()));
        self.con.out(&format!("{state:<6} {text}"));
    }

    /// A continuation line under the last one.
    pub fn more(&self, text: &str) {
        self.con.out(&format!("       {text}"));
    }

    /// Whether any line so far has one of these states.
    pub fn any(&self, states: &[&str]) -> bool {
        self.lines
            .borrow()
            .iter()
            .any(|(s, _)| states.contains(&s.as_str()))
    }

    /// Runs a command, turning a start failure into an output with code 127.
    pub fn run(&self, cmd: Cmd) -> Output {
        let cmd = cmd.env("HOME", self.env.home.to_string_lossy());
        match self.runner.run(&cmd) {
            Ok(o) => o,
            Err(e) => Output::fail(127, &format!("{}: {e}", cmd.program)),
        }
    }

    pub fn read_string(&self, p: &Path) -> Option<String> {
        self.fs
            .read(p)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    // --- paths ---

    /// `~/Applications/Familiar for Mac.app`
    pub fn installed_app(&self) -> PathBuf {
        self.env.installed_app()
    }

    /// The helper inside the installed bundle: what Claude Code and pi run.
    pub fn installed_helper(&self) -> PathBuf {
        helper_in(&self.installed_app())
    }

    pub fn build_json(&self) -> PathBuf {
        self.env.build_json_path(Variant::Prod)
    }

    pub fn claude_json(&self) -> PathBuf {
        self.env.home.join(".claude.json")
    }

    pub fn pi_dir(&self) -> PathBuf {
        self.env.home.join(".pi").join("agent")
    }

    pub fn pi_json(&self) -> PathBuf {
        self.pi_dir().join("mcp.json")
    }

    /// `<repo>/target/bundle/prod`, where bundle.sh puts the prod bundle.
    pub fn prod_out(repo: &Path) -> PathBuf {
        repo.join("target").join("bundle").join("prod")
    }
}

/// `<bundle>/Contents/Helpers/familiar-mac`
pub fn helper_in(bundle: &Path) -> PathBuf {
    bundle.join("Contents").join("Helpers").join(HELPER_NAME)
}

/// Finds a program on `path` (a PATH value), then in the extra folders.
pub fn find_program(name: &str, path: Option<&str>, extra: &[PathBuf]) -> Option<PathBuf> {
    let from_path = path
        .unwrap_or("")
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| Path::new(d).join(name));
    from_path
        .chain(extra.iter().map(|d| d.join(name)))
        .find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_programs_on_path_then_extra() {
        assert_eq!(
            find_program("sh", Some("/nonexistent:/bin"), &[]),
            Some(PathBuf::from("/bin/sh"))
        );
        assert_eq!(
            find_program("sh", Some(""), &[PathBuf::from("/bin")]),
            Some(PathBuf::from("/bin/sh"))
        );
        assert_eq!(find_program("no-such-program-x", Some("/bin"), &[]), None);
    }
}
