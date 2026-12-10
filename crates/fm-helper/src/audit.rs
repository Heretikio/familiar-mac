//! `familiar-mac audit` (DESIGN 12, M4): the audit trail at the terminal.
//! It reads `~/.config/familiar/audits/<session>/` directly and never talks
//! to the app, so it works when the app is not running. Typed text never
//! appears in its output (fm_proto::audit_view).

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use fm_proto::audit_view::{
    self as view, Filter, Outcome, SessionLog, TimeStyle, action_line, parse_since, read_all,
    read_all_and_follow, read_session, safe_record, session_line, session_text, summarize,
};
use serde_json::{Value, json};

pub const USAGE: &str = "usage: familiar-mac audit [command] [filters]

  list [--json]              sessions, newest first (the default command)
  show [<session>]           one session and its actions (default: the newest)
  follow [<session>]         the last 10 actions, then new ones as they are
                             written, until Ctrl-C (default: every session)
  export [<session>...] [--format jsonl|json|text] [--out <file>]
                             sessions as JSON lines (default), JSON or text,
                             to the terminal or a new file (default: every session)

filters (every command):
  --since <time>             30m, 2h, 1d, 1w (a bare number is minutes)
  --app <name>               part of the app's name or bundle id
  --verdict <outcome>[,...]  verified, no_change, unverifiable, ok, refused,
                             denied, error
  --refusals                 the same as --verdict refused,denied

Typed text is shown by its length only; a password field's input is never in
the audit at all. The files are under ~/.config/familiar/audits.";

/// What to run.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cmd {
    List {
        json: bool,
    },
    Show {
        session: Option<String>,
    },
    Follow {
        session: Option<String>,
    },
    Export {
        sessions: Vec<String>,
        format: Format,
        out: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Jsonl,
    Json,
    Text,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Parsed {
    cmd: Cmd,
    filter: Filter,
}

fn parse(args: &[String], now: SystemTime) -> Result<Parsed, String> {
    let mut it = args.iter().peekable();
    let sub = match it.peek().map(|s| s.as_str()) {
        Some("list" | "show" | "follow" | "export") => it.next().map(String::as_str),
        _ => None,
    };
    let mut filter = Filter::default();
    let mut positional: Vec<String> = Vec::new();
    let (mut json, mut format, mut out) = (false, None, None);
    let mut session_flag = None;
    while let Some(a) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match a.as_str() {
            "--since" => {
                let v = value("--since")?;
                let d = parse_since(&v)
                    .ok_or_else(|| format!("--since {v:?}: use 30m, 2h, 1d or 1w"))?;
                filter = filter.since_ago(d, now);
            }
            "--app" => filter.app = Some(value("--app")?),
            "--verdict" => {
                for v in value("--verdict")?.split(',').filter(|s| !s.is_empty()) {
                    let o = Outcome::parse(v).ok_or_else(|| {
                        format!(
                            "--verdict {v:?}: use one of {}",
                            Outcome::ALL.map(|o| o.as_str()).join(", ")
                        )
                    })?;
                    if !filter.outcomes.contains(&o) {
                        filter.outcomes.push(o);
                    }
                }
            }
            "--refusals" => {
                for o in [Outcome::Refused, Outcome::Denied] {
                    if !filter.outcomes.contains(&o) {
                        filter.outcomes.push(o);
                    }
                }
            }
            "--session" => session_flag = Some(value("--session")?),
            "--json" => json = true,
            "--format" => {
                let v = value("--format")?;
                format = Some(match v.as_str() {
                    "jsonl" => Format::Jsonl,
                    "json" => Format::Json,
                    "text" => Format::Text,
                    _ => return Err(format!("--format {v:?}: use jsonl, json or text")),
                });
            }
            "--out" => out = Some(PathBuf::from(value("--out")?)),
            s if s.starts_with('-') => return Err(format!("unknown option {s:?}")),
            s => positional.push(s.to_string()),
        }
    }
    positional.extend(session_flag);
    // `audit --session s7f3a` (DESIGN 12) is `audit show s7f3a`.
    let sub = match sub {
        None if !positional.is_empty() => "show",
        None => "list",
        Some(s) => s,
    };
    let one = |p: &[String]| -> Result<Option<String>, String> {
        match p {
            [] => Ok(None),
            [s] => Ok(Some(s.clone())),
            _ => Err(format!("{sub} takes one session")),
        }
    };
    if json && sub != "list" {
        return Err("--json is for list; export has --format json".into());
    }
    if (format.is_some() || out.is_some()) && sub != "export" {
        return Err("--format and --out are for export".into());
    }
    let cmd = match sub {
        "list" => {
            if !positional.is_empty() {
                return Err("list takes no session; use show <session>".into());
            }
            Cmd::List { json }
        }
        "show" => Cmd::Show {
            session: one(&positional)?,
        },
        "follow" => Cmd::Follow {
            session: one(&positional)?,
        },
        _ => Cmd::Export {
            sessions: positional,
            format: format.unwrap_or(Format::Jsonl),
            out,
        },
    };
    Ok(Parsed { cmd, filter })
}

/// `familiar-mac audit ...`.
pub fn run(args: &[String]) -> i32 {
    if args
        .first()
        .is_some_and(|a| matches!(a.as_str(), "help" | "--help" | "-h"))
    {
        println!("{}", usage());
        return 0;
    }
    let root = fm_proto::paths::audit_root();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    match run_in(
        args,
        &root,
        &mut out,
        TimeStyle::Local,
        SystemTime::now(),
        &mut || {
            std::thread::sleep(Duration::from_millis(500));
            true
        },
    ) {
        Ok(()) => 0,
        Err(Failure::Usage(m)) => {
            eprintln!("{}: audit: {m}\n\n{}", fm_proto::os::HELPER, usage());
            2
        }
        Err(Failure::Other(m)) => {
            eprintln!("{}: audit: {m}", fm_proto::os::HELPER);
            1
        }
    }
}

fn usage() -> String {
    USAGE.replace("familiar-mac", fm_proto::os::HELPER)
}

#[derive(Debug, PartialEq, Eq)]
enum Failure {
    Usage(String),
    Other(String),
}

impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Failure {
        Failure::Other(e.to_string())
    }
}

/// The whole command against `root`; `wait` sleeps between follow polls
/// and returns false to stop.
fn run_in(
    args: &[String],
    root: &Path,
    out: &mut dyn Write,
    style: TimeStyle,
    now: SystemTime,
    wait: &mut dyn FnMut() -> bool,
) -> Result<(), Failure> {
    let p = parse(args, now).map_err(Failure::Usage)?;
    let f = &p.filter;
    match p.cmd {
        Cmd::List { json } => {
            let logs = read_all(root)?;
            let sums: Vec<_> = logs
                .iter()
                .map(|l| summarize(l, f))
                .filter(|s| f.is_empty() || s.actions > 0)
                .collect();
            if json {
                writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&sums).map_err(io::Error::other)?
                )?;
                return Ok(());
            }
            if sums.is_empty() {
                writeln!(
                    out,
                    "No sessions{} under {}.",
                    if f.is_empty() {
                        String::new()
                    } else {
                        format!(" with matching actions ({})", view::filter_words(f))
                    },
                    root.display()
                )?;
                return Ok(());
            }
            for s in &sums {
                writeln!(out, "{}", session_line(s, style))?;
            }
        }
        Cmd::Show { session } => {
            let log = one_session(root, session.as_deref())?;
            write!(out, "{}", session_text(&log, f, style))?;
        }
        Cmd::Follow { session } => follow(root, session.as_deref(), f, out, style, wait)?,
        Cmd::Export {
            sessions,
            format,
            out: file,
        } => {
            let logs = if sessions.is_empty() {
                let mut l = read_all(root)?;
                l.reverse(); // oldest first in an export
                l
            } else {
                sessions
                    .iter()
                    .map(|s| read_session(root, s).map_err(|e| not_found(root, s, e)))
                    .collect::<Result<Vec<_>, _>>()?
            };
            let text = export(&logs, f, format, style);
            match file {
                None => out.write_all(text.as_bytes())?,
                Some(path) => {
                    let mut fh = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&path)
                        .map_err(|e| Failure::Other(format!("{}: {e}", path.display())))?;
                    fh.write_all(text.as_bytes())?;
                    let n: usize = logs
                        .iter()
                        .map(|l| l.records.iter().filter(|r| f.matches(r)).count())
                        .sum();
                    writeln!(
                        out,
                        "Wrote {n} action(s) from {} session(s) to {}.",
                        logs.len(),
                        path.display()
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn not_found(root: &Path, id: &str, e: io::Error) -> Failure {
    match e.kind() {
        io::ErrorKind::NotFound => Failure::Other(format!(
            "no session {id:?} under {} (familiar-mac audit lists them)",
            root.display()
        )),
        io::ErrorKind::InvalidInput => Failure::Usage(e.to_string()),
        _ => Failure::Other(e.to_string()),
    }
}

fn one_session(root: &Path, id: Option<&str>) -> Result<SessionLog, Failure> {
    match id {
        Some(id) => read_session(root, id).map_err(|e| not_found(root, id, e)),
        None => read_all(root)?
            .into_iter()
            .next()
            .ok_or_else(|| Failure::Other(format!("no sessions under {}", root.display()))),
    }
}

fn export(logs: &[SessionLog], f: &Filter, format: Format, style: TimeStyle) -> String {
    match format {
        Format::Text => logs
            .iter()
            .map(|l| session_text(l, f, style))
            .collect::<Vec<_>>()
            .join("\n"),
        Format::Jsonl => {
            let mut s = String::new();
            for l in logs {
                for r in l.records.iter().filter(|r| f.matches(r)) {
                    let mut v = serde_json::to_value(safe_record(r)).unwrap_or(Value::Null);
                    if let Value::Object(m) = &mut v {
                        m.insert("session".into(), Value::String(l.id.clone()));
                    }
                    s.push_str(&v.to_string());
                    s.push('\n');
                }
            }
            s
        }
        Format::Json => {
            let sessions: Vec<Value> = logs
                .iter()
                .map(|l| {
                    json!({
                        "session": l.id,
                        "meta": l.meta,
                        "summary": summarize(l, f),
                        "actions": l.records.iter().filter(|r| f.matches(r)).map(safe_record).collect::<Vec<_>>(),
                    })
                })
                .collect();
            let mut s =
                serde_json::to_string_pretty(&json!({"sessions": sessions})).unwrap_or_default();
            s.push('\n');
            s
        }
    }
}

/// Prints the last 10 matching actions, then new ones until `wait` says stop.
fn follow(
    root: &Path,
    only: Option<&str>,
    f: &Filter,
    out: &mut dyn Write,
    style: TimeStyle,
    wait: &mut dyn FnMut() -> bool,
) -> Result<(), Failure> {
    if let Some(id) = only {
        // A session that is not there yet is fine (it may start soon), but
        // the id must be one.
        if fm_proto::ids::SessionId::new(id).is_none() {
            return Err(Failure::Usage(format!("{id:?} is not a session id")));
        }
    }
    // One read gives both the recent lines and where following starts, so a
    // line written meanwhile is printed once.
    let (logs, mut fol) = read_all_and_follow(root)?;
    let mut recent: Vec<(String, fm_proto::audit::AuditRecord)> = Vec::new();
    for l in logs {
        if only.is_some_and(|o| o != l.id) {
            continue;
        }
        recent.extend(
            l.records
                .into_iter()
                .filter(|r| f.matches(r))
                .map(|r| (l.id.clone(), r)),
        );
    }
    recent.sort_by(|a, b| a.1.t.cmp(&b.1.t).then(a.1.seq.cmp(&b.1.seq)));
    let skip = recent.len().saturating_sub(10);
    let line = |id: &str, r: &fm_proto::audit::AuditRecord| match only {
        Some(_) => action_line(r, style),
        None => format!("{id}  {}", action_line(r, style)),
    };
    writeln!(
        out,
        "Following {} (Ctrl-C stops){}",
        only.map_or_else(|| "every session".to_string(), |s| format!("session {s}")),
        if f.is_empty() {
            String::new()
        } else {
            format!(", {}", view::filter_words(f))
        }
    )?;
    for (id, r) in &recent[skip..] {
        writeln!(out, "{}", line(id, r))?;
    }
    out.flush()?;
    while wait() {
        for (id, r) in fol.poll(root, only) {
            if f.matches(&r) {
                writeln!(out, "{}", line(&id, &r))?;
            }
        }
        out.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_proto::audit::{
        ACTIONS_FILE, AuditRecord, AuditTarget, Decision, Mode, SESSION_FILE, SessionMeta,
    };
    use fm_proto::results::VerdictCode;
    use std::fs;

    fn scratch(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let base = std::env::var_os("FM_TEST_SCRATCH")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("fha");
        let d = base.join(format!(
            "{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn rec(seq: u64, t: &str, bundle: &str) -> AuditRecord {
        AuditRecord {
            t: t.into(),
            seq,
            tool: "mac_press".into(),
            args: json!({"ref": "m3"}),
            target: Some(AuditTarget {
                bundle_id: Some(bundle.into()),
                pid: 10,
                ..AuditTarget::default()
            }),
            route: Some("ax-press".into()),
            decision: Decision::Auto,
            mode: Mode::Background,
            result: "ok".into(),
            verdict: Some(VerdictCode::Verified),
            changes: vec![],
            ms: 12,
            summary: Some("Saves".into()),
            activation: None,
            screenshot: None,
        }
    }

    fn fixture() -> PathBuf {
        let root = scratch("cli");
        let write = |id: &str, started: &str, recs: &[AuditRecord]| {
            let d = root.join(id);
            fs::create_dir_all(&d).unwrap();
            let m = SessionMeta {
                session: id.into(),
                client_name: format!("Claude Code ({id})"),
                process_chain: vec![],
                cwd: None,
                started: started.into(),
                ended: None,
                app_version: "0.1.0".into(),
                approval_mode: "automatic".into(),
                linked_browser_session: None,
            };
            fs::write(d.join(SESSION_FILE), serde_json::to_vec(&m).unwrap()).unwrap();
            let mut t = String::new();
            for r in recs {
                t.push_str(&serde_json::to_string(r).unwrap());
                t.push('\n');
            }
            fs::write(d.join(ACTIONS_FILE), t).unwrap();
        };
        let mut typed = rec(2, "2026-12-07T10:00:05.000Z", "com.apple.TextEdit");
        typed.tool = "mac_set_value".into();
        typed.args = json!({"ref": "m4", "value": "my secret letter"});
        typed.changes = vec!["value now \"my secret letter\"".into()];
        typed.summary = Some("Types my secret letter".into());
        let mut pw = rec(3, "2026-12-07T10:00:06.000Z", "com.apple.Safari");
        pw.tool = "mac_type".into();
        pw.args = json!({"text": "(password field input not recorded)"});
        pw.summary = Some("Enters hunter2".into());
        let mut refused = rec(4, "2026-12-07T10:00:07.000Z", "com.1password.1password");
        refused.decision = Decision::Refused;
        refused.result = "error:refused_app".into();
        refused.verdict = None;
        write(
            "s0aaa",
            "2026-12-07T10:00:00.000Z",
            &[
                rec(1, "2026-12-07T10:00:01.000Z", "com.apple.TextEdit"),
                typed,
                pw,
                refused,
            ],
        );
        write(
            "s0bbb",
            "2026-12-08T09:00:00.000Z",
            &[rec(1, "2026-12-08T09:00:01.000Z", "com.apple.Safari")],
        );
        root
    }

    fn now() -> SystemTime {
        fm_proto::audit_view::parse_rfc3339_utc("2026-12-08T09:30:00.000Z").unwrap()
    }

    fn run_args(root: &Path, args: &[&str]) -> Result<String, Failure> {
        let mut out = Vec::new();
        let mut polls = 0;
        run_in(&s(args), root, &mut out, TimeStyle::Utc, now(), &mut || {
            polls += 1;
            polls < 2
        })?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[test]
    fn parses_commands_and_filters() {
        let p = parse(&s(&[]), now()).unwrap();
        assert_eq!(p.cmd, Cmd::List { json: false });
        let p = parse(&s(&["--session", "s7f3a", "--since", "1h"]), now()).unwrap();
        assert_eq!(
            p.cmd,
            Cmd::Show {
                session: Some("s7f3a".into())
            }
        );
        assert_eq!(p.filter.since.as_deref(), Some("2026-12-08T08:30:00.000Z"));
        let p = parse(
            &s(&["list", "--verdict", "no-change,error", "--refusals"]),
            now(),
        )
        .unwrap();
        assert_eq!(
            p.filter.outcomes,
            vec![
                Outcome::NoChange,
                Outcome::Error,
                Outcome::Refused,
                Outcome::Denied
            ]
        );
        let p = parse(&s(&["export", "a", "b", "--format", "text"]), now()).unwrap();
        assert_eq!(
            p.cmd,
            Cmd::Export {
                sessions: s(&["a", "b"]),
                format: Format::Text,
                out: None
            }
        );
        for bad in [
            &["--since", "soon"][..],
            &["--verdict", "great"],
            &["--bogus"],
            &["show", "a", "b"],
            &["show", "--json"],
            &["list", "--out", "x"],
            &["list", "s0aaa"],
            &["--app"],
        ] {
            assert!(parse(&s(bad), now()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn list_show_and_filters() {
        let root = fixture();
        let out = run_args(&root, &[]).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 2, "{out}");
        assert!(
            lines[0].starts_with("s0bbb  2026-12-08 09:00, open"),
            "{out}"
        );
        assert!(
            lines[1].contains("4 actions  TextEdit, Safari, 1password  1 refusal"),
            "{out}"
        );
        let out = run_args(&root, &["list", "--app", "1pass"]).unwrap();
        assert_eq!(out.lines().count(), 1, "{out}");
        assert!(out.contains("s0aaa") && out.contains("1 action "), "{out}");
        let out = run_args(&root, &["list", "--since", "1h"]).unwrap();
        assert!(
            out.starts_with("s0bbb") && out.lines().count() == 1,
            "{out}"
        );
        let out = run_args(&root, &["list", "--app", "nothing"]).unwrap();
        assert!(
            out.starts_with("No sessions with matching actions (app nothing)"),
            "{out}"
        );
        let out = run_args(&root, &["list", "--json"]).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v[1]["outcomes"]["refused"], 1);

        // show defaults to the newest session.
        let out = run_args(&root, &["show"]).unwrap();
        assert!(out.starts_with("Session s0bbb"), "{out}");
        let out = run_args(&root, &["show", "s0aaa", "--refusals"]).unwrap();
        assert!(
            out.contains("#4  1password  mac_press  Saves  -> refused (refused_app)"),
            "{out}"
        );
        assert!(!out.contains("#1 "), "{out}");
        assert_eq!(
            run_args(&root, &["show", "s9999"]).unwrap_err(),
            Failure::Other(format!(
                "no session \"s9999\" under {} (familiar-mac audit lists them)",
                root.display()
            ))
        );
        assert!(matches!(
            run_args(&root, &["show", "../x"]),
            Err(Failure::Usage(_))
        ));
    }

    #[test]
    fn no_output_carries_typed_text() {
        let root = fixture();
        let mut all = String::new();
        for args in [
            &["show", "s0aaa"][..],
            &["follow", "s0aaa"],
            &["follow"],
            &["export"],
            &["export", "--format", "json"],
            &["export", "--format", "text"],
            &["list", "--json"],
        ] {
            all.push_str(&run_args(&root, args).unwrap());
        }
        for secret in ["secret letter", "hunter2"] {
            assert!(!all.contains(secret), "{secret} leaked:\n{all}");
        }
        assert!(all.contains("typed 16 chars"), "{all}");
        assert!(all.contains("password field (input not recorded)"), "{all}");
    }

    #[test]
    fn export_formats_and_files() {
        let root = fixture();
        let out = run_args(&root, &["export", "--verdict", "verified"]).unwrap();
        let lines: Vec<Value> = out
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        // Oldest session first; the refused line has no verdict.
        assert_eq!(lines.len(), 4, "{out}");
        assert_eq!(lines[0]["session"], "s0aaa");
        assert_eq!(lines[1]["args"]["value"], "(16 chars)");
        assert_eq!(lines[2]["summary"], "(not shown: typed text)");
        assert_eq!(lines[3]["session"], "s0bbb");
        let dest = root.join("export.jsonl");
        let msg = run_args(&root, &["export", "s0bbb", "--out", dest.to_str().unwrap()]).unwrap();
        assert!(
            msg.starts_with("Wrote 1 action(s) from 1 session(s)"),
            "{msg}"
        );
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // Never overwrites.
        assert!(run_args(&root, &["export", "--out", dest.to_str().unwrap()]).is_err());
    }

    #[test]
    fn follow_prints_recent_then_new_lines() {
        let root = fixture();
        let mut out = Vec::new();
        let mut polls = 0;
        let path = root.join("s0bbb").join(ACTIONS_FILE);
        run_in(
            &s(&["follow", "--app", "safari"]),
            &root,
            &mut out,
            TimeStyle::Utc,
            now(),
            &mut || {
                polls += 1;
                if polls == 1 {
                    let mut f = OpenOptions::new().append(true).open(&path).unwrap();
                    let mut r = rec(2, "2026-12-08T09:20:00.000Z", "com.apple.Safari");
                    r.summary = Some("Opens a tab".into());
                    writeln!(f, "{}", serde_json::to_string(&r).unwrap()).unwrap();
                    let mut r = rec(3, "2026-12-08T09:21:00.000Z", "com.apple.TextEdit");
                    r.summary = Some("Not Safari".into());
                    writeln!(f, "{}", serde_json::to_string(&r).unwrap()).unwrap();
                }
                polls < 3
            },
        )
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines[0],
            "Following every session (Ctrl-C stops), app safari"
        );
        assert!(lines[1].starts_with("s0aaa  10:00:06  #3  Safari"), "{out}");
        assert!(lines[2].starts_with("s0bbb  09:00:01  #1  Safari"), "{out}");
        assert!(lines[3].contains("Opens a tab"), "{out}");
        assert_eq!(lines.len(), 4, "{out}");
    }
}
