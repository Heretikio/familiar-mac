//! The Activity window's logic (DESIGN 12, 13), without AppKit: recent
//! sessions, apps touched, actions with verdicts and refusals, read from the
//! JSONL audit through fm_proto::audit_view. The page is read-only; it asks
//! for a session and a filter and the app answers with what to show. Reveal
//! in Finder and Copy as text are honoured only after the person check, like
//! onboarding's Grant (they change the front app and the clipboard).

use std::path::PathBuf;
use std::sync::Arc;

use fm_proto::activity_ui::{
    ACTION_ROWS, ActionRow, ActivityToApp, AppToActivity, SESSION_ROWS, SessionDetail, SessionRow,
};
use fm_proto::audit_view::{
    Filter, Index, Outcome, SessionLog, SessionSummary, Stamp, TimeStyle, action_extra,
    action_parts, day_and_minute, read_session, session_header, session_text, summarize,
};
use fm_proto::ids::SessionId;

use crate::onboarding::PersonCheck;

/// What the native side does after a page message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivityEffect {
    /// Push the current state.
    PushState,
    /// Reveal this folder in Finder, then push the state.
    Reveal(PathBuf),
    /// Put this text on the clipboard, then push the state.
    Copy(String),
    /// Not honoured; the reason is logged and shown as the note.
    Ignored(String),
}

pub struct Activity {
    root: PathBuf,
    style: TimeStyle,
    index: Index,
    selected: Option<String>,
    filter_app: Option<String>,
    filter_outcome: Option<Outcome>,
    note: Option<String>,
    last_pushed: Option<String>,
    /// What the last push was built from; the same key means the same state.
    last_key: Option<StateKey>,
    /// The selected session as last read, by the stamp of its files.
    log: Option<(Stamp, SessionLog)>,
    /// Its details as last built, by stamp and filter.
    detail: Option<(DetailKey, SessionDetail)>,
    /// Times a session's actions were read from disk for the details pane.
    reads: usize,
    person: Arc<dyn PersonCheck>,
}

/// Everything the details pane depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DetailKey {
    id: String,
    stamp: Stamp,
    app: Option<String>,
    outcome: Option<Outcome>,
}

/// Everything the pushed state depends on: the session list, the selected
/// session's files, the filter and the note.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StateKey {
    sums: Vec<SessionSummary>,
    detail: Option<DetailKey>,
    note: Option<String>,
}

impl Activity {
    pub fn new(root: PathBuf, style: TimeStyle, person: Arc<dyn PersonCheck>) -> Activity {
        Activity {
            root,
            style,
            index: Index::default(),
            selected: None,
            filter_app: None,
            filter_outcome: None,
            note: None,
            last_pushed: None,
            last_key: None,
            log: None,
            detail: None,
            reads: 0,
            person,
        }
    }

    fn filter(&self) -> Filter {
        Filter {
            app: self.filter_app.clone(),
            outcomes: self.filter_outcome.into_iter().collect(),
            since: None,
        }
    }

    /// Handles one page message.
    pub fn handle(&mut self, msg: ActivityToApp, window_is_key: bool) -> ActivityEffect {
        match msg {
            ActivityToApp::Ready => {
                self.last_pushed = None;
                self.last_key = None;
                ActivityEffect::PushState
            }
            ActivityToApp::Select { session } => {
                if SessionId::new(&session).is_none() {
                    return self.ignored(format!("{session:?} is not a session"));
                }
                if self.selected.as_deref() != Some(session.as_str()) {
                    self.filter_app = None;
                    self.filter_outcome = None;
                }
                self.selected = Some(session);
                self.note = None;
                ActivityEffect::PushState
            }
            ActivityToApp::Filter { app, outcome } => {
                self.filter_app = app.filter(|a| !a.trim().is_empty());
                self.filter_outcome = outcome;
                self.note = None;
                ActivityEffect::PushState
            }
            ActivityToApp::Reveal { session } => {
                if let Err(why) = self.person_ok(window_is_key) {
                    return self.ignored(format!("Reveal ignored: {why}"));
                }
                match read_session(&self.root, &session) {
                    Ok(l) => {
                        self.note = None;
                        ActivityEffect::Reveal(l.dir)
                    }
                    Err(e) => self.ignored(format!("Cannot reveal {session}: {e}")),
                }
            }
            ActivityToApp::Copy { session } => {
                if let Err(why) = self.person_ok(window_is_key) {
                    return self.ignored(format!("Copy ignored: {why}"));
                }
                match read_session(&self.root, &session) {
                    Ok(l) => {
                        let f = self.filter();
                        let n = l.records.iter().filter(|r| f.matches(r)).count();
                        self.note = Some(format!(
                            "Copied session {session} as text ({n} action{}).",
                            if n == 1 { "" } else { "s" }
                        ));
                        ActivityEffect::Copy(session_text(&l, &f, self.style))
                    }
                    Err(e) => self.ignored(format!("Cannot copy {session}: {e}")),
                }
            }
        }
    }

    fn ignored(&mut self, why: String) -> ActivityEffect {
        self.note = Some(why.clone());
        ActivityEffect::Ignored(why)
    }

    fn person_ok(&self, window_is_key: bool) -> Result<(), String> {
        if !window_is_key {
            return Err("the Activity window is not the key window".into());
        }
        if !self.person.recent_person_input() {
            return Err("no mouse or key press in the last second".into());
        }
        Ok(())
    }

    /// The session list (re-reading only sessions whose files changed),
    /// the selection kept valid, and the note to show.
    fn sync(&mut self) -> (Vec<SessionSummary>, Option<String>) {
        let (sums, read_note) = match self.index.refresh(&self.root) {
            Ok(s) => (s, None),
            Err(e) => (
                vec![],
                Some(format!("Cannot read {}: {e}", self.root.display())),
            ),
        };
        if self.selected.is_none()
            || !sums
                .iter()
                .any(|s| Some(s.id.as_str()) == self.selected.as_deref())
        {
            self.selected = sums.first().map(|s| s.id.clone());
        }
        let note = read_note.or_else(|| self.note.clone());
        (sums, note)
    }

    fn detail_key(&self) -> Option<DetailKey> {
        let id = self.selected.clone()?;
        Some(DetailKey {
            stamp: Stamp::of(&self.root, &id),
            id,
            app: self.filter_app.clone(),
            outcome: self.filter_outcome,
        })
    }

    /// The state to show, read from disk now (files that did not change
    /// since the last read are not read again).
    pub fn state(&mut self) -> AppToActivity {
        let (sums, note) = self.sync();
        let key = self.detail_key();
        self.build(&sums, key, note)
    }

    fn build(
        &mut self,
        sums: &[SessionSummary],
        key: Option<DetailKey>,
        note: Option<String>,
    ) -> AppToActivity {
        let sessions = sums
            .iter()
            .take(SESSION_ROWS)
            .map(|s| self.session_row(s))
            .collect();
        let selected = key.and_then(|k| self.detail(k));
        AppToActivity::State {
            root: self.root.display().to_string(),
            sessions,
            selected,
            filter_app: self.filter_app.clone(),
            filter_outcome: self.filter_outcome,
            note,
        }
    }

    fn session_row(&self, s: &SessionSummary) -> SessionRow {
        SessionRow {
            id: s.id.clone(),
            client: s.client.clone(),
            started: day_and_minute(&s.started, self.style),
            open: s.ended.is_none(),
            actions: s.actions,
            apps: s.apps.clone(),
            refusals: s.refusals(),
            errors: s.count(Outcome::Error),
        }
    }

    /// The selected session's details, from the cache when neither its
    /// files nor the filter changed; its actions are re-read only when its
    /// files changed.
    fn detail(&mut self, key: DetailKey) -> Option<SessionDetail> {
        if let Some((k, d)) = &self.detail
            && *k == key
        {
            return Some(d.clone());
        }
        let fresh = !matches!(&self.log, Some((st, l)) if *st == key.stamp && l.id == key.id);
        if fresh {
            self.log = None;
            self.reads += 1;
            let l = read_session(&self.root, &key.id).ok()?;
            self.log = Some((key.stamp, l));
        }
        let d = self.build_detail(&self.log.as_ref()?.1);
        self.detail = Some((key, d.clone()));
        Some(d)
    }

    fn build_detail(&self, l: &SessionLog) -> SessionDetail {
        let f = self.filter();
        let all = summarize(l, &Filter::default());
        let shown = summarize(l, &f);
        let mut header = session_header(&shown, self.style);
        if !f.is_empty() {
            header.push(format!("  showing {} of {}", shown.actions, all.actions));
        }
        let rows: Vec<ActionRow> = l
            .records
            .iter()
            .rev()
            .filter(|r| f.matches(r))
            .take(ACTION_ROWS)
            .map(|r| {
                let p = action_parts(r, self.style);
                ActionRow {
                    seq: p.seq,
                    time: p.time,
                    app: p.app,
                    tool: p.tool,
                    what: p.what.unwrap_or_default(),
                    typed: p.typed,
                    outcome: p.outcome,
                    outcome_label: p.outcome_label,
                    flags: p.flags,
                    details: action_extra(r),
                }
            })
            .collect();
        SessionDetail {
            id: l.id.clone(),
            header,
            apps: all.apps,
            rows,
            matching: shown.actions,
            total: all.actions,
        }
    }

    /// `familiarReceive(<state>)` when the state differs from the last one
    /// pushed (or always with `force`); `None` when nothing changed.
    /// When nothing the state depends on changed (the session list, the
    /// selected session's files, the filter, the note), it returns `None`
    /// without building or serializing the state.
    pub fn refresh_script(&mut self, force: bool) -> Option<String> {
        let (sums, note) = self.sync();
        let key = StateKey {
            sums,
            detail: self.detail_key(),
            note,
        };
        if !force && self.last_key.as_ref() == Some(&key) {
            return None;
        }
        self.last_key = Some(key.clone());
        let msg = self.build(&key.sums, key.detail, key.note);
        let json = serde_json::to_string(&msg).ok()?;
        if !force && self.last_pushed.as_deref() == Some(json.as_str()) {
            return None;
        }
        self.last_pushed = Some(json.clone());
        Some(receive_script(&json))
    }
}

/// `familiarReceive(<json>)`; JSON is valid JavaScript except for two line
/// separators, escaped here (as onboarding does).
fn receive_script(json: &str) -> String {
    let json = json
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    format!("familiarReceive({json})")
}

/// Parses the body the page posted (a JSON string).
pub fn parse_message(body: &str) -> Result<ActivityToApp, String> {
    serde_json::from_str(body).map_err(|e| format!("not an Activity page message: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_proto::audit::{
        ACTIONS_FILE, AuditRecord, AuditTarget, Decision, Mode, SESSION_FILE, SessionMeta,
    };
    use fm_proto::results::VerdictCode;
    use serde_json::json;
    use std::fs;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Person(AtomicBool);
    impl PersonCheck for Person {
        fn recent_person_input(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    fn rec(seq: u64, t: &str, bundle: &str, verdict: Option<VerdictCode>) -> AuditRecord {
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
            verdict,
            changes: vec![],
            ms: 12,
            summary: Some(format!("Step {seq}")),
            activation: None,
            screenshot: None,
        }
    }

    fn write(root: &std::path::Path, id: &str, started: &str, recs: &[AuditRecord]) {
        let d = root.join(id);
        fs::create_dir_all(&d).unwrap();
        let m = SessionMeta {
            session: id.into(),
            client_name: format!("pi ({id})"),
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
    }

    fn scratch(name: &str) -> PathBuf {
        use std::sync::atomic::AtomicU32;
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::var_os("FM_TEST_SCRATCH")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("faa")
            .join(format!(
                "{name}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn line_separators_are_escaped() {
        assert_eq!(
            receive_script("{\"a\":\"x\u{2028}y\"}"),
            "familiarReceive({\"a\":\"x\\u2028y\"})"
        );
    }

    fn setup() -> (PathBuf, Arc<Person>, Activity) {
        let root = scratch("activity");
        let mut typed = rec(3, "2026-12-07T10:00:03.000Z", "com.apple.TextEdit", None);
        typed.tool = "mac_type".into();
        typed.args = json!({"text": "Dear Ann"});
        typed.summary = Some("Types Dear Ann".into());
        let mut refused = rec(
            4,
            "2026-12-07T10:00:04.000Z",
            "com.apple.keychainaccess",
            None,
        );
        refused.decision = Decision::Refused;
        refused.result = "error:refused_app".into();
        write(
            &root,
            "s0aaa",
            "2026-12-07T10:00:00.000Z",
            &[
                rec(
                    1,
                    "2026-12-07T10:00:01.000Z",
                    "com.apple.TextEdit",
                    Some(VerdictCode::Verified),
                ),
                rec(
                    2,
                    "2026-12-07T10:00:02.000Z",
                    "com.apple.Safari",
                    Some(VerdictCode::NoChange),
                ),
                typed,
                refused,
            ],
        );
        write(&root, "s0bbb", "2026-12-06T10:00:00.000Z", &[]);
        let person = Arc::new(Person(AtomicBool::new(false)));
        let a = Activity::new(root.clone(), TimeStyle::Utc, person.clone());
        (root, person, a)
    }

    fn unpack(s: AppToActivity) -> (Vec<SessionRow>, Option<SessionDetail>, Option<String>) {
        match s {
            AppToActivity::State {
                sessions,
                selected,
                note,
                ..
            } => (sessions, selected, note),
        }
    }

    #[test]
    fn shows_newest_session_with_actions_newest_first() {
        let (_root, _p, mut a) = setup();
        let (sessions, sel, note) = unpack(a.state());
        assert_eq!(note, None);
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, "s0aaa");
        assert_eq!(
            sessions[0].apps,
            vec!["TextEdit", "Safari", "keychainaccess"]
        );
        assert_eq!((sessions[0].refusals, sessions[0].errors), (1, 0));
        let sel = sel.unwrap();
        assert_eq!(sel.id, "s0aaa");
        assert_eq!((sel.matching, sel.total), (4, 4));
        let seqs: Vec<u64> = sel.rows.iter().map(|r| r.seq).collect();
        assert_eq!(seqs, vec![4, 3, 2, 1]);
        assert_eq!(sel.rows[0].outcome, Outcome::Refused);
        assert_eq!(sel.rows[0].outcome_label, "refused (refused_app)");
        // Typed text: length only, masked in the summary.
        assert_eq!(sel.rows[1].typed.as_deref(), Some("typed 8 chars"));
        assert_eq!(sel.rows[1].what, "Types (typed text)");
        let json = serde_json::to_string(&sel).unwrap();
        assert!(!json.contains("Dear Ann"), "{json}");
    }

    #[test]
    fn refresh_rereads_the_selected_session_only_when_its_files_change() {
        let (root, _p, mut a) = setup();
        assert!(a.refresh_script(false).is_some());
        assert_eq!(a.reads, 1);
        // Nothing changed: no read, no state built, nothing pushed.
        for _ in 0..3 {
            assert_eq!(a.refresh_script(false), None);
        }
        assert_eq!(a.reads, 1);
        // A filter rebuilds the rows from the session already read.
        a.handle(
            ActivityToApp::Filter {
                app: Some("safari".into()),
                outcome: None,
            },
            false,
        );
        assert!(a.refresh_script(false).is_some());
        assert_eq!(a.reads, 1);
        assert_eq!(a.refresh_script(false), None);
        // A new line in the selected session is read and pushed.
        use std::io::Write;
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(root.join("s0aaa").join(ACTIONS_FILE))
            .unwrap();
        writeln!(
            f,
            "{}",
            serde_json::to_string(&rec(
                5,
                "2026-12-07T10:00:05.000Z",
                "com.apple.Safari",
                Some(VerdictCode::Verified)
            ))
            .unwrap()
        )
        .unwrap();
        drop(f);
        let pushed = a.refresh_script(false).expect("pushed");
        assert_eq!(a.reads, 2);
        assert!(pushed.contains("\"matching\":2"), "{pushed}");
        assert_eq!(a.refresh_script(false), None);
        // Forced (the page reloaded) pushes again without reading.
        assert!(a.refresh_script(true).is_some());
        assert_eq!(a.reads, 2);
    }

    #[test]
    fn select_and_filter() {
        let (_root, _p, mut a) = setup();
        a.handle(
            ActivityToApp::Filter {
                app: Some("textedit".into()),
                outcome: None,
            },
            false,
        );
        let (_, sel, _) = unpack(a.state());
        let sel = sel.unwrap();
        assert_eq!((sel.matching, sel.total), (2, 4));
        assert!(
            sel.header.iter().any(|h| h == "  showing 2 of 4"),
            "{:?}",
            sel.header
        );
        a.handle(
            ActivityToApp::Filter {
                app: None,
                outcome: Some(Outcome::NoChange),
            },
            false,
        );
        let (_, sel, _) = unpack(a.state());
        assert_eq!(
            sel.unwrap().rows.iter().map(|r| r.seq).collect::<Vec<_>>(),
            vec![2]
        );
        // Choosing another session clears the filter.
        a.handle(
            ActivityToApp::Select {
                session: "s0bbb".into(),
            },
            false,
        );
        let (_, sel, _) = unpack(a.state());
        let sel = sel.unwrap();
        assert_eq!((sel.id.as_str(), sel.total), ("s0bbb", 0));
        assert!(matches!(
            a.handle(
                ActivityToApp::Select {
                    session: "../x".into()
                },
                false
            ),
            ActivityEffect::Ignored(_)
        ));
    }

    #[test]
    fn reveal_and_copy_need_a_person() {
        let (root, person, mut a) = setup();
        let reveal = ActivityToApp::Reveal {
            session: "s0aaa".into(),
        };
        assert!(matches!(
            a.handle(reveal.clone(), true),
            ActivityEffect::Ignored(_)
        ));
        person.0.store(true, Ordering::SeqCst);
        assert!(matches!(
            a.handle(reveal.clone(), false),
            ActivityEffect::Ignored(_)
        ));
        assert_eq!(
            a.handle(reveal, true),
            ActivityEffect::Reveal(root.join("s0aaa"))
        );
        match a.handle(
            ActivityToApp::Copy {
                session: "s0aaa".into(),
            },
            true,
        ) {
            ActivityEffect::Copy(t) => {
                assert!(t.starts_with("Session s0aaa: pi (s0aaa)"), "{t}");
                assert!(!t.contains("Dear Ann"), "{t}");
            }
            other => panic!("{other:?}"),
        }
        let (_, _, note) = unpack(a.state());
        assert_eq!(
            note.as_deref(),
            Some("Copied session s0aaa as text (4 actions).")
        );
        assert!(matches!(
            a.handle(
                ActivityToApp::Copy {
                    session: "nope".into()
                },
                true
            ),
            ActivityEffect::Ignored(_)
        ));
    }

    #[test]
    fn pushes_only_on_change() {
        let (root, _p, mut a) = setup();
        let first = a.refresh_script(false).unwrap();
        assert!(first.starts_with("familiarReceive("), "{first}");
        assert!(a.refresh_script(false).is_none());
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(root.join("s0aaa").join(ACTIONS_FILE))
            .unwrap();
        use std::io::Write;
        let r = rec(5, "2026-12-07T10:00:05.000Z", "com.apple.TextEdit", None);
        writeln!(f, "{}", serde_json::to_string(&r).unwrap()).unwrap();
        assert!(a.refresh_script(false).is_some());
        assert!(a.refresh_script(true).is_some());
        // Ready forgets what was pushed (a reloaded page).
        a.handle(ActivityToApp::Ready, false);
        assert!(a.refresh_script(false).is_some());
    }

    #[test]
    fn the_page_has_the_policy_and_posts_only_known_messages() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
        let html = fs::read_to_string(dir.join("activity.html")).unwrap();
        assert!(html.contains(
            "content=\"default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:\""
        ));
        assert_eq!(
            html.matches("<script").count(),
            html.matches("<script src=").count()
        );
        assert!(!html.contains("http://") && !html.contains("https://"));
        let js = fs::read_to_string(dir.join("activity.js")).unwrap();
        for t in ["ready", "select", "filter", "reveal", "copy"] {
            assert!(js.contains(&format!("type: \"{t}\"")), "{t}");
        }
        assert_eq!(
            js.matches("type: \"").count(),
            5,
            "exactly the five messages above"
        );
        assert!(js.contains("window.familiarReceive"));
        // Audit text goes in as text, never as HTML.
        for bad in [
            "innerHTML",
            "outerHTML",
            "insertAdjacentHTML",
            "document.write",
            "fetch(",
            "XMLHttpRequest",
            "eval(",
        ] {
            assert!(!js.contains(bad), "{bad}");
        }
        // Every outcome the app sends has a filter option.
        for o in Outcome::ALL {
            assert!(html.contains(&format!("value=\"{}\"", o.as_str())), "{o:?}");
        }
    }

    #[test]
    fn page_messages() {
        assert_eq!(
            parse_message(r#"{"type":"ready"}"#),
            Ok(ActivityToApp::Ready)
        );
        assert!(parse_message("nope").is_err());
    }
}
