//! `familiar-mac doctor [--json]` (DESIGN 14.4), the M1 checks. Read-only:
//! it never writes a file, never starts `claude` (which rewrites
//! `~/.claude.json` as it starts) and never checks a grant itself; grants and
//! the responsibility result come from the running app.

use std::path::{Path, PathBuf};

use fm_proto::paths::Variant;
use serde::Serialize;
use serde_json::Value;

use crate::appstatus::{self, AppStatus};
use crate::buildinfo::{self, BuildInfo};
use crate::ctx::{Ctx, tool};
use crate::register::{self, SERVER};
use crate::sys::Cmd;
use crate::{dr, lsreg, time};

/// Days before the certificate's expiry that doctor starts warning.
pub const EXPIRY_WARN_DAYS: i64 = 60;

/// One line of the report.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    /// Passing, but needs attention soon (certificate expiry).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub warn: bool,
    pub detail: String,
    /// What to do about it, when not ok or warned.
    pub hint: Option<String>,
}

fn pass(name: &str, detail: impl Into<String>) -> Check {
    Check {
        name: name.into(),
        ok: true,
        warn: false,
        detail: detail.into(),
        hint: None,
    }
}

fn fail(name: &str, detail: impl Into<String>, hint: impl Into<String>) -> Check {
    Check {
        name: name.into(),
        ok: false,
        warn: false,
        detail: detail.into(),
        hint: Some(hint.into()),
    }
}

fn warn(name: &str, detail: impl Into<String>, hint: impl Into<String>) -> Check {
    Check {
        warn: true,
        ok: true,
        ..fail(name, detail, hint)
    }
}

fn plist_value(ctx: &Ctx, plist: &Path, key: &str) -> Option<String> {
    let o = ctx.run(Cmd::new(tool::PLUTIL).args([
        "-extract".as_ref(),
        key.as_ref(),
        "raw".as_ref(),
        "-o".as_ref(),
        "-".as_ref(),
        plist.as_os_str(),
    ]));
    let v = o.stdout.trim().to_string();
    (o.ok() && !v.is_empty()).then_some(v)
}

/// Installed version equals the checkout's HEAD.
fn check_version(ctx: &Ctx, app: &Path, repo: Option<&Path>) -> Check {
    let plist = app.join("Contents").join("Info.plist");
    let version = plist_value(ctx, &plist, "CFBundleShortVersionString").unwrap_or_default();
    let Some(commit) = plist_value(ctx, &plist, "FMGitCommit") else {
        return fail(
            "version",
            "the installed app does not say which commit it was built from",
            "run ./familiar-mac update in the checkout",
        );
    };
    let Some(repo) = repo else {
        return fail(
            "version",
            format!("installed {version} ({commit}); no checkout known to compare with"),
            "run doctor through ./familiar-mac doctor in the checkout, or run setup again to record it",
        );
    };
    let head = ctx.run(
        Cmd::new(tool::GIT)
            .arg("-C")
            .arg(repo)
            .args(["rev-parse", "HEAD"]),
    );
    if !head.ok() {
        return fail(
            "version",
            format!(
                "cannot read HEAD of {} ({})",
                repo.display(),
                head.first_error_line()
            ),
            "check that the checkout exists and is a git repository",
        );
    }
    let head = head.stdout.trim();
    if commit.len() >= 7 && head.starts_with(&commit) {
        pass(
            "version",
            format!("installed {version} ({commit}) is the checkout's HEAD"),
        )
    } else {
        fail(
            "version",
            format!(
                "installed {version} ({commit}), checkout HEAD is {}",
                &head[..head.len().min(12)]
            ),
            "run ./familiar-mac update",
        )
    }
}

/// Signature valid, signed by the recorded identity, DR equal to build.json.
fn check_signature(ctx: &Ctx, app: &Path, build: Option<&BuildInfo>) -> Check {
    let v = ctx.run(
        Cmd::new(tool::CODESIGN)
            .args(["--verify", "--strict", "--deep"])
            .arg(app),
    );
    if !v.ok() {
        return fail(
            "signature",
            format!("codesign --verify failed: {}", v.first_error_line()),
            "run ./familiar-mac update to rebuild and reinstall",
        );
    }
    let Some(build) = build else {
        return fail(
            "signature",
            "valid, but there is no build.json to compare the requirement with",
            "run ./familiar-mac setup to record it",
        );
    };
    let req = fm_sec::requirement_text(Variant::Prod.bundle_id(), &build.identity);
    let r = ctx.run(
        Cmd::new(tool::CODESIGN)
            .args(["--verify", "-R"])
            .arg(format!("={req}"))
            .arg(app),
    );
    if !r.ok() {
        return fail(
            "signature",
            format!(
                "not signed by {} as {}",
                build.identity,
                Variant::Prod.bundle_id()
            ),
            "run ./familiar-mac update (add --accept-regrant if the identity changed on purpose)",
        );
    }
    let d = ctx.run(Cmd::new(tool::CODESIGN).args(["-d", "-r-"]).arg(app));
    if !d.ok() || dr::normalize(&d.stdout) != dr::normalize(&build.dr) {
        return fail(
            "signature",
            "the installed app's designated requirement differs from build.json, so the grants may not apply to it",
            "run ./familiar-mac update --accept-regrant, then switch Familiar for Mac back on in Privacy & Security > Accessibility",
        );
    }
    pass(
        "signature",
        format!(
            "valid, signed by {}, requirement matches build.json",
            build.identity
        ),
    )
}

/// Warns 60 days before the certificate expires.
pub fn check_certificate(now: u64, build: Option<&BuildInfo>) -> Check {
    let renew = "renew it in Xcode > Settings > Accounts (Manage Certificates), then run ./familiar-mac update --accept-regrant";
    let Some(date) = build.and_then(|b| b.cert_expiry.clone()) else {
        return warn(
            "certificate",
            "expiry date unknown (not in build.json)",
            "run ./familiar-mac setup again to record it",
        );
    };
    match time::days_until(now, &date) {
        None => warn(
            "certificate",
            format!("cannot read the expiry date {date:?}"),
            "run ./familiar-mac setup again to record it",
        ),
        Some(d) if d < 0 => fail("certificate", format!("expired on {date}"), renew),
        Some(d) if d <= EXPIRY_WARN_DAYS => warn(
            "certificate",
            format!("expires on {date}, in {d} days"),
            renew,
        ),
        Some(d) => pass("certificate", format!("valid until {date} ({d} days)")),
    }
}

/// Exactly one LaunchServices registration outside the Trash, the installed one.
fn check_launchservices(ctx: &Ctx, app: &Path) -> Check {
    let id = Variant::Prod.bundle_id();
    let d = ctx.run(Cmd::new(tool::LSREGISTER).arg("-dump"));
    if !d.ok() {
        return fail(
            "launchservices",
            format!("lsregister -dump failed: {}", d.first_error_line()),
            "run doctor again",
        );
    }
    let all = lsreg::registrations(&d.stdout, id);
    let outside: Vec<&String> = all.iter().filter(|p| !lsreg::in_trash(p)).collect();
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let installed = canon(app);
    let is_installed = |p: &&String| canon(Path::new(p.as_str())) == installed;
    match outside.as_slice() {
        [one] if is_installed(one) => pass(
            "launchservices",
            format!("one registration of {id}, the installed copy"),
        ),
        [] => fail(
            "launchservices",
            format!("{id} is not registered with LaunchServices"),
            format!("start it once: open -g -j -a '{}'", app.display()),
        ),
        many => {
            let others: Vec<&str> = many
                .iter()
                .filter(|p| !is_installed(p))
                .map(|p| p.as_str())
                .collect();
            fail(
                "launchservices",
                format!(
                    "{} registrations of {id} outside the Trash; other copies: {}",
                    many.len(),
                    others.join(", ")
                ),
                format!(
                    "move the other copies to the Trash, or unregister each with: {} -u '<path>'",
                    tool::LSREGISTER
                ),
            )
        }
    }
}

/// The app's executable inside every Familiar for Mac bundle (installed,
/// dev or a test bundle).
const APP_EXECUTABLE: &str = "familiar-mac-app";

/// The running copies of Familiar for Mac in `ps -axo pid=,comm=` output
/// (on macOS `comm` is the executable's full path), as "pid path".
pub fn copies_in(ps: &str) -> Vec<String> {
    ps.lines()
        .map(str::trim)
        .filter(|l| {
            l.split_once(' ').is_some_and(|(_, path)| {
                Path::new(path.trim()).file_name() == Some(APP_EXECUTABLE.as_ref())
            })
        })
        .map(str::to_string)
        .collect()
}

/// The running copies of Familiar for Mac; `Err` when `ps` failed.
pub fn running_copies(ctx: &Ctx) -> Result<Vec<String>, String> {
    let out = ctx.run(Cmd::new("ps").args(["-axo", "pid=,comm="]));
    if out.ok() {
        Ok(copies_in(&out.stdout))
    } else {
        Err(out.first_error_line())
    }
}

/// The stop key (Control-Option-Command-period) works only in the one copy
/// that registered it: fails when more than one copy of Familiar for Mac
/// runs, or when the app reports it could not register the key.
fn stop_key_check(copies: Result<Vec<String>, String>, unavailable: Option<bool>) -> Check {
    let n = match copies {
        Ok(c) if c.len() > 1 => {
            return fail(
                "stop_key",
                format!(
                    "{} copies of Familiar for Mac are running ({}); only one can hold the stop key",
                    c.len(),
                    c.join("; ")
                ),
                "quit the other copy (often a dev build) from its menu, then quit and start Familiar for Mac again so it takes the stop key",
            );
        }
        Ok(c) => c.len(),
        Err(e) => {
            return fail(
                "stop_key",
                format!("cannot list running processes ({e})"),
                "run ps -axo pid=,comm= and look for familiar-mac-app",
            );
        }
    };
    match unavailable {
        Some(true) => fail(
            "stop_key",
            "the app could not register Control-Option-Command-period: another app holds it",
            "quit the app that uses Control-Option-Command-period, then quit and start Familiar for Mac again",
        ),
        Some(false) => pass(
            "stop_key",
            "Control-Option-Command-period is registered, one copy running",
        ),
        None if n == 0 => pass("stop_key", "no copy of Familiar for Mac is running"),
        None => pass(
            "stop_key",
            "one copy running (the app did not report the key itself)",
        ),
    }
}

fn check_stop_key(ctx: &Ctx, unavailable: Option<bool>) -> Check {
    stop_key_check(running_copies(ctx), unavailable)
}

fn app_checks(ctx: &Ctx, app: &Path, status: &Result<AppStatus, String>) -> Vec<Check> {
    let start = format!(
        "start it: open -g -j -a '{}' (or from Finder); then run doctor again",
        app.display()
    );
    let st = match status {
        Ok(s) => s,
        Err(e) => {
            let not = "not checked: the app is not answering";
            return vec![
                fail("app", format!("not answering ({e})"), start.clone()),
                fail("responsibility", not, start.clone()),
                fail("grants", not, start.clone()),
                check_stop_key(ctx, None),
                fail("end_to_end", not, start),
            ];
        }
    };
    let mut v = vec![pass(
        "app",
        format!(
            "running and answering (version {}, commit {})",
            st.version.as_deref().unwrap_or("?"),
            st.commit.as_deref().unwrap_or("?")
        ),
    )];
    v.push(match &st.responsibility {
        Some(r) if r.ok => pass(
            "responsibility",
            format!("its own responsible process (checked with {})", r.method),
        ),
        Some(r) => fail(
            "responsibility",
            format!(
                "launched wrongly: responsible process {} is not the app ({}; checked with {})",
                r.responsible_pid
                    .map(|p| p.to_string())
                    .unwrap_or("?".into()),
                r.pid,
                r.method
            ),
            format!("quit it from its menu, then {start}"),
        ),
        None => fail(
            "responsibility",
            "the app did not report its responsibility check",
            "run ./familiar-mac update so app and helper match",
        ),
    });
    v.push(match &st.grants {
        Some(g) if g.accessibility => pass(
            "grants",
            format!(
                "Accessibility on, Screen Recording {} (as the app reports them)",
                if g.screen_recording { "on" } else { "off (optional)" }
            ),
        ),
        Some(_) => fail(
            "grants",
            "Accessibility is off for Familiar for Mac (as the app reports it)",
            "switch Familiar for Mac on in System Settings > Privacy & Security > Accessibility; not in that list? click the Familiar for Mac menu bar icon, then Permissions > Fix... and Grant",
        ),
        None => fail(
            "grants",
            "the app did not report its grants",
            "run ./familiar-mac update so app and helper match",
        ),
    });
    v.push(check_stop_key(ctx, st.stop_key_unavailable));
    let helper = crate::ctx::helper_in(app);
    let e = ctx.run(Cmd::new(helper.to_string_lossy()).args(["call", "mac_context", "{}"]));
    v.push(if e.ok() && e.stdout.contains("Finder") {
        pass("end_to_end", "mac_context through the helper lists Finder")
    } else if e.ok() {
        fail(
            "end_to_end",
            "mac_context answered but did not list Finder",
            "check the grants line above; then run familiar-mac selftest",
        )
    } else {
        fail(
            "end_to_end",
            format!("mac_context failed: {}", e.first_error_line()),
            "check the lines above; then run familiar-mac selftest",
        )
    });
    v
}

fn check_claude(ctx: &Ctx, helper: &Path) -> Check {
    match register::claude_entry(ctx) {
        Err(e) => fail(
            "claude_code",
            e,
            "fix ~/.claude.json, then run ./familiar-mac setup",
        ),
        Ok(None) if ctx.claude.is_none() => {
            pass("claude_code", "Claude Code is not installed (skipped)")
        }
        Ok(None) => fail(
            "claude_code",
            format!("no user-scope \"{SERVER}\" entry"),
            "run ./familiar-mac setup",
        ),
        Ok(Some(e)) if register::claude_entry_ok(&e, helper) => pass(
            "claude_code",
            format!(
                "\"{SERVER}\" runs the installed helper, timeout {} s",
                register::CLAUDE_TIMEOUT_MS / 1000
            ),
        ),
        Ok(Some(e)) => fail(
            "claude_code",
            format!(
                "\"{SERVER}\" runs {} with timeout {}; want {} with timeout {}",
                e.get("command").and_then(Value::as_str).unwrap_or("?"),
                e.get("timeout")
                    .map(Value::to_string)
                    .unwrap_or("none".into()),
                helper.display(),
                register::CLAUDE_TIMEOUT_MS
            ),
            "run ./familiar-mac setup",
        ),
    }
}

fn check_pi(ctx: &Ctx, helper: &Path) -> Check {
    if !ctx.fs.is_dir(&ctx.pi_dir()) {
        return pass("pi", "pi is not installed (no ~/.pi/agent; skipped)");
    }
    match register::pi_entry_now(ctx) {
        Err(e) => fail(
            "pi",
            e,
            "fix ~/.pi/agent/mcp.json, then run ./familiar-mac setup",
        ),
        Ok(None) => fail(
            "pi",
            format!("no \"{SERVER}\" entry in ~/.pi/agent/mcp.json"),
            "run ./familiar-mac setup",
        ),
        Ok(Some(e)) if register::pi_entry_ok(&e, helper) => pass(
            "pi",
            format!(
                "\"{SERVER}\" runs the installed helper, timeout {} s, direct",
                e.get("timeout").and_then(Value::as_u64).unwrap_or(0)
            ),
        ),
        Ok(Some(_)) => fail(
            "pi",
            format!(
                "\"{SERVER}\" does not run {} with timeout of at least {} s and direct exposure",
                helper.display(),
                register::PI_TIMEOUT_S
            ),
            "run ./familiar-mac setup",
        ),
    }
}

fn check_settings(ctx: &Ctx) -> Check {
    let p = ctx.env.settings_path(Variant::Prod);
    if !ctx.fs.exists(&p) {
        return pass("settings", "defaults (no settings.json yet)");
    }
    let parsed = ctx
        .read_string(&p)
        .and_then(|t| serde_json::from_str::<Value>(&t).ok());
    match parsed {
        Some(v) if v.is_object() => pass("settings", format!("{} is valid", p.display())),
        _ => fail(
            "settings",
            format!("{} is not a valid JSON object", p.display()),
            "fix it, or move it to the Trash so the app starts from the defaults",
        ),
    }
}

fn check_audit(ctx: &Ctx) -> Check {
    let root = ctx.env.audit_root();
    if ctx.fs.is_dir(&root) {
        return if ctx.fs.writable(&root) {
            pass("audit_folder", format!("{} is writable", root.display()))
        } else {
            fail(
                "audit_folder",
                format!("{} is not writable", root.display()),
                format!("check its owner and mode: ls -ld '{}'", root.display()),
            )
        };
    }
    let mut up: Option<PathBuf> = root.parent().map(Path::to_path_buf);
    while let Some(p) = up {
        if ctx.fs.is_dir(&p) {
            return if ctx.fs.writable(&p) {
                pass(
                    "audit_folder",
                    format!("{} will be created on the first call", root.display()),
                )
            } else {
                fail(
                    "audit_folder",
                    format!(
                        "{} cannot be created ({} is not writable)",
                        root.display(),
                        p.display()
                    ),
                    format!("check its owner and mode: ls -ld '{}'", p.display()),
                )
            };
        }
        up = p.parent().map(Path::to_path_buf);
    }
    fail("audit_folder", "no existing parent folder", "check HOME")
}

/// Every MCP entry, in both clients (Claude Code's project entries too),
/// whose command is a dev build.
pub fn dev_registrations(ctx: &Ctx) -> Vec<String> {
    let mut found = Vec::new();
    let mut scan = |label: &str, servers: &serde_json::Map<String, Value>| {
        for (name, e) in servers {
            if let Some(c) = e.get("command").and_then(Value::as_str)
                && register::is_dev_command(c)
            {
                found.push(format!("{label} \"{name}\""));
            }
        }
    };
    if let Ok(s) = register::servers(ctx, &ctx.claude_json()) {
        scan("Claude Code", &s);
    }
    if let Some(projects) = ctx
        .read_string(&ctx.claude_json())
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("projects").and_then(Value::as_object).cloned())
    {
        for (dir, p) in projects {
            if let Some(s) = p.get("mcpServers").and_then(Value::as_object) {
                scan(&format!("Claude Code (project {dir})"), s);
            }
        }
    }
    if let Ok(s) = register::servers(ctx, &ctx.pi_json()) {
        scan("pi", &s);
    }
    found
}

fn check_dev(ctx: &Ctx) -> Check {
    let found = dev_registrations(ctx);
    if found.is_empty() {
        pass("dev_not_registered", "no MCP entry runs a dev build")
    } else {
        fail(
            "dev_not_registered",
            format!("a dev build is registered: {}", found.join(", ")),
            "remove it (claude mcp remove <name>, or edit ~/.pi/agent/mcp.json); agents use only the installed app",
        )
    }
}

/// The M1 checks, in the order things usually break.
pub fn checks(ctx: &Ctx, repo: Option<&Path>) -> Vec<Check> {
    let app = ctx.installed_app();
    let helper = ctx.installed_helper();
    let mut v = Vec::new();
    let build = buildinfo::read(ctx, &ctx.build_json());
    if ctx.fs.is_dir(&app) {
        v.push(pass("installed", format!("{}", app.display())));
        let b = build.as_ref().ok().and_then(Option::as_ref);
        if let Err(e) = &build {
            v.push(fail(
                "build_json",
                e.clone(),
                "run ./familiar-mac setup again to rewrite it",
            ));
        }
        v.push(check_version(ctx, &app, repo));
        v.push(check_signature(ctx, &app, b));
        v.push(check_certificate(ctx.clock.now(), b));
        v.push(check_launchservices(ctx, &app));
        let status = appstatus::query(ctx, &helper);
        v.extend(app_checks(ctx, &app, &status));
        v.push(crate::bridgecheck::bridge_check(ctx, &status));
    } else {
        v.push(fail(
            "installed",
            format!(
                "Familiar for Mac is not installed ({} does not exist)",
                app.display()
            ),
            "run ./familiar-mac setup in the checkout (~/git/familiar-mac)",
        ));
    }
    v.push(check_claude(ctx, &helper));
    v.push(check_pi(ctx, &helper));
    v.push(check_settings(ctx));
    v.push(check_audit(ctx));
    v.push(check_dev(ctx));
    v
}

/// The checkout to compare with: `--repo`, else the one build.json recorded.
pub fn repo_for(ctx: &Ctx, given: Option<&Path>) -> Option<PathBuf> {
    given.map(Path::to_path_buf).or_else(|| {
        buildinfo::read(ctx, &ctx.build_json())
            .ok()
            .flatten()
            .map(|b| PathBuf::from(b.checkout))
            .filter(|p| !p.as_os_str().is_empty())
    })
}

/// Prints the checks as lines (through `ctx.say`) or as JSON. Returns
/// whether every check passed.
pub fn report(ctx: &Ctx, checks: &[Check], json: bool) -> bool {
    let all_ok = checks.iter().all(|c| c.ok);
    if json {
        // A struct, not a JSON value, so the keys keep this order.
        #[derive(Serialize)]
        struct Out<'a> {
            ok: bool,
            checks: &'a [Check],
        }
        let v = Out { ok: all_ok, checks };
        ctx.con
            .out(&serde_json::to_string_pretty(&v).expect("checks serialize"));
        return all_ok;
    }
    for c in checks {
        let state = if !c.ok {
            "fail"
        } else if c.warn {
            "warn"
        } else {
            "ok"
        };
        ctx.say(state, &format!("{}: {}", c.name, c.detail));
        if let Some(h) = &c.hint
            && (!c.ok || c.warn)
        {
            ctx.more(h);
        }
    }
    all_ok
}

/// `doctor [--json] [--repo <checkout>]`: exit 0 when every check passed.
pub fn run(ctx: &Ctx, repo: Option<&Path>, json: bool) -> i32 {
    let repo = repo_for(ctx, repo);
    let cs = checks(ctx, repo.as_deref());
    if report(ctx, &cs, json) { 0 } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_with_expiry(date: &str) -> BuildInfo {
        BuildInfo {
            cert_expiry: Some(date.into()),
            ..BuildInfo::default()
        }
    }

    #[test]
    fn expiry_warns_inside_sixty_days() {
        let now = time::days_from_civil(2027, 1, 1) as u64 * 86_400 + 3600;
        let at = |days: i64| time::date(now + (days as u64) * 86_400);
        let c59 = check_certificate(now, Some(&build_with_expiry(&at(59))));
        assert!(c59.ok && c59.warn, "{c59:?}");
        assert!(c59.hint.as_deref().unwrap().contains("Xcode"));
        let c61 = check_certificate(now, Some(&build_with_expiry(&at(61))));
        assert!(c61.ok && !c61.warn, "{c61:?}");
        let c60 = check_certificate(now, Some(&build_with_expiry(&at(60))));
        assert!(c60.warn);
        let past = check_certificate(now, Some(&build_with_expiry("2026-12-01")));
        assert!(!past.ok);
    }

    #[test]
    fn stop_key_fails_with_two_copies_or_when_the_app_says_so() {
        let one = "  101 /usr/sbin/cfprefsd\n  812 /Users/u/Applications/Familiar for Mac.app/Contents/MacOS/familiar-mac-app\n  900 /Users/u/Applications/Familiar for Mac.app/Contents/Helpers/familiar-mac\n";
        let two = format!(
            "{one}  913 /Users/u/git/familiar-mac/target/bundle/dev/Familiar for Mac (dev).app/Contents/MacOS/familiar-mac-app\n"
        );
        assert_eq!(copies_in(one).len(), 1);
        assert!(copies_in(one)[0].starts_with("812 "));
        assert!(stop_key_check(Ok(copies_in(one)), Some(false)).ok);
        assert!(stop_key_check(Ok(copies_in(one)), None).ok);
        let c = stop_key_check(Ok(copies_in(one)), Some(true));
        assert!(!c.ok);
        assert!(c.detail.contains("another app holds it"), "{}", c.detail);
        let c = stop_key_check(Ok(copies_in(&two)), Some(false));
        assert!(!c.ok);
        assert!(c.detail.starts_with("2 copies"), "{}", c.detail);
        assert!(c.detail.contains("913 "), "{}", c.detail);
        assert!(!stop_key_check(Err("ps: not found".into()), Some(false)).ok);
    }

    #[test]
    fn json_shape() {
        let c = fail("installed", "no", "run setup");
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"name":"installed","ok":false,"detail":"no","hint":"run setup"})
        );
        let w = serde_json::to_value(warn("certificate", "soon", "renew")).unwrap();
        assert_eq!(w["warn"], true);
    }
}
