//! Prerequisites, the signing identity, and building the signed prod bundle
//! (DESIGN 14.2 steps 1 to 3). Setup never installs a toolchain: a missing
//! one is a todo line with the command for the person to run.

use std::path::{Path, PathBuf};

use crate::buildinfo::BuildInfo;
use crate::ctx::{Ctx, tool};
use crate::identity::{self, Choice};
use crate::sys::Cmd;
use crate::{dr, time};

/// Oldest macOS the bundle runs on (LSMinimumSystemVersion).
pub const MIN_MACOS: u32 = 15;
/// The workspace's rust-version.
pub const MIN_RUST: (u32, u32) = (1, 99);
/// What the person runs to get a toolchain (setup never runs it).
pub const RUSTUP_COMMAND: &str = "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh";

/// `1.99.1` from `cargo 1.99.1 (abc 2026-11-01)`.
pub fn parse_cargo_version(s: &str) -> Option<(u32, u32, u32)> {
    let v = s.split_whitespace().nth(1)?;
    let mut it = v.split(['.', '-']);
    Some((
        it.next()?.parse().ok()?,
        it.next()?.parse().ok()?,
        it.next().and_then(|p| p.parse().ok()).unwrap_or(0),
    ))
}

/// Checks Apple silicon, macOS, cargo and the Command Line Tools. Returns
/// false when something blocks the build (a todo line says what to do).
pub fn prerequisites(ctx: &Ctx) -> bool {
    let mut good = true;

    let arch = ctx.run(Cmd::new(tool::UNAME).arg("-m"));
    let arch = arch.stdout.trim();
    if arch == "arm64" {
        ctx.say("ok", "Apple silicon (arm64)");
    } else {
        ctx.say(
            "todo",
            &format!("this Mac reports {arch:?}; Familiar for Mac is built for Apple silicon only"),
        );
        good = false;
    }

    let os = ctx.run(Cmd::new(tool::SW_VERS).arg("-productVersion"));
    let ver = os.stdout.trim().to_string();
    let major: u32 = ver
        .split('.')
        .next()
        .and_then(|m| m.parse().ok())
        .unwrap_or(0);
    if major >= MIN_MACOS {
        ctx.say("ok", &format!("macOS {ver}"));
    } else {
        ctx.say(
            "todo",
            &format!("macOS {ver:?}: Familiar for Mac needs macOS {MIN_MACOS} or newer"),
        );
        good = false;
    }

    match &ctx.cargo {
        None => {
            ctx.say(
                "todo",
                &format!(
                    "Rust: no cargo on PATH or in ~/.cargo/bin. Install a toolchain with: {RUSTUP_COMMAND} (then open a new terminal and run setup again)"
                ),
            );
            good = false;
        }
        Some(cargo) => {
            let o = ctx.run(Cmd::new(cargo.to_string_lossy()).arg("--version"));
            match parse_cargo_version(&o.stdout) {
                Some((a, b, c)) if (a, b) >= MIN_RUST => {
                    ctx.say("ok", &format!("cargo {a}.{b}.{c} at {}", cargo.display()))
                }
                Some((a, b, c)) => {
                    ctx.say(
                        "todo",
                        &format!(
                            "Rust: cargo {a}.{b}.{c} is older than {}.{}; run: rustup update stable",
                            MIN_RUST.0, MIN_RUST.1
                        ),
                    );
                    good = false;
                }
                None => {
                    ctx.say(
                        "todo",
                        &format!(
                            "Rust: {} --version failed ({}); repair the toolchain (rustup update stable) or install one with: {RUSTUP_COMMAND}",
                            cargo.display(),
                            o.first_error_line()
                        ),
                    );
                    good = false;
                }
            }
        }
    }

    let clt = ctx.run(Cmd::new(tool::XCODE_SELECT).arg("-p"));
    let tools_there = [tool::CODESIGN, tool::DITTO]
        .iter()
        .all(|t| ctx.fs.exists(Path::new(t)));
    if clt.ok() && tools_there {
        ctx.say(
            "ok",
            &format!("Command Line Tools at {}", clt.stdout.trim()),
        );
    } else {
        ctx.say(
            "todo",
            "Command Line Tools are missing (codesign, ditto, the linker). Install them with: xcode-select --install, then run setup again",
        );
        good = false;
    }
    good
}

/// Picks the signing identity by name: `--identity`, else the single valid
/// Apple Development identity. Prints names only.
pub fn pick_identity(ctx: &Ctx, requested: Option<&str>) -> Option<String> {
    let o = ctx.run(Cmd::new(tool::SECURITY).args(["find-identity", "-v", "-p", "codesigning"]));
    if !o.ok() {
        ctx.say(
            "todo",
            &format!(
                "signing: security find-identity failed ({}); unlock the login keychain, then run setup again",
                o.first_error_line()
            ),
        );
        return None;
    }
    let ids = identity::parse(&o.stdout);
    match identity::choose(&ids, requested) {
        Choice::Chosen(name) => {
            ctx.say("ok", &format!("signing identity: {name}"));
            Some(name)
        }
        Choice::None => {
            ctx.say("todo", identity::NO_IDENTITY_TODO);
            None
        }
        Choice::Many(names) => {
            ctx.say(
                "todo",
                &format!(
                    "signing: {} Apple Development identities; choose one with --identity \"<name>\": {}",
                    names.len(),
                    names.join(", ")
                ),
            );
            None
        }
        Choice::NotFound(name) => {
            ctx.say(
                "todo",
                &format!(
                    "signing: {name:?} is not a valid signing identity in the keychain (valid: {})",
                    if ids.names.is_empty() {
                        "none".to_string()
                    } else {
                        ids.names.join(", ")
                    }
                ),
            );
            None
        }
    }
}

/// The certificate's last valid day for an identity name (`YYYY-MM-DD`),
/// the latest among certificates with that name. Only the date leaves here.
pub fn cert_expiry(ctx: &Ctx, identity: &str) -> Option<String> {
    let o =
        ctx.run(Cmd::new(tool::SECURITY).args(["find-certificate", "-a", "-c", identity, "-p"]));
    if !o.ok() {
        return None;
    }
    let mut best: Option<String> = None;
    for pem in pem_blocks(&o.stdout) {
        let d = ctx.run(
            Cmd::new(tool::OPENSSL)
                .args(["x509", "-noout", "-enddate"])
                .stdin(pem.into_bytes()),
        );
        if let Some(date) = time::parse_not_after(&d.stdout)
            && best.as_ref().is_none_or(|b| date > *b)
        {
            best = Some(date);
        }
    }
    best
}

fn pem_blocks(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    for line in s.lines() {
        if line.starts_with("-----BEGIN CERTIFICATE-----") {
            cur = Some(String::new());
        }
        if let Some(c) = cur.as_mut() {
            c.push_str(line);
            c.push('\n');
        }
        if line.starts_with("-----END CERTIFICATE-----")
            && let Some(c) = cur.take()
        {
            out.push(c);
        }
    }
    out
}

/// A signed prod bundle in the checkout's target/bundle/prod.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    pub app: PathBuf,
    pub dr: String,
    pub helper_dr: String,
    pub version: String,
    pub commit: String,
}

impl Built {
    pub fn info(
        &self,
        identity: &str,
        expiry: Option<String>,
        checkout: &Path,
        now: u64,
    ) -> BuildInfo {
        BuildInfo {
            identity: identity.to_string(),
            cert_expiry: expiry,
            dr: self.dr.clone(),
            helper_dr: self.helper_dr.clone(),
            checkout: checkout.display().to_string(),
            version: self.version.clone(),
            commit: self.commit.clone(),
            installed_at: time::iso(now),
        }
    }
}

/// `scripts/bundle.sh --variant prod --identity <name>`, which runs
/// `cargo build --release --workspace --bins` with the build environment the
/// scripts share (commit stamp, deployment target, toolchain path), then
/// assembles and signs; reads back the DR files it wrote.
pub fn build_and_sign(ctx: &Ctx, repo: &Path, identity: &str) -> Result<Built, String> {
    ctx.more("building: cargo build --release --workspace --bins, then scripts/bundle.sh --variant prod (output below)");
    let script = repo.join("scripts").join("bundle.sh");
    let s = ctx.run(
        Cmd::new(script.to_string_lossy())
            .args(["--variant", "prod", "--identity", identity])
            .cwd(repo)
            .show_output(),
    );
    if !s.ok() {
        return Err(format!(
            "the build failed (scripts/bundle.sh --variant prod, exit {}); see the messages above",
            s.code
        ));
    }
    let out = Ctx::prod_out(repo);
    let app = out.join(fm_proto::paths::Variant::Prod.bundle_name());
    let dr_text = ctx
        .read_string(&out.join("app.dr.txt"))
        .ok_or("bundle.sh did not write app.dr.txt")?;
    let helper_dr = ctx
        .read_string(&out.join("helper.dr.txt"))
        .unwrap_or_default();
    let plist = app.join("Contents").join("Info.plist");
    let read = |key: &str| {
        let o = ctx.run(Cmd::new(tool::PLUTIL).args([
            "-extract".as_ref(),
            key.as_ref(),
            "raw".as_ref(),
            "-o".as_ref(),
            "-".as_ref(),
            plist.as_os_str(),
        ]));
        o.stdout.trim().to_string()
    };
    let built = Built {
        dr: dr::normalize(&dr_text),
        helper_dr: dr::normalize(&helper_dr),
        version: read("CFBundleShortVersionString"),
        commit: read("FMGitCommit"),
        app,
    };
    ctx.say(
        "ok",
        &format!(
            "built and signed Familiar for Mac {} ({}) in {}",
            built.version,
            built.commit,
            out.display()
        ),
    );
    Ok(built)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_versions() {
        assert_eq!(
            parse_cargo_version("cargo 1.99.1 (abc123 2026-11-01)"),
            Some((1, 99, 1))
        );
        assert_eq!(
            parse_cargo_version("cargo 1.100.0-nightly"),
            Some((1, 100, 0))
        );
        assert_eq!(parse_cargo_version(""), None);
    }

    #[test]
    fn pem_split() {
        let s = "-----BEGIN CERTIFICATE-----\nAAA\n-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nBBB\n-----END CERTIFICATE-----\n";
        let b = pem_blocks(s);
        assert_eq!(b.len(), 2);
        assert!(b[1].contains("BBB"));
    }
}
