//! The audit trail (DESIGN 12): one folder per agent session under
//! `~/.config/familiar/audits/<session>/` with `mac-session.json` and
//! `mac-actions.jsonl`, one redacted line per tool call, and 30-day
//! retention pruned at app start. The browser product's files in the same
//! folders are never touched.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use fm_proto::audit::{ACTIONS_FILE, AuditRecord, SESSION_FILE, SessionMeta};
use fm_proto::ids::SessionId;

/// Default retention (DESIGN 11.2).
pub const RETENTION_DAYS: u32 = 30;

/// Writes the audit of every session.
pub struct AuditLog {
    root: PathBuf,
    state: Mutex<HashMap<SessionId, SessionState>>,
}

struct SessionState {
    seq: u64,
    meta: SessionMeta,
}

impl AuditLog {
    pub fn new(root: PathBuf) -> AuditLog {
        AuditLog {
            root,
            state: Mutex::new(HashMap::new()),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<SessionId, SessionState>> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The folder of one session.
    pub fn session_dir(&self, id: &SessionId) -> PathBuf {
        self.root.join(id.as_str())
    }

    /// Whether this run already wrote the header of session `id`.
    pub fn has_session(&self, id: &SessionId) -> bool {
        self.lock().contains_key(id)
    }

    /// Writes `mac-session.json` for a new or resumed session. A resumed
    /// session keeps its sequence numbers.
    pub fn start_session(&self, id: &SessionId, meta: SessionMeta) -> io::Result<()> {
        let dir = self.session_dir(id);
        make_private_dir(&dir)?;
        let mut g = self.lock();
        let seq = match g.get(id) {
            Some(s) => s.seq,
            None => last_seq(&dir.join(ACTIONS_FILE)),
        };
        write_json_file(&dir.join(SESSION_FILE), &meta)?;
        g.insert(id.clone(), SessionState { seq, meta });
        Ok(())
    }

    /// Records the end of a session in `mac-session.json`.
    pub fn end_session(&self, id: &SessionId, ended: String) -> io::Result<()> {
        let mut g = self.lock();
        let Some(mut st) = g.remove(id) else {
            return Ok(());
        };
        st.meta.ended = Some(ended);
        write_json_file(&self.session_dir(id).join(SESSION_FILE), &st.meta)
    }

    /// Appends one record; the sequence number is assigned here.
    pub fn append(&self, id: &SessionId, mut rec: AuditRecord) -> io::Result<u64> {
        let dir = self.session_dir(id);
        let mut g = self.lock();
        let st = g.entry(id.clone()).or_insert_with(|| SessionState {
            seq: last_seq(&dir.join(ACTIONS_FILE)),
            meta: SessionMeta {
                session: id.to_string(),
                client_name: "unknown client".into(),
                process_chain: Vec::new(),
                cwd: None,
                started: fm_proto::audit::now_rfc3339(),
                ended: None,
                app_version: fm_proto::VERSION.into(),
                approval_mode: "automatic".into(),
                linked_browser_session: None,
            },
        });
        st.seq += 1;
        rec.seq = st.seq;
        make_private_dir(&dir)?;
        let mut line = serde_json::to_string(&rec).map_err(io::Error::other)?;
        line.push('\n');
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(dir.join(ACTIONS_FILE))?;
        f.write_all(line.as_bytes())?;
        Ok(rec.seq)
    }
}

fn make_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

fn write_json_file<T: serde::Serialize>(path: &Path, v: &T) -> io::Result<()> {
    let mut data = serde_json::to_vec_pretty(v).map_err(io::Error::other)?;
    data.push(b'\n');
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&data)?;
    }
    fs::rename(&tmp, path)
}

/// The highest `seq` already in an actions file (0 when none).
fn last_seq(path: &Path) -> u64 {
    let Ok(text) = fs::read_to_string(path) else {
        return 0;
    };
    text.lines()
        .rev()
        .find_map(|l| {
            serde_json::from_str::<serde_json::Value>(l)
                .ok()?
                .get("seq")?
                .as_u64()
        })
        .unwrap_or(0)
}

/// What a prune removed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pruned {
    /// Session folders whose Mac files were removed.
    pub sessions: Vec<PathBuf>,
}

/// Removes the Mac audit files of sessions last written more than `days`
/// days before `now`, and the session folder when nothing else is left in it.
/// Folders without Mac files (the browser's) are left alone.
pub fn prune(root: &Path, now: SystemTime, days: u32) -> io::Result<Pruned> {
    let mut out = Pruned::default();
    let max_age = Duration::from_secs(u64::from(days) * 86_400);
    let entries = match fs::read_dir(root) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e),
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let ours: Vec<PathBuf> = [SESSION_FILE, ACTIONS_FILE]
            .iter()
            .map(|f| dir.join(f))
            .filter(|p| p.is_file())
            .collect();
        if ours.is_empty() {
            continue;
        }
        let newest = ours
            .iter()
            .filter_map(|p| fs::metadata(p).and_then(|m| m.modified()).ok())
            .max();
        let Some(newest) = newest else { continue };
        let age = now.duration_since(newest).unwrap_or_default();
        if age <= max_age {
            continue;
        }
        for p in &ours {
            fs::remove_file(p)?;
        }
        // Leave the folder when the browser product still has files in it.
        if fs::read_dir(&dir).is_ok_and(|mut d| d.next().is_none()) {
            fs::remove_dir(&dir)?;
        }
        out.sessions.push(dir);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::scratch_dir;
    use fm_proto::audit::{Decision, Mode};
    use std::fs::File;

    fn meta(id: &str) -> SessionMeta {
        SessionMeta {
            session: id.into(),
            client_name: "Claude Code in ~/git/foo".into(),
            process_chain: vec![],
            cwd: Some("/Users/u/git/foo".into()),
            started: "2026-12-07T21:14:03.412Z".into(),
            ended: None,
            app_version: "0.1.0".into(),
            approval_mode: "automatic".into(),
            linked_browser_session: None,
        }
    }

    fn record() -> AuditRecord {
        AuditRecord {
            t: "2026-12-07T21:14:03.412Z".into(),
            seq: 0,
            tool: "mac_press".into(),
            args: serde_json::json!({"ref": "m13"}),
            target: None,
            route: Some("ax-press".into()),
            decision: Decision::Auto,
            mode: Mode::Background,
            result: "ok".into(),
            verdict: None,
            changes: vec![],
            ms: 12,
            summary: None,
            activation: None,
            screenshot: None,
        }
    }

    #[test]
    fn writes_session_meta_and_numbered_lines() {
        let root = scratch_dir("audit-write");
        let log = AuditLog::new(root.clone());
        let id = SessionId::new("s7f3a").unwrap();
        log.start_session(&id, meta("s7f3a")).unwrap();
        assert_eq!(log.append(&id, record()).unwrap(), 1);
        assert_eq!(log.append(&id, record()).unwrap(), 2);
        let dir = root.join("s7f3a");
        let lines = fs::read_to_string(dir.join(ACTIONS_FILE)).unwrap();
        assert_eq!(lines.lines().count(), 2);
        let mode = fs::metadata(dir.join(ACTIONS_FILE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        log.end_session(&id, "2026-12-07T22:00:00.000Z".into())
            .unwrap();
        let m: SessionMeta =
            serde_json::from_str(&fs::read_to_string(dir.join(SESSION_FILE)).unwrap()).unwrap();
        assert_eq!(m.ended.as_deref(), Some("2026-12-07T22:00:00.000Z"));
        // A new log (app restart) continues the numbering.
        let log2 = AuditLog::new(root.clone());
        assert_eq!(log2.append(&id, record()).unwrap(), 3);
    }

    fn age_files(dir: &Path, days: u64) {
        let t = SystemTime::now() - Duration::from_secs(days * 86_400);
        for f in [SESSION_FILE, ACTIONS_FILE] {
            File::options()
                .write(true)
                .open(dir.join(f))
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
    }

    #[test]
    fn retention_removes_old_sessions_and_keeps_recent_ones() {
        let root = scratch_dir("audit-prune");
        let log = AuditLog::new(root.clone());
        for id in ["old31", "new29", "shared31"] {
            let sid = SessionId::new(id).unwrap();
            log.start_session(&sid, meta(id)).unwrap();
            log.append(&sid, record()).unwrap();
        }
        // The browser product's file in a shared folder, and a browser-only folder.
        fs::write(root.join("shared31").join("audit.json"), "{}").unwrap();
        fs::create_dir_all(root.join("browser-only")).unwrap();
        fs::write(root.join("browser-only").join("audit.json"), "{}").unwrap();
        age_files(&root.join("old31"), 31);
        age_files(&root.join("shared31"), 31);
        age_files(&root.join("new29"), 29);
        let p = prune(&root, SystemTime::now(), RETENTION_DAYS).unwrap();
        assert_eq!(p.sessions.len(), 2);
        assert!(!root.join("old31").exists(), "31 days old: removed");
        assert!(
            root.join("new29").join(ACTIONS_FILE).exists(),
            "29 days old: kept"
        );
        assert!(root.join("shared31").join("audit.json").exists());
        assert!(!root.join("shared31").join(ACTIONS_FILE).exists());
        assert!(root.join("browser-only").join("audit.json").exists());
        // A missing root is fine.
        assert_eq!(
            prune(&root.join("none"), SystemTime::now(), 30).unwrap(),
            Pruned::default()
        );
    }
}
