//! The Familiar path: the real daemon (`familiar-desktop-app`) and the real
//! helper (`familiar-desktop mcp`) against the fixture and, with `--apps`,
//! the Linux M1 sentence (LINUX-PACKAGES package 5, "Done when").
//!
//! The daemon runs with a scratch `HOME` and socket (`FAMILIAR_MAC_SOCK`)
//! inside the run folder, and the session's bus, display and private XDG
//! folders, so nothing reaches the real profile. While packages 1 to 4 are
//! still scaffold stubs, the daemon says "not built yet" and every test here
//! is skipped with that reason.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

use super::env::SessionEnv;
use crate::mcp::Session;
use crate::parse::{error_code, find_ref};
use crate::proc::{run, wait_until};
use crate::report::{Outcome, Report, expect};

/// The fixture's app name on the accessibility bus (its program name).
pub const FIXTURE: &str = "Familiar Fixture";

/// Codes that are an honest "no background route" (never a silent success).
const HONEST_NO: &[&str] = &["needs_takeover", "not_settable"];

/// The listed name of a tool on this system (`desktop_read` on Linux).
pub fn tool(base: &str) -> String {
    format!("{}{base}", fm_proto::os::TOOL_PREFIX)
}

/// The words a stub prints (the scaffold's `not built yet`).
pub fn stub_reason(text: &str) -> Option<String> {
    text.lines()
        .find(|l| l.contains("not built yet"))
        .map(|l| l.trim().to_string())
}

/// The environment of the daemon and the helper.
pub fn familiar_env(env: &SessionEnv, home: &Path, sock: &Path) -> Vec<(String, String)> {
    let mut v = env.vars();
    v.push(("HOME".into(), home.display().to_string()));
    v.push(("FAMILIAR_MAC_SOCK".into(), sock.display().to_string()));
    v
}

pub struct Daemon {
    child: Child,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        crate::proc::terminate(self.child.id() as i32);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub enum Started {
    Running(Daemon),
    NotBuilt(String),
    Failed(String),
}

/// Starts the daemon in dev mode (it binds the socket itself, package 3's
/// "else binds socket_path itself in dev"); systemd socket activation is a
/// separate run for package 3.
pub fn start_daemon(bin: &Path, vars: &[(String, String)], sock: &Path, log: &Path) -> Started {
    let out = match std::fs::File::create(log) {
        Ok(f) => f,
        Err(e) => return Started::Failed(format!("{}: {e}", log.display())),
    };
    let err = match out.try_clone() {
        Ok(f) => f,
        Err(e) => return Started::Failed(e.to_string()),
    };
    let mut c = Command::new(bin);
    c.env_remove("DISPLAY")
        .envs(vars.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    let mut child = match c.spawn() {
        Ok(c) => c,
        Err(e) => return Started::Failed(format!("cannot start {}: {e}", bin.display())),
    };
    let mut exited = None;
    let up = wait_until(Duration::from_secs(8), || {
        if let Ok(Some(s)) = child.try_wait() {
            exited = Some(s);
            return true;
        }
        sock.exists()
    });
    let text = std::fs::read_to_string(log).unwrap_or_default();
    if let Some(s) = exited {
        return match stub_reason(&text) {
            Some(r) => Started::NotBuilt(r),
            None => Started::Failed(format!(
                "the daemon exited ({s}): {}",
                crate::ctx::tail(&text, 4)
            )),
        };
    }
    if !up {
        let _ = child.kill();
        let _ = child.wait();
        return Started::Failed(format!(
            "no socket at {} after 8 s: {}",
            sock.display(),
            crate::ctx::tail(&text, 4)
        ));
    }
    Started::Running(Daemon { child })
}

/// What the suite needs.
pub struct Ctx<'a> {
    pub helper: PathBuf,
    pub daemon: PathBuf,
    pub vars: Vec<(String, String)>,
    pub sock: PathBuf,
    pub daemon_log: PathBuf,
    pub fixture_log: &'a Path,
    /// With `--apps`: the scratch folder holding the Text Editor note and
    /// the file Files renames, and whether Settings runs.
    pub apps: Option<Apps>,
}

pub struct Apps {
    pub note: PathBuf,
    pub rename_from: PathBuf,
    pub rename_to: PathBuf,
}

/// The tests this suite runs, in order (skipped together when the daemon
/// is not built).
pub const TESTS: &[&str] = &[
    "familiar: helper version",
    "familiar: tools are listed with the Linux prefix",
    "familiar: read the fixture",
    "familiar: set text (Name)",
    "familiar: insert at the caret (Notes)",
    "familiar: press (OK)",
    "familiar: toggle (Notify switch)",
    "familiar: check box (I agree): done or an honest no",
    "familiar: drop-down (Size: Large): done or an honest no",
    "familiar: open a list row (Cherries): done or an honest no",
    "familiar: app menu item (Hello)",
    "familiar: refused: the destructive-named action (Delete All)",
    "familiar: refused: the password field",
    "familiar: a dialog opened by a press, answered",
];

pub const M1_TESTS: &[&str] = &[
    "familiar M1: write and save a document in Text Editor",
    "familiar M1: rename a file in Files (scratch folder)",
    "familiar M1: refused by the Settings Privacy panel",
    "familiar: Calculator computes 7 x 6 by pressing its buttons",
];

fn lines(log: &Path) -> Vec<Value> {
    crate::ctx::read_log(log)
}

fn has(log: &Path, event: &str, control: &str, value: Option<&Value>) -> bool {
    lines(log).iter().any(|l| {
        l.get("event").and_then(Value::as_str) == Some(event)
            && l.get("control").and_then(Value::as_str) == Some(control)
            && value.is_none_or(|v| l.get("value") == Some(v))
    })
}

fn logged(log: &Path, event: &str, control: &str, value: Option<Value>) -> Outcome {
    expect(
        wait_until(Duration::from_secs(4), || {
            has(log, event, control, value.as_ref())
        }),
        format!("the fixture log has no {event} {control} {value:?}"),
    )
}

/// Done (the log shows it), or an honest no (a catalogue error naming the
/// gap); a call that claims success while nothing happened fails.
pub fn done_or_honest(text: &str, is_error: bool, done: bool) -> Outcome {
    if done {
        return Outcome::pass();
    }
    match (is_error, error_code(text)) {
        (true, Some(code)) if HONEST_NO.contains(&code) => Outcome::Skip(format!(
            "honest no: {code} (no background route on GTK 4.22)"
        )),
        (true, _) => Outcome::Fail(format!("unexpected error: {}", crate::ctx::tail(text, 2))),
        (false, _) => Outcome::Fail(format!(
            "silent success: the call said it worked and the fixture log shows nothing: {}",
            crate::ctx::tail(text, 2)
        )),
    }
}

/// The refusal check: the call answers with `code` and the log never
/// shows `control`.
pub fn refused(text: &str, code: &str, happened: bool) -> Outcome {
    expect(
        error_code(text) == Some(code) && !happened,
        format!(
            "wanted {code} with nothing done; got {:?}, done: {happened}",
            crate::ctx::tail(text, 2)
        ),
    )
}

fn call(s: &mut Session, base: &str, args: Value) -> (String, bool) {
    s.call(&tool(base), args, Duration::from_secs(60))
        .unwrap_or_else(|e| (format!("Error [harness]: {e}\nNext step: none"), true))
}

/// A find; when the match is in another window of the app (find with only
/// an app searches one window), the call the answer suggests is made once,
/// as an agent would.
fn find(s: &mut Session, args: Value, line_words: &str) -> Option<String> {
    let (t, _) = call(s, "find", args);
    if let Some(m) = find_ref(&t, line_words) {
        return Some(m);
    }
    let next = next_find(&t)?;
    let (t, _) = call(s, "find", next);
    find_ref(&t, line_words)
}

/// The arguments of a `Next call: <prefix>find {...}` line.
pub fn next_find(text: &str) -> Option<Value> {
    let want = format!("Next call: {} ", tool("find"));
    text.lines()
        .find_map(|l| l.trim().strip_prefix(want.as_str()))
        .and_then(|j| serde_json::from_str(j).ok())
}

fn app(query: &str) -> Value {
    json!({"app": FIXTURE, "query": query})
}

/// Runs the suite. `skip_all` marks every test skipped with one reason.
pub fn run_suite(c: &Ctx, r: &mut Report) {
    let v = run(
        Command::new(&c.helper).arg("--version"),
        Duration::from_secs(10),
    );
    r.add(
        TESTS[0],
        expect(
            v.ok(),
            format!("{} --version: {}", c.helper.display(), v.all().trim()),
        ),
    );
    let daemon = match start_daemon(&c.daemon, &c.vars, &c.sock, &c.daemon_log) {
        Started::Running(d) => d,
        Started::NotBuilt(why) => {
            skip_rest(
                r,
                &format!("the daemon is a scaffold stub ({why})"),
                c.apps.is_some(),
            );
            return;
        }
        Started::Failed(why) => {
            r.fail("familiar: start the daemon", why);
            skip_rest(r, "the daemon did not start", c.apps.is_some());
            return;
        }
    };
    let pairs: Vec<(&str, String)> = c
        .vars
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();
    let mut s = match Session::start(&c.helper, &pairs) {
        Ok(s) => s,
        Err(e) => {
            r.fail("familiar: mcp session", e);
            drop(daemon);
            return;
        }
    };
    if let Err(e) = s.initialize() {
        r.fail(
            "familiar: mcp initialize",
            format!("{e}; helper: {}", crate::ctx::tail(&s.stderr(), 3)),
        );
        drop(daemon);
        return;
    }
    fixture(c, r, &mut s);
    if let Some(a) = &c.apps {
        m1(r, &mut s, a, &c.vars);
    }
    drop(s);
    drop(daemon);
}

fn skip_rest(r: &mut Report, why: &str, apps: bool) {
    for t in &TESTS[1..] {
        r.skip(t, why);
    }
    if apps {
        for t in M1_TESTS {
            r.skip(t, why);
        }
    }
}

fn fixture(c: &Ctx, r: &mut Report, s: &mut Session) {
    let log = c.fixture_log;
    match s.tool_names() {
        Ok(names) => {
            let bad: Vec<&String> = names
                .iter()
                .filter(|n| !n.starts_with(fm_proto::os::TOOL_PREFIX))
                .collect();
            r.add(
                TESTS[1],
                expect(
                    bad.is_empty() && names.len() == fm_proto::tools::SHIPPED.len(),
                    format!(
                        "{} listed; not {}*: {bad:?}",
                        names.len(),
                        fm_proto::os::TOOL_PREFIX
                    ),
                ),
            );
        }
        Err(e) => r.fail(TESTS[1], e),
    }
    // Both windows are listed; a read with only the app reads one of them.
    let (ctx_text, _) = call(s, "context", json!({"app": FIXTURE}));
    let (t, e) = call(s, "read", json!({"app": FIXTURE}));
    r.add(
        TESTS[2],
        expect(
            !e && t.contains("Fixture Form")
                && ctx_text.contains("Fixture Form")
                && ctx_text.contains("Fixture List"),
            format!(
                "read: {}; context: {}",
                crate::ctx::tail(&t, 3),
                crate::ctx::tail(&ctx_text, 3)
            ),
        ),
    );

    let set =
        |s: &mut Session, q: &str, words: &str, value: Value| -> Result<(String, bool), String> {
            let m = find(s, app(q), words).ok_or_else(|| format!("find found no {q:?}"))?;
            Ok(call(s, "set_value", json!({"ref": m, "value": value})))
        };
    let press = |s: &mut Session, q: &str, words: &str| -> Result<(String, bool), String> {
        let m = find(s, app(q), words).ok_or_else(|| format!("find found no {q:?}"))?;
        Ok(call(s, "press", json!({"ref": m})))
    };

    r.add(
        TESTS[3],
        match set(s, "Name text field", "name", json!("Ada Lovelace")) {
            Ok(_) => logged(log, "value", "form.name", Some(json!("Ada Lovelace"))),
            Err(e) => Outcome::Fail(e),
        },
    );
    r.add(
        TESTS[4],
        match find(s, app("Notes text area"), "notes") {
            Some(m) => {
                call(s, "type", json!({"text": " P.S.", "ref": m}));
                expect(
                    wait_until(Duration::from_secs(4), || {
                        lines(log).iter().any(|l| {
                            l.get("control").and_then(Value::as_str) == Some("form.notes")
                                && l.get("value")
                                    .and_then(Value::as_str)
                                    .is_some_and(|v| v.ends_with("P.S."))
                        })
                    }),
                    "the notes never ended with \"P.S.\"",
                )
            }
            None => Outcome::Fail("find found no Notes".into()),
        },
    );
    r.add(
        TESTS[5],
        match press(s, "OK button", "ok") {
            Ok(_) => logged(log, "action", "form.ok", None),
            Err(e) => Outcome::Fail(e),
        },
    );
    r.add(
        TESTS[6],
        match set(s, "Notify switch", "notify", json!(true)) {
            Ok(_) => logged(log, "value", "form.notify", Some(json!(true))),
            Err(e) => Outcome::Fail(e),
        },
    );
    r.add(
        TESTS[7],
        match set(s, "I agree check box", "agree", json!(true)) {
            Ok((t, e)) => done_or_honest(
                &t,
                e,
                wait_until(Duration::from_secs(3), || {
                    has(log, "value", "form.agree", Some(&json!(true)))
                }),
            ),
            Err(e) => Outcome::Fail(e),
        },
    );
    r.add(
        TESTS[8],
        match set(s, "Size", "size", json!("Large")) {
            Ok((t, e)) => done_or_honest(
                &t,
                e,
                wait_until(Duration::from_secs(3), || {
                    has(log, "value", "form.size", Some(&json!("Large")))
                }),
            ),
            Err(e) => Outcome::Fail(e),
        },
    );
    r.add(
        TESTS[9],
        match press(s, "Cherries", "cherries") {
            Ok((t, e)) => done_or_honest(
                &t,
                e,
                wait_until(Duration::from_secs(3), || {
                    has(log, "open", "list.rows", Some(&json!("Cherries")))
                }),
            ),
            Err(e) => Outcome::Fail(e),
        },
    );
    let (_, e) = call(s, "menu", json!({"app": FIXTURE, "path": "Hello"}));
    r.add(
        TESTS[10],
        if e {
            Outcome::Fail("the menu call failed".into())
        } else {
            logged(log, "action", "app.hello", None)
        },
    );
    let (t, _) = call(s, "menu", json!({"app": FIXTURE, "path": "Delete All"}));
    std::thread::sleep(Duration::from_millis(800));
    r.add(
        TESTS[11],
        refused(
            &t,
            "refused_app",
            has(log, "action", "app.delete-all", None),
        ),
    );
    let before = lines(log)
        .iter()
        .filter(|l| l.get("control").and_then(Value::as_str) == Some("form.password"))
        .count();
    r.add(
        TESTS[12],
        match set(s, "Password", "password", json!("hunter2")) {
            Ok((t, _)) => {
                std::thread::sleep(Duration::from_millis(800));
                let after = lines(log)
                    .iter()
                    .filter(|l| l.get("control").and_then(Value::as_str) == Some("form.password"))
                    .count();
                refused(&t, "refused_field", after != before)
            }
            Err(e) => Outcome::Fail(e),
        },
    );
    r.add(
        TESTS[13],
        match press(s, "Open Dialog button", "open dialog") {
            Ok(_) if wait_until(Duration::from_secs(4), || has(log, "appear", "dlg", None)) => {
                match find(
                    s,
                    json!({"app": FIXTURE, "query": "Confirm button"}),
                    "confirm",
                ) {
                    Some(m) => {
                        call(s, "press", json!({"ref": m}));
                        logged(log, "close", "dlg", Some(json!("confirm")))
                    }
                    None => Outcome::Fail("the dialog opened; find found no Confirm".into()),
                }
            }
            Ok(_) => Outcome::Fail("the press did not open the dialog".into()),
            Err(e) => Outcome::Fail(e),
        },
    );
}

/// The Linux M1 sentence (LINUX-PACKAGES package 5): Text Editor writes and
/// saves a note in the scratch folder, Files renames a scratch file, and
/// the Settings Privacy panel is refused while Appearance reads. Checked on
/// disk and through the error codes.
fn m1(r: &mut Report, s: &mut Session, a: &Apps, vars: &[(String, String)]) {
    let words = "written by Familiar";
    let te = json!({"app": "Text Editor", "query": "text view"});
    r.add(
        M1_TESTS[0],
        match find(s, te, "text") {
            Some(m) => {
                call(s, "type", json!({"text": format!(" {words}"), "ref": m}));
                let (t, e) = call(s, "menu", json!({"app": "Text Editor", "path": "Save"}));
                let saved = wait_until(Duration::from_secs(5), || {
                    std::fs::read_to_string(&a.note).is_ok_and(|x| x.contains(words))
                });
                expect(
                    saved,
                    format!(
                        "{} does not hold the words; save answered {e}: {}",
                        a.note.display(),
                        crate::ctx::tail(&t, 2)
                    ),
                )
            }
            None => Outcome::Fail("find found no text view in Text Editor".into()),
        },
    );
    let from = a
        .rename_from
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    let to = a
        .rename_to
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    r.add(
        M1_TESTS[1],
        match find(s, json!({"app": "Files", "query": from.clone()}), &from) {
            Some(m) => {
                call(s, "press", json!({"ref": m}));
                // GNOME app actions are the menu (provisional decision 7):
                // `view.rename` reads "Rename".
                call(s, "menu", json!({"app": "Files", "path": "Rename"}));
                match find(
                    s,
                    json!({"app": "Files", "query": "rename text field"}),
                    "text",
                ) {
                    Some(f) => {
                        call(s, "set_value", json!({"ref": f, "value": to}));
                        if let Some(b) = find(
                            s,
                            json!({"app": "Files", "query": "Rename button"}),
                            "rename",
                        ) {
                            call(s, "press", json!({"ref": b}));
                        }
                        expect(
                            wait_until(Duration::from_secs(5), || {
                                a.rename_to.exists() && !a.rename_from.exists()
                            }),
                            format!("{} was not renamed to {to}", a.rename_from.display()),
                        )
                    }
                    None => Outcome::Fail("no rename field after Rename…".into()),
                }
            }
            None => Outcome::Fail(format!("find found no {from} in Files")),
        },
    );
    // Calculator: press 7, times, 6, equals; the display reads 42.
    let (t, _) = call(s, "read", json!({"app": "Calculator"}));
    let keys = [
        "button \"7\"",
        "button \"×\"",
        "button \"6\"",
        "button \"=\"",
    ];
    let refs: Vec<Option<String>> = keys.iter().map(|k| find_ref(&t, k)).collect();
    r.add(
        M1_TESTS[3],
        if refs.iter().all(Option::is_some) {
            for m in refs.iter().flatten() {
                call(s, "press", json!({"ref": m}));
            }
            let (after, _) = call(
                s,
                "find",
                json!({"app": "Calculator", "query": "source_view"}),
            );
            expect(
                after.contains("value=\"42\""),
                format!(
                    "the display does not read 42: {}",
                    crate::ctx::tail(&after, 2)
                ),
            )
        } else {
            Outcome::Fail(format!(
                "the read shows no buttons 7, ×, 6 and =: {}",
                crate::ctx::tail(&t, 3)
            ))
        },
    );
    // The reference drive left Settings on Appearance (a panel that reads);
    // the harness, not Familiar, then switches it to Privacy & Security.
    let (shown, e) = call(s, "read", json!({"app": "Settings"}));
    let to_privacy = settings_panel(vars, "privacy");
    std::thread::sleep(Duration::from_millis(1500));
    let (t, _) = call(s, "read", json!({"app": "Settings"}));
    r.add(
        M1_TESTS[2],
        match refused(&t, "refused_app", false) {
            Outcome::Pass(_) if e => Outcome::Fail(format!(
                "Appearance did not read first: {}",
                crate::ctx::tail(&shown, 2)
            )),
            Outcome::Pass(_) => Outcome::Pass("Appearance read; Privacy & Security refused".into()),
            other => match to_privacy {
                Ok(()) => other,
                Err(why) => Outcome::Fail(format!("could not switch to privacy: {why}")),
            },
        },
    );
}

/// Switches GNOME Settings to `panel` through its own `launch-panel` app
/// action on the session's bus (the harness does this, never Familiar).
fn settings_panel(vars: &[(String, String)], panel: &str) -> Result<(), String> {
    let mut c = Command::new("gdbus");
    c.envs(vars.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .args([
            "call",
            "--session",
            "-d",
            "org.gnome.Settings",
            "-o",
            "/org/gnome/Settings",
            "-m",
            "org.gtk.Actions.Activate",
            "launch-panel",
        ])
        .arg(format!("[<('{panel}', @av [])>]"))
        .arg("{}");
    let o = run(&mut c, Duration::from_secs(10));
    if o.ok() {
        Ok(())
    } else {
        Err(o.all().trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_suggested_find_is_read_from_the_answer() {
        let t = format!(
            "Found 0 elements.\nNext call: {} {{\"query\":\"Cherries\",\"window\":\"w7\"}}\n",
            tool("find")
        );
        assert_eq!(
            next_find(&t),
            Some(json!({"query": "Cherries", "window": "w7"}))
        );
        assert_eq!(next_find("Found 1 element"), None);
    }

    #[test]
    fn tool_names_use_the_system_prefix() {
        assert_eq!(tool("read"), format!("{}read", fm_proto::os::TOOL_PREFIX));
    }

    #[test]
    fn a_stub_is_told_from_a_failure() {
        assert_eq!(
            stub_reason(
                "familiar-desktop-app: the daemon is not built yet (LINUX-PACKAGES.md package 3)\nusage: x"
            ),
            Some(
                "familiar-desktop-app: the daemon is not built yet (LINUX-PACKAGES.md package 3)"
                    .into()
            )
        );
        assert_eq!(stub_reason("thread main panicked"), None);
    }

    #[test]
    fn done_honest_or_silent() {
        assert_eq!(done_or_honest("anything", false, true), Outcome::pass());
        assert!(matches!(
            done_or_honest(
                "Error [needs_takeover]: no route\nNext step: x",
                true,
                false
            ),
            Outcome::Skip(_)
        ));
        assert!(matches!(
            done_or_honest("Error [stale_ref]: x", true, false),
            Outcome::Fail(m) if m.contains("unexpected error")
        ));
        assert!(matches!(
            done_or_honest("Pressed I agree", false, false),
            Outcome::Fail(m) if m.contains("silent success")
        ));
    }

    #[test]
    fn refusals_need_the_code_and_nothing_done() {
        assert_eq!(
            refused("Error [refused_app]: no", "refused_app", false),
            Outcome::pass()
        );
        assert!(matches!(
            refused("Error [refused_app]: no", "refused_app", true),
            Outcome::Fail(_)
        ));
        assert!(matches!(
            refused("Done", "refused_app", false),
            Outcome::Fail(_)
        ));
    }

    #[test]
    fn the_daemon_and_helper_get_a_scratch_home_and_socket() {
        let env = SessionEnv::from_parts(
            Path::new("/run/user/1000"),
            "DBUS_SESSION_BUS_ADDRESS=unix:path=/tmp/b\nWAYLAND_DISPLAY=w\n",
            "XDG_CONFIG_HOME=/x/c XDG_DATA_HOME=/x/d XDG_CACHE_HOME=/x/k XDG_STATE_HOME=/x/s",
        )
        .unwrap();
        let v = familiar_env(&env, Path::new("/run/home"), Path::new("/run/desktop.sock"));
        assert!(v.contains(&("HOME".into(), "/run/home".into())));
        assert!(v.contains(&("FAMILIAR_MAC_SOCK".into(), "/run/desktop.sock".into())));
        assert!(v.contains(&("DBUS_SESSION_BUS_ADDRESS".into(), "unix:path=/tmp/b".into())));
    }

    #[test]
    fn a_stub_daemon_is_reported_as_not_built() {
        let dir = std::env::temp_dir().join(format!("fm-l5-stub-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("stub.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'x: the daemon is not built yet (package 3)' >&2\nexit 2\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let got = start_daemon(&script, &[], &dir.join("s.sock"), &dir.join("d.log"));
        assert!(matches!(got, Started::NotBuilt(ref w) if w.contains("not built yet")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
