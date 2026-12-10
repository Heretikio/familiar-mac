//! Familiar for Mac as a client of the Familiar browser extension's bridge
//! (DESIGN 10.3, 10.4; M5 contract item 6). The browser's native host owns
//! the bridge socket; this side connects the way the browser's own MCP
//! servers do (`host/tool-runtime.js`): a `client_hello` line, then
//! `tool_request` lines answered by `tool_response` or `tool_error` under
//! the id this side chose.
//!
//! Two kinds of connection:
//!
//! - one for lookups, as session `familiar-mac`: `clients_list` (which
//!   browser session serves the same agent) and `window_map {}` (every
//!   browser window; the host answers it only for connections whose hello
//!   says `client: "familiar-mac"`);
//! - one per browser session that `familiar.<tool>` batch steps run in, as
//!   that session, so the extension treats them as the agent's own calls
//!   (its tabs, its permission rules). It is closed when the batch ends, so
//!   it never keeps a session alive after its agent left. Bypass mode is
//!   never claimed, whatever the agent's own connection has.
//!
//! Where the socket is: [`fm_proto::bridge::BridgeEnv::candidates`], tried
//! in order; the first that accepts a connection is used and reported in
//! `familiar/status` (doctor compares it with the host's path).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use fm_proto::bridge::{self, BridgeClient, BridgeEnv, Candidate, Reply};
use fm_proto::errors::{ErrorCode, ToolError};
use serde_json::{Value, json};

/// The session the lookup connection announces.
pub const LOOKUP_SESSION: &str = bridge::MAC_CLIENT;
/// How long a browser tool may take (the browser's own MCP servers wait 60 s).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a lookup may take.
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Why a bridge request did not get an answer.
#[derive(Debug, Clone, PartialEq)]
pub enum BridgeError {
    /// Nothing listens at any of these paths: no browser with Familiar runs.
    NotRunning(Vec<PathBuf>),
    /// The bridge runs, but no browser session belongs to this agent.
    NoSession(Vec<i32>),
    /// The host or the browser answered `tool_error`.
    Failed(String),
    /// The connection broke while waiting; the request may have run.
    Lost(String),
    /// No answer in time; the request may still run.
    Timeout(Duration),
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BridgeError::NotRunning(paths) => write!(
                f,
                "no browser with the Familiar extension is connected (nothing answers at {})",
                paths
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(" or ")
            ),
            BridgeError::NoSession(agents) => write!(
                f,
                "the Familiar extension has no session for this agent (no familiar MCP server was started by {})",
                match agents.first() {
                    Some(p) => format!("pid {p}"),
                    None => format!("a process {} knows", fm_proto::os::PRODUCT),
                }
            ),
            BridgeError::Failed(m) => write!(f, "the browser said: {m}"),
            BridgeError::Lost(m) => write!(
                f,
                "the link to the browser closed after the request was sent ({m}), so it may have run; check the page before repeating it"
            ),
            BridgeError::Timeout(d) => write!(
                f,
                "the browser did not answer within {} s; the request may still run, so check the page before repeating it",
                d.as_secs()
            ),
        }
    }
}

impl BridgeError {
    /// The catalogue error for an agent.
    pub fn to_tool_error(&self) -> ToolError {
        // Unreachable is browser_unavailable; a browser that answered with
        // an error, or that took the request and then went quiet, is
        // browser_error (its next step neither says the extension is
        // unreachable nor points at the Mac's mac_wait_for).
        let code = match self {
            BridgeError::NotRunning(_) | BridgeError::NoSession(_) => ErrorCode::BrowserUnavailable,
            BridgeError::Failed(_) | BridgeError::Lost(_) | BridgeError::Timeout(_) => {
                ErrorCode::BrowserError
            }
        };
        ToolError::new(code, format!("{self}."))
    }
}

/// One connection.
struct Link {
    w: UnixStream,
    r: BufReader<UnixStream>,
    /// Bytes of a line not yet complete (a read can time out mid-line).
    pending: Vec<u8>,
    next: u64,
}

impl Link {
    fn open(c: &Candidate, session: &str) -> std::io::Result<Link> {
        let mut w = UnixStream::connect(&c.path)?;
        let hello = bridge::client_hello(session, std::process::id());
        w.write_all(format!("{hello}\n").as_bytes())?;
        let r = BufReader::new(w.try_clone()?);
        Ok(Link {
            w,
            r,
            pending: Vec::new(),
            next: 0,
        })
    }

    fn request(
        &mut self,
        tool: &str,
        args: &Value,
        timeout: Duration,
    ) -> Result<Value, BridgeError> {
        self.next += 1;
        let id = self.next;
        let line = format!("{}\n", bridge::tool_request(id, tool, args));
        self.w
            .write_all(line.as_bytes())
            .map_err(|e| BridgeError::Lost(e.to_string()))?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let _ = self
                    .w
                    .write_all(format!("{}\n", bridge::tool_cancel(id)).as_bytes());
                return Err(BridgeError::Timeout(timeout));
            }
            let _ = self.r.get_ref().set_read_timeout(Some(left));
            match self.r.read_until(b'\n', &mut self.pending) {
                Ok(0) => return Err(BridgeError::Lost("the bridge closed the connection".into())),
                Ok(_) if self.pending.ends_with(b"\n") => {
                    let line = String::from_utf8_lossy(&self.pending).into_owned();
                    self.pending.clear();
                    match bridge::parse_reply(&line) {
                        Some((got, Reply::Result(v))) if got == id => return Ok(v),
                        Some((got, Reply::Error(m))) if got == id => {
                            return Err(BridgeError::Failed(m));
                        }
                        _ => {}
                    }
                }
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(BridgeError::Lost(e.to_string())),
            }
        }
    }
}

/// The bridge client of the app.
pub struct Bridge {
    env: BridgeEnv,
    links: Mutex<HashMap<String, Arc<Mutex<Link>>>>,
    /// The address that answered last.
    used: Mutex<Option<Candidate>>,
    last_error: Mutex<Option<String>>,
    /// Mac session to the browser session its batch steps ran in.
    paired: Mutex<HashMap<String, String>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Bridge {
    pub fn new(env: BridgeEnv) -> Bridge {
        Bridge {
            env,
            links: Mutex::new(HashMap::new()),
            used: Mutex::new(None),
            last_error: Mutex::new(None),
            paired: Mutex::new(HashMap::new()),
        }
    }

    pub fn env(&self) -> &BridgeEnv {
        &self.env
    }

    fn connect(&self, session: &str) -> Result<Link, BridgeError> {
        let mut tried = Vec::new();
        for c in self.env.candidates() {
            match Link::open(&c, session) {
                Ok(l) => {
                    *lock(&self.used) = Some(c);
                    return Ok(l);
                }
                Err(_) => tried.push(c.path),
            }
        }
        Err(BridgeError::NotRunning(tried))
    }

    fn link(&self, session: &str) -> Result<Arc<Mutex<Link>>, BridgeError> {
        if let Some(l) = lock(&self.links).get(session) {
            return Ok(l.clone());
        }
        let l = Arc::new(Mutex::new(self.connect(session)?));
        lock(&self.links).insert(session.to_string(), l.clone());
        Ok(l)
    }

    /// One request as `session`; the answer is an MCP tool result. A link
    /// that broke is dropped, so the next request connects again (once
    /// here, when the request was not sent at all).
    pub fn request(
        &self,
        session: &str,
        tool: &str,
        args: &Value,
        timeout: Duration,
    ) -> Result<Value, BridgeError> {
        let link = self.link(session)?;
        let r = lock(&link).request(tool, args, timeout);
        if let Err(e) = &r {
            *lock(&self.last_error) = Some(e.to_string());
            if matches!(e, BridgeError::Lost(_)) {
                lock(&self.links).remove(session);
            }
        }
        r
    }

    /// Every client attached to the bridge.
    pub fn clients(&self) -> Result<Vec<BridgeClient>, BridgeError> {
        let r = self.request(LOOKUP_SESSION, "clients_list", &json!({}), LOOKUP_TIMEOUT);
        let r = match r {
            // A host restarted since the last lookup: one fresh try.
            Err(BridgeError::Lost(_)) => {
                self.request(LOOKUP_SESSION, "clients_list", &json!({}), LOOKUP_TIMEOUT)
            }
            r => r,
        }?;
        Ok(bridge::parse_clients(&r))
    }

    /// The browser session that serves the same agent (see
    /// [`fm_proto::bridge::pick_session`]), remembered for `mac_session`.
    pub fn pair(
        &self,
        mac_session: &str,
        hint: Option<&str>,
        agents: &[i32],
    ) -> Result<String, BridgeError> {
        let list = self.clients()?;
        let s = bridge::pick_session(&list, hint, agents)
            .ok_or_else(|| BridgeError::NoSession(agents.to_vec()))?;
        lock(&self.paired).insert(mac_session.to_string(), s.clone());
        Ok(s)
    }

    /// `window_map {}`: every normal window of the browser the bridge
    /// routes to, as the extension reports them.
    pub fn window_map(&self, timeout: Duration) -> Result<Value, BridgeError> {
        let r = self.request(LOOKUP_SESSION, "window_map", &json!({}), timeout)?;
        bridge::result_json(&r).ok_or_else(|| {
            BridgeError::Failed(
                bridge::result_text(&r)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_string(),
            )
        })
    }

    /// Closes the connection made for `mac_session`'s browser steps.
    pub fn release(&self, mac_session: &str) {
        let Some(s) = lock(&self.paired).remove(mac_session) else {
            return;
        };
        if s != LOOKUP_SESSION
            && let Some(l) = lock(&self.links).remove(&s)
        {
            let _ = lock(&l).w.shutdown(std::net::Shutdown::Both);
        }
    }

    /// Open connections (tests).
    pub fn open_sessions(&self) -> Vec<String> {
        let mut v: Vec<String> = lock(&self.links).keys().cloned().collect();
        v.sort();
        v
    }

    /// What `familiar/status` reports: the addresses tried and which one
    /// answers now, the host's address, and this process's `TMPDIR`, so
    /// doctor can tell whether both sides agree.
    pub fn status(&self) -> Value {
        let mut answering: Option<Candidate> = None;
        let cands: Vec<Value> = self
            .env
            .candidates()
            .into_iter()
            .map(|c| {
                let present = std::fs::symlink_metadata(&c.path)
                    .map(|m| {
                        use std::os::unix::fs::FileTypeExt;
                        m.file_type().is_socket()
                    })
                    .unwrap_or(false);
                // Connect and close at once: the host drops a connection
                // that sends no hello.
                let answers = present && UnixStream::connect(&c.path).is_ok();
                if answers && answering.is_none() {
                    answering = Some(c.clone());
                }
                json!({"path": c.path, "source": c.source, "present": present, "answers": answers})
            })
            .collect();
        let host = self.env.host_path();
        json!({
            "path": answering.as_ref().map(|c| c.path.clone()),
            "source": answering.as_ref().map(|c| c.source),
            "connected": !lock(&self.links).is_empty(),
            "candidates": cands,
            "host_path": host.path,
            "host_source": host.source,
            "tmpdir": self.env.tmpdir,
            "user_temp": self.env.user_temp,
            "last_error": *lock(&self.last_error),
        })
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! A stand-in for the browser's native host on a scratch socket: it
    //! records every hello and request, and answers with a handler. Never
    //! the real bridge.

    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};

    pub type Handler = Arc<dyn Fn(&str, &Value, &Value) -> Value + Send + Sync>;

    #[derive(Clone, Default)]
    pub struct Seen {
        pub hellos: Arc<Mutex<Vec<Value>>>,
        pub requests: Arc<Mutex<Vec<(String, String, Value)>>>,
        pub closed: Arc<Mutex<usize>>,
    }

    pub struct FakeHost {
        pub seen: Seen,
    }

    /// An MCP text result holding `v` as JSON, the way extension tools answer.
    pub fn json_result(v: Value) -> Value {
        json!({"content": [{"type": "text", "text": v.to_string()}]})
    }

    impl FakeHost {
        /// Listens on `path`; `handler(session, tool, args)` gives the
        /// `result`, or `{"__error": "..."}` for a `tool_error`.
        pub fn start(path: &Path, handler: Handler) -> FakeHost {
            let _ = std::fs::remove_file(path);
            let l = UnixListener::bind(path).unwrap();
            let seen = Seen::default();
            let s2 = seen.clone();
            std::thread::spawn(move || {
                for c in l.incoming() {
                    let Ok(c) = c else { break };
                    let h = handler.clone();
                    let s = s2.clone();
                    std::thread::spawn(move || serve(c, h, s));
                }
            });
            FakeHost { seen }
        }

        pub fn requests(&self) -> Vec<(String, String, Value)> {
            self.seen.requests.lock().unwrap().clone()
        }

        pub fn hellos(&self) -> Vec<Value> {
            self.seen.hellos.lock().unwrap().clone()
        }
    }

    fn serve(c: UnixStream, h: Handler, seen: Seen) {
        let mut w = c.try_clone().unwrap();
        let r = BufReader::new(c);
        let mut session = String::new();
        let mut first = true;
        for line in r.lines() {
            let Ok(line) = line else { break };
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if first {
                first = false;
                session = v["session"].as_str().unwrap_or("").to_string();
                seen.hellos.lock().unwrap().push(v);
                let _ = writeln!(w, "{}", json!({"type": "client_ack", "clientId": "1"}));
                continue;
            }
            if v["type"] != "tool_request" {
                continue;
            }
            let tool = v["tool"].as_str().unwrap_or("").to_string();
            seen.requests
                .lock()
                .unwrap()
                .push((session.clone(), tool.clone(), v["args"].clone()));
            let out = h(&session, &json!(tool), &v["args"]);
            // A notice first, which the client must skip.
            let _ = writeln!(w, "{}", json!({"type": "recording_complete"}));
            let answer = match out.get("__error").and_then(Value::as_str) {
                Some(e) => json!({"id": v["id"], "type": "tool_error", "error": e}),
                None => json!({"id": v["id"], "type": "tool_response", "result": out}),
            };
            let _ = writeln!(w, "{answer}");
        }
        *seen.closed.lock().unwrap() += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{FakeHost, json_result};
    use super::*;
    use crate::testutil::scratch_dir;
    use fm_proto::bridge::PathSource;

    fn env_at(dir: &std::path::Path, pipe: Option<PathBuf>) -> BridgeEnv {
        BridgeEnv {
            home: dir.join("home"),
            pipe: pipe.map(|p| p.to_string_lossy().into_owned()),
            config_dir: Some(dir.join("fconfig")),
            tmpdir: Some(dir.join("tmp").to_string_lossy().into_owned()),
            user_temp: dir.join("ut"),
            uid: 501,
        }
    }

    fn clients_answer() -> Value {
        json_result(json!({"clients": [
            {"clientId": "1", "session": "agent-browser", "name": "pi", "pid": 70, "ppid": 812, "client": null, "bypass": true, "connectedAt": 5, "self": false},
            {"clientId": "2", "session": "familiar-mac", "name": "Familiar for Mac", "pid": 9, "ppid": null, "client": "familiar-mac", "bypass": false, "connectedAt": 6, "self": true}
        ]}))
    }

    #[test]
    fn nothing_listening_is_not_running_with_the_paths_tried() {
        let d = scratch_dir("bridge-none");
        let b = Bridge::new(env_at(&d, None));
        let e = b.clients().unwrap_err();
        let BridgeError::NotRunning(paths) = &e else {
            panic!("{e:?}")
        };
        assert_eq!(paths.len(), 2, "{paths:?}");
        assert_eq!(e.to_tool_error().code, ErrorCode::BrowserUnavailable);
        let st = b.status();
        assert_eq!(st["path"], Value::Null);
        assert_eq!(st["connected"], false);
        assert_eq!(st["candidates"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn hello_says_familiar_mac_and_lookups_pair_by_agent_pid() {
        let d = scratch_dir("bridge-pair");
        let sock = d.join("b.sock");
        let host = FakeHost::start(
            &sock,
            Arc::new(|_s: &str, tool: &Value, _a: &Value| match tool.as_str() {
                Some("clients_list") => clients_answer(),
                Some("window_map") => json_result(
                    json!({"browser": {"name": "Chrome"}, "session": "familiar-mac", "windows": []}),
                ),
                _ => json!({"__error": "unknown tool"}),
            }),
        );
        let b = Bridge::new(env_at(&d, Some(sock.clone())));
        assert_eq!(b.pair("s1", None, &[812]).unwrap(), "agent-browser");
        assert_eq!(
            b.pair("s1", Some("agent-browser"), &[]).unwrap(),
            "agent-browser"
        );
        assert_eq!(
            b.pair("s1", None, &[999]).unwrap_err(),
            BridgeError::NoSession(vec![999])
        );
        let wm = b.window_map(LOOKUP_TIMEOUT).unwrap();
        assert_eq!(wm["browser"]["name"], "Chrome");
        let hellos = host.hellos();
        assert_eq!(hellos.len(), 1, "one lookup connection: {hellos:?}");
        assert_eq!(hellos[0]["type"], "client_hello");
        assert_eq!(hellos[0]["client"], "familiar-mac");
        assert_eq!(hellos[0]["session"], LOOKUP_SESSION);
        assert!(hellos[0].get("bypass").is_none());
        let st = b.status();
        assert_eq!(st["path"], json!(sock));
        assert_eq!(st["source"], json!(PathSource::Env));
        assert_eq!(st["connected"], true);
    }

    #[test]
    fn tool_requests_run_as_the_session_and_errors_come_back() {
        let d = scratch_dir("bridge-tool");
        let sock = d.join("b.sock");
        let host = FakeHost::start(
            &sock,
            Arc::new(|s: &str, tool: &Value, a: &Value| match tool.as_str() {
                Some("navigate") => {
                    json!({"content": [{"type": "text", "text": format!("went to {} as {s}", a["url"].as_str().unwrap_or(""))}]})
                }
                _ => json!({"__error": "no browser is connected"}),
            }),
        );
        let b = Bridge::new(env_at(&d, Some(sock)));
        let r = b
            .request(
                "agent-browser",
                "navigate",
                &json!({"url": "https://example.com"}),
                REQUEST_TIMEOUT,
            )
            .unwrap();
        assert_eq!(
            bridge::result_text(&r),
            "went to https://example.com as agent-browser"
        );
        let e = b
            .request("agent-browser", "nope", &json!({}), REQUEST_TIMEOUT)
            .unwrap_err();
        assert_eq!(e, BridgeError::Failed("no browser is connected".into()));
        // The browser answered: not "unreachable".
        let t = e.to_tool_error();
        assert_eq!(t.code, ErrorCode::BrowserError);
        assert!(!t.render().contains("not reachable"), "{}", t.render());
        assert_eq!(host.requests().len(), 2);
        lock(&b.paired).insert("s1".into(), "agent-browser".into());
        assert_eq!(b.open_sessions(), vec!["agent-browser".to_string()]);
        b.release("s1");
        assert!(b.open_sessions().is_empty());
    }

    #[test]
    fn a_silent_host_times_out_and_the_request_is_withdrawn() {
        let d = scratch_dir("bridge-slow");
        let sock = d.join("b.sock");
        let _ = std::fs::remove_file(&sock);
        let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let got = Arc::new(Mutex::new(Vec::<String>::new()));
        let g2 = got.clone();
        std::thread::spawn(move || {
            let (c, _) = l.accept().unwrap();
            for line in BufReader::new(c).lines().map_while(Result::ok) {
                g2.lock().unwrap().push(line);
            }
        });
        let b = Bridge::new(env_at(&d, Some(sock)));
        let e = b
            .request("x", "navigate", &json!({}), Duration::from_millis(200))
            .unwrap_err();
        assert_eq!(e, BridgeError::Timeout(Duration::from_millis(200)));
        let t = e.to_tool_error();
        assert_eq!(t.code, ErrorCode::BrowserError);
        let r = t.render();
        assert!(!r.contains("2 s"), "{r}");
        assert!(!r.contains("mac_wait_for"), "{r}");
        assert!(
            r.contains("within 0 s") || r.contains("did not answer"),
            "{r}"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while got.lock().unwrap().len() < 3 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let lines = got.lock().unwrap().clone();
        assert!(lines[2].contains("tool_cancel"), "{lines:?}");
    }
}
