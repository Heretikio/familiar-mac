//! `familiar-mac mcp`: the stdio MCP server agents spawn (DESIGN 4.4, 5).
//!
//! The helper answers `initialize` and `ping` itself and relays everything
//! else to the app over the socket, unchanged. It never makes a privileged
//! call and never resends a request:
//!
//! - `tools/list` is relayed while the app is up and answered from the tool
//!   table compiled into this binary while it is down, so the server always
//!   comes up at session start.
//! - A `tools/call` while the app is down connects first: one attempt, then
//!   the app is started once by path (inside a bundle only) and the socket is
//!   tried for up to 10 s; after that the call gets `app_not_running`. A
//!   `hello_error` from the app (`app_updated`, `launch_error`) is the call's
//!   result as the app worded it.
//! - When the socket drops, every request still waiting for the app gets an
//!   answer at once: calls get `app_restarted` with its next step, a pending
//!   `tools/list` gets the compiled list. The next call reconnects.
//! - `notifications/cancelled` is passed on and the request is forgotten, so
//!   a late answer is dropped and a later drop reports nothing for it.
//! - When the user disconnects this session from the app's menu, the app
//!   says so before closing: what still waits gets `disconnected`, and so
//!   does every later call; the helper does not reconnect.
//! - While a start of the app has just failed, calls that queued behind it
//!   try the socket once more and then get the same `app_not_running`,
//!   instead of each starting the app and waiting the full time again.

use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use fm_mcp::{DISCONNECTED_NOTICE, ToolFilter, initialize_result, output_result, tools_list_json};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::jsonrpc::{
    self, INTERNAL_ERROR, Id, METHOD_NOT_FOUND, Message, Notification, PARSE_ERROR, Response,
    RpcError,
};
use fm_proto::os::PRODUCT;
use fm_proto::results::ToolOutput;
use fm_proto::wire::{HelloKind, read_line, write_line};
use serde_json::{Value, json};

use crate::link::{self, Connected, Target};

pub fn run(args: &[String]) -> i32 {
    if let Some(a) = args.first() {
        eprintln!("familiar-mac mcp: unexpected argument {a:?}");
        return 2;
    }
    let relay = Relay::new(Target::from_process(), ToolFilter::from_process_env());
    let stdin = io::stdin();
    relay.serve(&mut stdin.lock(), Box::new(io::stdout()));
    0
}

/// What a request waiting for the app was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Call,
    List,
    Other,
}

struct Pending {
    kind: Kind,
    /// The connection it went out on; `None` while a call waits for one.
    generation: Option<u64>,
}

struct Link {
    generation: u64,
    writer: UnixStream,
}

struct Relay {
    target: Target,
    filter: ToolFilter,
    stdout: Mutex<Box<dyn Write + Send>>,
    link: Mutex<Option<Link>>,
    next_generation: Mutex<u64>,
    /// Held while connecting, so one caller starts the app and the rest wait.
    /// Holds the last failed start, so the callers that waited do not each
    /// start the app and wait the full time again.
    connecting: Mutex<Option<FailedStart>>,
    /// Set when the user disconnected this session in the app's menu: the
    /// app's words. Calls get `disconnected` from then on.
    disconnected: Mutex<Option<String>>,
    pending: Mutex<HashMap<Id, Pending>>,
    /// The client's `initialize` params, sent in every hello.
    init_params: Mutex<Value>,
    /// The client has listed the tools (from the compiled table or from an
    /// app): every later connection to an app, whose listing may differ
    /// (take-over parameters follow its settings), tells it to list again.
    listed: std::sync::atomic::AtomicBool,
}

/// A start of the app that ended without a connection.
struct FailedStart {
    at: Instant,
    err: ToolError,
}

/// How long a failed start is reused for callers that queued behind it.
const FAILED_START_REUSE: Duration = Duration::from_secs(5);

fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Relay {
    fn new(target: Target, filter: ToolFilter) -> Arc<Relay> {
        Arc::new(Relay {
            target,
            filter,
            stdout: Mutex::new(Box::new(io::sink())),
            link: Mutex::new(None),
            next_generation: Mutex::new(0),
            connecting: Mutex::new(None),
            disconnected: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            init_params: Mutex::new(json!({})),
            listed: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Reads the client's lines until stdin closes.
    fn serve<R: BufRead>(self: &Arc<Self>, input: &mut R, output: Box<dyn Write + Send>) {
        *lock(&self.stdout) = output;
        loop {
            match read_line(input) {
                Ok(None) => break,
                Ok(Some(line)) => {
                    if !line.trim().is_empty() {
                        self.on_client_line(&line);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    self.out(&Message::Response(Response::err(
                        None,
                        RpcError::new(PARSE_ERROR, format!("parse error: {e}")),
                    )));
                }
                Err(_) => break,
            }
        }
        if let Some(l) = lock(&self.link).take() {
            let _ = l.writer.shutdown(Shutdown::Both);
        }
    }

    fn out_line(&self, line: &str) {
        let mut w = lock(&self.stdout);
        // A client that stopped reading is gone; stdin will close too.
        let _ = write_line(&mut *w, line);
    }

    fn out(&self, m: &Message) {
        self.out_line(&m.to_line());
    }

    fn reply(&self, id: Id, result: Value) {
        self.out(&Message::Response(Response::ok(id, result)));
    }

    fn reply_err(&self, id: Id, code: i64, message: impl Into<String>) {
        self.out(&Message::Response(Response::err(
            Some(id),
            RpcError::new(code, message),
        )));
    }

    fn reply_tool_error(&self, id: Id, e: &ToolError) {
        self.reply(id, output_result(ToolOutput::error(e)));
    }

    /// A failure before the app answered: a tool error for a call, a
    /// JSON-RPC error starting with the code for any other request.
    fn fail(&self, id: Id, kind: Kind, e: &ToolError) {
        match kind {
            Kind::Call => self.reply_tool_error(id, e),
            _ => self.reply_err(id, fm_mcp::TOOL_ERROR, format!("{}: {}", e.code, e.message)),
        }
    }

    fn on_client_line(self: &Arc<Self>, line: &str) {
        match jsonrpc::parse(line) {
            Err(f) => self.out(&Message::Response(f.response())),
            Ok(Message::Request(r)) => match r.method.as_str() {
                "initialize" => {
                    let params = r.params.clone().unwrap_or_else(|| json!({}));
                    let result = initialize_result(&params);
                    *lock(&self.init_params) = params;
                    self.reply(r.id, result);
                }
                "ping" => self.reply(r.id, json!({})),
                "tools/list" => self.list(r.id, line),
                "tools/call" => self.call(r.id, line, Kind::Call),
                // The browser extension's two methods (M5) start the app
                // like a call does; it is their first request.
                m if fm_proto::browser::is_browser_method(m) => self.call(r.id, line, Kind::Other),
                _ => self.other(r.id, line),
            },
            Ok(Message::Notification(n)) => match n.method.as_str() {
                // The app's session starts with the hello; nothing to pass on.
                "notifications/initialized" => {}
                "notifications/cancelled" => {
                    let id = n
                        .params
                        .as_ref()
                        .and_then(|p| p.get("requestId"))
                        .and_then(|v| serde_json::from_value::<Id>(v.clone()).ok());
                    let gone = id.and_then(|id| lock(&self.pending).remove(&id));
                    if let Some(Pending {
                        generation: Some(g),
                        ..
                    }) = gone
                    {
                        self.send_to_app(g, line);
                    }
                }
                _ => {
                    if let Some(g) = self.current() {
                        self.send_to_app(g, line);
                    }
                }
            },
            Ok(Message::Response(_)) => {
                if let Some(g) = self.current() {
                    self.send_to_app(g, line);
                }
            }
        }
    }

    fn current(&self) -> Option<u64> {
        lock(&self.link).as_ref().map(|l| l.generation)
    }

    /// The `disconnected` error, when the user disconnected this session.
    fn disconnected_error(&self) -> Option<ToolError> {
        lock(&self.disconnected).as_ref().map(|m| disconnected(m))
    }

    fn list(self: &Arc<Self>, id: Id, line: &str) {
        if self.disconnected_error().is_some() {
            return self.reply(id, tools_list_json(&self.filter));
        }
        // One quick attempt when down, unless a call is already connecting.
        let g = self.current().or_else(|| {
            let mut guard = self.connecting.try_lock().ok()?;
            self.connect_locked(&mut guard, false).ok()
        });
        self.listed.store(true, std::sync::atomic::Ordering::SeqCst);
        match g {
            Some(g) => self.relay(id, Kind::List, g, line),
            None => self.reply(id, tools_list_json(&self.filter)),
        }
    }

    fn other(self: &Arc<Self>, id: Id, line: &str) {
        if let Some(e) = self.disconnected_error() {
            return self.reply_err(id, INTERNAL_ERROR, e.message);
        }
        match self.current() {
            Some(g) => self.relay(id, Kind::Other, g, line),
            None => self.reply_err(
                id,
                METHOD_NOT_FOUND,
                format!("{PRODUCT} is not running, and this helper answers only initialize, ping, tools/list and tools/call itself"),
            ),
        }
    }

    /// A tools/call, or a browser method (`kind` Other, whose failures are
    /// JSON-RPC errors named by their code, `app_not_running: ...`).
    fn call(self: &Arc<Self>, id: Id, line: &str, kind: Kind) {
        if let Some(e) = self.disconnected_error() {
            return self.fail(id, kind, &e);
        }
        if let Some(g) = self.current() {
            return self.relay(id, kind, g, line);
        }
        lock(&self.pending).insert(
            id.clone(),
            Pending {
                kind,
                generation: None,
            },
        );
        let relay = Arc::clone(self);
        let line = line.to_string();
        thread::spawn(move || {
            let connected = {
                let mut guard = lock(&relay.connecting);
                relay.connect_locked(&mut guard, true)
            };
            match connected {
                Ok(g) => {
                    let still_wanted = match lock(&relay.pending).get_mut(&id) {
                        Some(p) => {
                            p.generation = Some(g);
                            true
                        }
                        None => false,
                    };
                    if still_wanted {
                        relay.send_to_app(g, &line);
                    }
                }
                Err(e) => {
                    if lock(&relay.pending).remove(&id).is_some() {
                        relay.fail(id, kind, &e);
                    }
                }
            }
        });
    }

    /// Records `id` as waiting on connection `g`, then sends the line.
    fn relay(&self, id: Id, kind: Kind, g: u64, line: &str) {
        lock(&self.pending).insert(
            id,
            Pending {
                kind,
                generation: Some(g),
            },
        );
        self.send_to_app(g, line);
    }

    fn send_to_app(&self, g: u64, line: &str) {
        let failed = {
            let mut link = lock(&self.link);
            match link.as_mut() {
                Some(l) if l.generation == g => write_line(&mut l.writer, line).is_err(),
                // That connection is gone. Its reader may have answered what
                // waited on it before this request was recorded as waiting
                // on it, so answer again: link_down answers only what is
                // still waiting on `g`, and nothing twice.
                _ => true,
            }
        };
        if failed {
            self.link_down(g);
        }
    }

    /// Connects (the caller holds `connecting`). Returns the generation.
    fn connect_locked(
        self: &Arc<Self>,
        guard: &mut MutexGuard<'_, Option<FailedStart>>,
        start: bool,
    ) -> Result<u64, ToolError> {
        if let Some(g) = self.current() {
            return Ok(g);
        }
        if let Some(e) = self.disconnected_error() {
            return Err(e);
        }
        let hello = link::hello(HelloKind::Mcp, lock(&self.init_params).clone());
        // A start that failed a moment ago: one more try at the socket, but
        // no second start and no second wait.
        let recent = guard
            .as_ref()
            .filter(|f| f.at.elapsed() < FAILED_START_REUSE)
            .map(|f| f.err.clone());
        let start = start && recent.is_none();
        match link::connect(&self.target, &hello, start) {
            Ok(c) => {
                **guard = None;
                Ok(self.install(c))
            }
            Err(e) => {
                let err = e.to_tool_error(&self.target, start);
                if let Some(earlier) = recent {
                    return Err(earlier);
                }
                if start {
                    **guard = Some(FailedStart {
                        at: Instant::now(),
                        err: err.clone(),
                    });
                }
                Err(err)
            }
        }
    }

    fn install(self: &Arc<Self>, c: Connected) -> u64 {
        let g = {
            let mut n = lock(&self.next_generation);
            *n += 1;
            *n
        };
        *lock(&self.link) = Some(Link {
            generation: g,
            writer: c.writer,
        });
        // The list the client holds came from the compiled table or from
        // another run of the app, either of which may differ from this
        // app's (DESIGN 6.1: the take-over parameters follow its settings).
        if self.listed.load(std::sync::atomic::Ordering::SeqCst) {
            self.out(&Message::Notification(Notification::new(
                "notifications/tools/list_changed",
                None,
            )));
        }
        let relay = Arc::clone(self);
        let mut reader = c.reader;
        thread::spawn(move || {
            loop {
                match read_line(&mut reader) {
                    Ok(Some(line)) => relay.on_app_line(g, &line),
                    Ok(None) => break,
                    Err(e) if e.kind() == io::ErrorKind::InvalidData => continue,
                    Err(_) => break,
                }
            }
            relay.link_down(g);
        });
        g
    }

    fn on_app_line(&self, g: u64, line: &str) {
        match jsonrpc::parse(line) {
            Ok(Message::Notification(n)) if n.method == DISCONNECTED_NOTICE => {
                let message = n
                    .params
                    .as_ref()
                    .and_then(|p| p.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("the user disconnected this agent from {PRODUCT}."));
                *lock(&self.disconnected) = Some(message);
            }
            Ok(Message::Response(r)) => {
                let Some(id) = &r.id else { return };
                let mine = {
                    let mut pending = lock(&self.pending);
                    match pending.get(id) {
                        Some(p) if p.generation == Some(g) => pending.remove(id).is_some(),
                        _ => false,
                    }
                };
                // Cancelled or answered already: dropped.
                if mine {
                    self.out_line(line);
                }
            }
            Ok(_) => self.out_line(line),
            Err(_) => {}
        }
    }

    /// The connection `g` is gone: forget it and answer everything that
    /// waited on it. Idempotent.
    fn link_down(&self, g: u64) {
        {
            let mut link = lock(&self.link);
            if link.as_ref().is_some_and(|l| l.generation == g)
                && let Some(l) = link.take()
            {
                let _ = l.writer.shutdown(Shutdown::Both);
            }
        }
        let orphans: Vec<(Id, Kind)> = {
            let mut pending = lock(&self.pending);
            let ids: Vec<Id> = pending
                .iter()
                .filter(|(_, p)| p.generation == Some(g))
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| pending.remove(&id).map(|p| (id, p.kind)))
                .collect()
        };
        let gone = self.disconnected_error();
        for (id, kind) in orphans {
            match kind {
                Kind::Call => match &gone {
                    Some(e) => self.reply_tool_error(id, &disconnected_during(e)),
                    None => self.reply_tool_error(id, &app_restarted()),
                },
                Kind::List => self.reply(id, tools_list_json(&self.filter)),
                Kind::Other => self.reply_err(
                    id,
                    INTERNAL_ERROR,
                    match &gone {
                        Some(e) => e.message.clone(),
                        None => format!("{PRODUCT} restarted during this request"),
                    },
                ),
            }
        }
    }
}

/// The result of a call after the user disconnected this session.
fn disconnected(message: &str) -> ToolError {
    let m = message.trim().trim_end_matches('.');
    if m.is_empty() {
        return ToolError::new(
            ErrorCode::Disconnected,
            format!("the user disconnected this agent from {PRODUCT}."),
        );
    }
    ToolError::new(ErrorCode::Disconnected, format!("{m}."))
}

/// The result of a call that was in flight when the user disconnected.
fn disconnected_during(e: &ToolError) -> ToolError {
    ToolError::new(
        ErrorCode::Disconnected,
        format!("{} The action may or may not have happened.", e.message),
    )
}

/// The result of a call that was in flight when the app went away.
pub fn app_restarted() -> ToolError {
    ToolError::new(
        ErrorCode::AppRestarted,
        format!("{PRODUCT} restarted during this call; the action may or may not have happened."),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn app_restarted_reads_like_the_design() {
        assert_eq!(
            app_restarted().render(),
            format!(
                "Error [app_restarted]: {PRODUCT} restarted during this call; the action may or may not have happened.\nNext step: read the window again before repeating the action."
            )
        );
    }

    /// Collects what the relay writes to its "stdout".
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            lock(&self.0).extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Sink {
        fn lines(&self) -> Vec<Value> {
            String::from_utf8(lock(&self.0).clone())
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        }
    }

    #[test]
    fn answers_initialize_ping_and_tools_list_without_the_app() {
        let target = Target {
            socket: "/nonexistent/familiar-mac-test/mac.sock".into(),
            app_id: "io.heretik.familiar-mac.dev".into(),
            bundle: None,
            start_wait: Duration::from_millis(200),
        };
        let relay = Relay::new(target, ToolFilter::default());
        let sink = Sink::default();
        let input = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"resources/list"}"#,
            "garbage",
        ]
        .join("\n");
        relay.serve(&mut input.as_bytes(), Box::new(sink.clone()));
        let out = sink.lines();
        assert_eq!(out.len(), 5, "{out:?}");
        assert_eq!(out[0]["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(out[0]["result"]["serverInfo"]["name"], fm_proto::os::HELPER);
        assert_eq!(out[1]["result"], json!({}));
        assert_eq!(
            out[2]["result"]["tools"].as_array().unwrap().len(),
            fm_proto::tools::SHIPPED.len()
        );
        assert_eq!(out[3]["error"]["code"], METHOD_NOT_FOUND);
        assert_eq!(out[4]["error"]["code"], PARSE_ERROR);
    }

    #[test]
    fn a_request_sent_after_its_link_dropped_is_still_answered() {
        let target = Target {
            socket: "/nonexistent/familiar-mac-test/mac.sock".into(),
            app_id: "io.heretik.familiar-mac.dev".into(),
            bundle: None,
            start_wait: Duration::from_millis(200),
        };
        let relay = Relay::new(target, ToolFilter::default());
        let sink = Sink::default();
        *lock(&relay.stdout) = Box::new(sink.clone());
        // The reader of link 1 already ran link_down(1); then the call is
        // recorded as waiting on link 1 and sent.
        relay.relay(
            Id::Num(7),
            Kind::Call,
            1,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call"}"#,
        );
        let out = sink.lines();
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0]["id"], 7);
        assert!(
            out[0]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("Error [app_restarted]")
        );
        assert!(lock(&relay.pending).is_empty());
    }
}
