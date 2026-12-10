//! Sessions (DESIGN 4.4): one socket connection is one MCP session. The id is
//! `FAMILIAR_SESSION` when the client set it, else `s` plus 4 hex. State is
//! kept 5 minutes after the last connection of a session closes; then the
//! engine is told to drop it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use fm_mcp::{ConnHandle, DISCONNECTED_NOTICE};
use fm_proto::handler::ClientInfo;
use fm_proto::ids::SessionId;

/// How long a disconnected session's state is kept.
pub const KEEP_AFTER_DISCONNECT: Duration = Duration::from_secs(5 * 60);

/// One connection's handle (for Disconnect from the menu).
pub type ConnId = u64;

#[derive(Debug)]
pub struct Session {
    pub id: SessionId,
    pub client: Arc<ClientInfo>,
    pub started: Instant,
    /// Open connections, with a handle to each so the menu can disconnect it.
    pub conns: BTreeMap<ConnId, ConnHandle>,
    /// Set when the last connection closed.
    pub disconnected_at: Option<Instant>,
    /// Apps this session acted on, most recent last (for the menu).
    pub apps: Vec<String>,
    pub last_action: Option<Instant>,
}

impl Session {
    pub fn connected(&self) -> bool {
        !self.conns.is_empty()
    }
}

/// Whether two clients are the same agent: the process that started one
/// helper (the agent) is in the other's parent chain. Without chains, the
/// display names must match.
fn same_agent(a: &ClientInfo, b: &ClientInfo) -> bool {
    let agent = |c: &ClientInfo| c.chain.get(1).map(|s| s.pid);
    let has = |c: &ClientInfo, pid: i32| c.chain.iter().skip(1).any(|s| s.pid == pid);
    match (agent(a), agent(b)) {
        (Some(pa), Some(pb)) => has(b, pa) || has(a, pb),
        _ => a.display_name == b.display_name,
    }
}

/// Whether a client may resume a disconnected session: the same agent, or
/// the same client program (by its signing identifier or path, as
/// admission knows it) under the same name (the name carries the working
/// folder). A different program that learned the id (audit folder names
/// are ids) gets a session of its own, so it never inherits the first
/// program's admission, its "Allow for this app" answers or its audit
/// header.
fn same_client(a: &ClientInfo, b: &ClientInfo) -> bool {
    if a.chain.len() > 1 && b.chain.len() > 1 && same_agent(a, b) {
        return true;
    }
    let program = |c: &ClientInfo| {
        crate::approvals::client_program(&c.chain).map(crate::approvals::program_key)
    };
    match (program(a), program(b)) {
        (Some(pa), Some(pb)) => pa == pb && a.display_name == b.display_name,
        (None, None) => a.display_name == b.display_name,
        _ => false,
    }
}

/// A plain view of a session for the menu and `familiar/status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionView {
    pub id: SessionId,
    pub client: String,
    pub connected: bool,
    pub apps: Vec<String>,
}

/// What `open` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    pub id: SessionId,
    pub conn: ConnId,
    /// True when an existing session was resumed (a reconnect within 5 minutes).
    pub resumed: bool,
}

#[derive(Default)]
struct Inner {
    sessions: BTreeMap<SessionId, Session>,
    next_conn: ConnId,
}

/// The session table, shared by the accept thread, the dispatcher and the menu.
#[derive(Default)]
pub struct SessionTable {
    inner: Mutex<Inner>,
}

impl SessionTable {
    pub fn new() -> SessionTable {
        SessionTable::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Opens a connection: resumes the session named by `requested`
    /// (`FAMILIAR_SESSION`) when it exists, creates it when it is a valid id,
    /// else creates a session with a new id.
    ///
    /// A session that still has a connection is joined only by the same
    /// agent (for example its own `familiar-mac call` from its shell), and
    /// keeps its client. Another agent that inherited the same
    /// `FAMILIAR_SESSION` gets a session of its own, so refs, the default
    /// target and the audit header are never shared or overwritten. A
    /// disconnected session is resumed only by the same agent or the same
    /// client program under the same name ([`same_client`]).
    pub fn open(
        &self,
        requested: Option<&str>,
        client: Arc<ClientInfo>,
        stream: ConnHandle,
        now: Instant,
    ) -> Opened {
        let mut g = self.lock();
        g.next_conn += 1;
        let conn = g.next_conn;
        let wanted = requested.and_then(SessionId::new).filter(|id| {
            g.sessions.get(id).is_none_or(|s| {
                if s.connected() {
                    same_agent(&s.client, &client)
                } else {
                    same_client(&s.client, &client)
                }
            })
        });
        let id = match wanted {
            Some(id) => id,
            None => loop {
                let id = SessionId::generate();
                if !g.sessions.contains_key(&id) {
                    break id;
                }
            },
        };
        let resumed = if let Some(s) = g.sessions.get_mut(&id) {
            // A reconnect takes the new client; a join keeps the first.
            if !s.connected() {
                s.client = client;
            }
            s.conns.insert(conn, stream);
            s.disconnected_at = None;
            true
        } else {
            let mut conns = BTreeMap::new();
            conns.insert(conn, stream);
            g.sessions.insert(
                id.clone(),
                Session {
                    id: id.clone(),
                    client,
                    started: now,
                    conns,
                    disconnected_at: None,
                    apps: Vec::new(),
                    last_action: None,
                },
            );
            false
        };
        Opened { id, conn, resumed }
    }

    /// A connection closed (idempotent). The session stays for 5 minutes.
    pub fn close(&self, id: &SessionId, conn: ConnId, now: Instant) {
        let mut g = self.lock();
        if let Some(s) = g.sessions.get_mut(id)
            && s.conns.remove(&conn).is_some()
            && s.conns.is_empty()
        {
            s.disconnected_at = Some(now);
        }
    }

    /// Ends every connection of a session (the menu's Disconnect). Each
    /// peer is told first, so the helper reports `disconnected` to the agent
    /// instead of an app restart and does not reconnect on its own.
    pub fn disconnect(&self, id: &SessionId) -> usize {
        let g = self.lock();
        let Some(s) = g.sessions.get(id) else {
            return 0;
        };
        let params = serde_json::json!({
            "message": format!("the user disconnected this agent from {} in its menu.", fm_proto::os::PRODUCT)
        });
        s.conns
            .values()
            .filter(|h| h.close_with_notice(DISCONNECTED_NOTICE, Some(params.clone())))
            .count()
    }

    /// Removes sessions disconnected for longer than `keep`; returns their ids
    /// so the caller can end them in the engine and the audit.
    pub fn expire(&self, now: Instant, keep: Duration) -> Vec<SessionId> {
        let mut g = self.lock();
        let gone: Vec<SessionId> = g
            .sessions
            .values()
            .filter(|s| {
                s.disconnected_at
                    .is_some_and(|t| now.saturating_duration_since(t) >= keep)
            })
            .map(|s| s.id.clone())
            .collect();
        for id in &gone {
            g.sessions.remove(id);
        }
        gone
    }

    /// Records that a session acted on `app`.
    pub fn note_action(&self, id: &SessionId, app: Option<&str>, now: Instant) {
        let mut g = self.lock();
        if let Some(s) = g.sessions.get_mut(id) {
            s.last_action = Some(now);
            if let Some(a) = app {
                s.apps.retain(|x| x != a);
                s.apps.push(a.to_string());
                if s.apps.len() > 4 {
                    s.apps.remove(0);
                }
            }
        }
    }

    pub fn contains(&self, id: &SessionId) -> bool {
        self.lock().sessions.contains_key(id)
    }

    /// Sessions with at least one open connection.
    pub fn connected_count(&self) -> usize {
        self.lock()
            .sessions
            .values()
            .filter(|s| s.connected())
            .count()
    }

    pub fn views(&self) -> Vec<SessionView> {
        self.lock()
            .sessions
            .values()
            .map(|s| SessionView {
                id: s.id.clone(),
                client: s.client.display_name.clone(),
                connected: s.connected(),
                apps: s.apps.clone(),
            })
            .collect()
    }

    /// The client of a session, if it is known.
    pub fn client(&self, id: &SessionId) -> Option<Arc<ClientInfo>> {
        self.lock().sessions.get(id).map(|s| s.client.clone())
    }

    /// Every session id (for tests and quit).
    pub fn ids(&self) -> BTreeSet<SessionId> {
        self.lock().sessions.keys().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_proto::wire::HelloKind;

    fn client() -> Arc<ClientInfo> {
        Arc::new(ClientInfo::named("test client", HelloKind::Mcp))
    }

    #[test]
    fn ids_come_from_the_env_or_are_generated() {
        let t = SessionTable::new();
        let now = Instant::now();
        let a = t.open(Some("letter-1"), client(), ConnHandle::default(), now);
        assert_eq!(a.id.as_str(), "letter-1");
        assert!(!a.resumed);
        let b = t.open(None, client(), ConnHandle::default(), now);
        let s = b.id.as_str();
        assert!(s.len() == 5 && s.starts_with('s'), "{s}");
        assert!(s[1..].bytes().all(|c| c.is_ascii_hexdigit()));
        // An unsafe id (not a folder name) is replaced by a generated one.
        let c = t.open(Some("../etc"), client(), ConnHandle::default(), now);
        assert_ne!(c.id.as_str(), "../etc");
        assert_eq!(t.ids().len(), 3);
    }

    #[test]
    fn kept_after_disconnect_then_expired() {
        let t = SessionTable::new();
        let t0 = Instant::now();
        let o = t.open(Some("s7f3a"), client(), ConnHandle::default(), t0);
        assert_eq!(t.connected_count(), 1);
        t.close(&o.id, o.conn, t0);
        t.close(&o.id, o.conn, t0); // idempotent
        assert_eq!(t.connected_count(), 0);
        assert!(t.contains(&o.id), "kept after disconnect");
        assert!(
            t.expire(t0 + Duration::from_secs(299), KEEP_AFTER_DISCONNECT)
                .is_empty()
        );
        // A reconnect within 5 minutes resumes the same session.
        let r = t.open(
            Some("s7f3a"),
            client(),
            ConnHandle::default(),
            t0 + Duration::from_secs(200),
        );
        assert!(r.resumed);
        assert_eq!(r.id, o.id);
        assert!(
            t.expire(t0 + Duration::from_secs(900), KEEP_AFTER_DISCONNECT)
                .is_empty()
        );
        t.close(&r.id, r.conn, t0 + Duration::from_secs(300));
        let gone = t.expire(t0 + Duration::from_secs(600), KEEP_AFTER_DISCONNECT);
        assert_eq!(gone, vec![o.id.clone()]);
        assert!(!t.contains(&o.id));
    }

    #[test]
    fn apps_in_use_and_disconnect() {
        let t = SessionTable::new();
        let (a, mut b) = std::os::unix::net::UnixStream::pair().unwrap();
        let o = t.open(None, client(), ConnHandle::new(Some(a)), Instant::now());
        t.note_action(&o.id, Some("TextEdit"), Instant::now());
        t.note_action(&o.id, Some("Safari"), Instant::now());
        t.note_action(&o.id, Some("TextEdit"), Instant::now());
        let v = t.views();
        assert_eq!(v[0].apps, vec!["Safari", "TextEdit"]);
        assert_eq!(v[0].client, "test client");
        assert_eq!(t.disconnect(&o.id), 1);
        use std::io::Read;
        let mut buf = [0u8; 1];
        assert_eq!(b.read(&mut buf).unwrap(), 0, "the peer sees end of stream");
    }

    fn agent(name: &str, helper: i32, chain: &[i32]) -> Arc<ClientInfo> {
        let mut c = ClientInfo::named(name, HelloKind::Mcp);
        c.pid = helper;
        c.chain = std::iter::once(helper)
            .chain(chain.iter().copied())
            .map(|pid| fm_proto::audit::ChainStep {
                pid,
                path: format!("/bin/p{pid}"),
                identifier: None,
            })
            .collect();
        Arc::new(c)
    }

    #[test]
    fn a_live_session_is_joined_only_by_the_same_agent() {
        let t = SessionTable::new();
        let now = Instant::now();
        // Agent A (pid 100, in Terminal 1) holds the session.
        let a = t.open(
            Some("shared"),
            agent("A", 500, &[100, 50, 1]),
            ConnHandle::default(),
            now,
        );
        assert_eq!(a.id.as_str(), "shared");
        // A's own command line, run from A's shell, joins it.
        let cli = t.open(
            Some("shared"),
            agent("A shell", 501, &[200, 100, 50, 1]),
            ConnHandle::default(),
            now,
        );
        assert_eq!(cli.id, a.id);
        assert!(cli.resumed);
        assert_eq!(
            t.client(&a.id).unwrap().display_name,
            "A",
            "the label stays"
        );
        // Agent B inherited the same FAMILIAR_SESSION: it gets its own session.
        let b = t.open(
            Some("shared"),
            agent("B", 600, &[300, 50, 1]),
            ConnHandle::default(),
            now,
        );
        assert_ne!(b.id, a.id);
        assert!(!b.resumed);
        assert_eq!(t.client(&a.id).unwrap().display_name, "A");
        // Once A is gone, another program that knows the id gets a
        // session of its own.
        t.close(&a.id, a.conn, now);
        t.close(&a.id, cli.conn, now);
        let other = t.open(
            Some("shared"),
            agent("A", 700, &[400, 50, 1]),
            ConnHandle::default(),
            now,
        );
        assert_ne!(other.id, a.id);
        assert!(!other.resumed);
        t.close(&other.id, other.conn, now);
        // A restarted A (a new process of the same program, same name)
        // resumes it.
        let mut again = (*agent("A", 800, &[900, 50, 1])).clone();
        again.chain[1].path = "/bin/p100".into();
        let r = t.open(Some("shared"), Arc::new(again), ConnHandle::default(), now);
        assert_eq!(r.id, a.id);
        assert!(r.resumed);
        // The same agent process reconnecting (the app restarted) resumes.
        t.close(&r.id, r.conn, now);
        let back = t.open(
            Some("shared"),
            agent("A, renamed", 801, &[900, 50, 1]),
            ConnHandle::default(),
            now,
        );
        assert_eq!(back.id, a.id);
    }
}
