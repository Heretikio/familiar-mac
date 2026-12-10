//! One served connection: newline-delimited JSON-RPC 2.0 after the hello.
//!
//! Threads (DESIGN 19.2): the caller's thread reads lines; one writer thread
//! is the only writer of the socket, fed by a channel, so responses and
//! progress from any thread never interleave; each `tools/call` and each
//! admin method runs on its own thread with the call's [`CancelToken`] and
//! [`ProgressSink`]. A panic inside the handler is caught at the edge of
//! that thread and becomes an `internal` error; the connection keeps working.

use fm_proto::os::PRODUCT;
use std::collections::HashMap;
use std::io::{self, BufReader};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{
    CallContext, CancelToken, ClientInfo, NoProgress, ProgressSink, ToolHandler,
};
use fm_proto::ids::SessionId;
use fm_proto::jsonrpc::{
    self, INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST, Id, METHOD_NOT_FOUND, Message,
    Notification, PARSE_ERROR, Request, Response, RpcError,
};
use fm_proto::results::ToolOutput;
use fm_proto::tools::ToolCall;
use fm_proto::wire::{Hello, HelloKind, read_line, write_line};
use serde_json::{Map, Value, json};

use crate::{Broadcaster, ToolFilter, initialize_result, tools_list_json, validate_with};

/// JSON-RPC error code of a `familiar/*` admin method that failed with a
/// [`ToolError`]; the message is the rendered error, `data.code` its code.
pub const TOOL_ERROR: i64 = -32000;

/// Settings of one served connection.
#[derive(Debug, Clone)]
pub struct ServeConfig {
    /// How often a running call with a progress token sends progress (DESIGN 5.2: 5 s).
    pub progress_interval: Duration,
    /// Which tools the session sees. Left at its default (no limits), the
    /// filter is read from the hello's env (`FAMILIAR_MAC_TOOLS`,
    /// `FAMILIAR_MAC_HIDE_TOOLS`); any other value is used as given.
    pub filter: ToolFilter,
    /// Where `notifications/tools/list_changed` comes from: the process-wide
    /// [`Broadcaster::global`] by default.
    pub broadcaster: Broadcaster,
    /// A handle the caller keeps to end this connection with a notice.
    pub handle: Option<ConnHandle>,
}

impl Default for ServeConfig {
    fn default() -> Self {
        ServeConfig {
            progress_interval: Duration::from_secs(5),
            filter: ToolFilter::default(),
            broadcaster: Broadcaster::global().clone(),
            handle: None,
        }
    }
}

/// The method of the notice sent before the app ends a connection on the
/// user's request (the menu's Disconnect). The helper answers what still
/// waits with `disconnected` and does not reconnect.
pub const DISCONNECTED_NOTICE: &str = "notifications/familiar/disconnected";

/// Ends one connection from outside it, with a notice first.
///
/// The notice goes through the connection's writer thread, so it never
/// interleaves with a response being written, and the writer shuts the
/// socket down only after it is out. Before the connection is served (or
/// after it ended) the stream is simply shut down.
#[derive(Clone, Default)]
pub struct ConnHandle(Arc<Mutex<HandleInner>>);

#[derive(Default)]
struct HandleInner {
    stream: Option<UnixStream>,
    out: Option<Sender<String>>,
}

impl std::fmt::Debug for ConnHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = self.lock();
        f.debug_struct("ConnHandle")
            .field("stream", &g.stream.is_some())
            .field("serving", &g.out.is_some())
            .finish()
    }
}

/// What the writer thread is told to do after the queued lines: shut down.
/// No JSON-RPC line is ever empty.
const CLOSE: &str = "";

impl ConnHandle {
    /// A handle over a clone of the connection's stream.
    pub fn new(stream: Option<UnixStream>) -> ConnHandle {
        ConnHandle(Arc::new(Mutex::new(HandleInner { stream, out: None })))
    }

    fn lock(&self) -> MutexGuard<'_, HandleInner> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn attach(&self, out: Sender<String>) {
        self.lock().out = Some(out);
    }

    fn detach(&self) {
        self.lock().out = None;
    }

    /// Sends `method` with `params` to the peer, then ends the connection.
    /// Returns false when there was nothing to end.
    pub fn close_with_notice(&self, method: &str, params: Option<Value>) -> bool {
        let g = self.lock();
        if let Some(out) = &g.out {
            let line = Message::Notification(Notification::new(method, params)).to_line();
            if out.send(line).is_ok() && out.send(CLOSE.to_string()).is_ok() {
                return true;
            }
        }
        match &g.stream {
            Some(s) => {
                let _ = s.shutdown(Shutdown::Both);
                true
            }
            None => false,
        }
    }
}

/// A tool's output as an MCP `tools/call` result: a text block (cut under
/// the byte cap) and any image blocks, with `isError`.
pub fn output_result(out: ToolOutput) -> Value {
    let out = out.capped();
    let mut content = Vec::new();
    if !out.text.is_empty() || out.images.is_empty() {
        content.push(json!({ "type": "text", "text": out.text }));
    }
    for img in out.images {
        content.push(json!({ "type": "image", "data": img.data, "mimeType": img.mime_type }));
    }
    json!({ "content": content, "isError": out.is_error })
}

/// Serves one admitted connection until it closes. The hello was already
/// read and acknowledged by the caller; every following line is MCP JSON-RPC.
///
/// When the peer closes, every call still running is cancelled (its token
/// is set and its result is dropped) and [`ToolHandler::session_closed`] is
/// called. Returns `Ok` at end of stream and on a reset by the peer.
pub fn serve_connection(
    stream: UnixStream,
    hello: Hello,
    session: SessionId,
    client: Arc<ClientInfo>,
    handler: Arc<dyn ToolHandler>,
    config: ServeConfig,
) -> io::Result<()> {
    let filter = if config.filter == ToolFilter::default() {
        ToolFilter::from_env(&hello.env)
    } else {
        config.filter.clone()
    };
    let write_half = stream.try_clone()?;
    let closer = stream.try_clone()?;
    let (tx, rx) = mpsc::channel::<String>();
    thread::Builder::new()
        .name("fm-mcp-writer".into())
        .spawn(move || writer_loop(write_half, rx))?;
    let registration = config.broadcaster.register(tx.clone());
    if let Some(h) = &config.handle {
        h.attach(tx.clone());
    }
    let conn = Arc::new(Conn {
        session,
        client,
        handler,
        kind: hello.kind,
        filter,
        interval: config.progress_interval,
        out: tx,
        inflight: Mutex::new(HashMap::new()),
    });

    let mut reader = BufReader::new(stream);
    let result = loop {
        match read_line(&mut reader) {
            Ok(None) => break Ok(()),
            Ok(Some(line)) => {
                if !line.trim().is_empty() {
                    conn.handle_line(&line);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                // Oversized or not UTF-8: refused, and the stream goes on.
                conn.send(Message::Response(Response::err(
                    None,
                    RpcError::new(PARSE_ERROR, format!("parse error: {e}")),
                )));
            }
            Err(e) if is_disconnect(&e) => break Ok(()),
            Err(e) => break Err(e),
        }
    };

    config.broadcaster.unregister(registration);
    if let Some(h) = &config.handle {
        h.detach();
    }
    for token in conn.lock_inflight().values() {
        token.cancel();
    }
    conn.handler.session_closed(&conn.session);
    let _ = closer.shutdown(Shutdown::Both);
    result
}

fn is_disconnect(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
    )
}

fn writer_loop(mut stream: UnixStream, rx: mpsc::Receiver<String>) {
    for line in rx {
        if line == CLOSE {
            // Everything queued before is out; the reader sees the end next.
            let _ = stream.shutdown(Shutdown::Both);
            break;
        }
        if write_line(&mut stream, &line).is_err() {
            break;
        }
    }
}

struct Conn {
    session: SessionId,
    client: Arc<ClientInfo>,
    handler: Arc<dyn ToolHandler>,
    kind: HelloKind,
    filter: ToolFilter,
    interval: Duration,
    out: Sender<String>,
    /// Running `tools/call` requests by id.
    inflight: Mutex<HashMap<Id, CancelToken>>,
}

impl Conn {
    fn send(&self, m: Message) {
        // The writer is gone only when the socket is; nothing to do then.
        let _ = self.out.send(m.to_line());
    }

    fn ok(&self, id: Id, result: Value) {
        self.send(Message::Response(Response::ok(id, result)));
    }

    fn err(&self, id: Id, code: i64, message: impl Into<String>) {
        self.send(Message::Response(Response::err(
            Some(id),
            RpcError::new(code, message),
        )));
    }

    fn lock_inflight(&self) -> MutexGuard<'_, HashMap<Id, CancelToken>> {
        self.inflight.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn handle_line(self: &Arc<Self>, line: &str) {
        match jsonrpc::parse(line) {
            Err(f) => self.send(Message::Response(f.response())),
            Ok(Message::Request(r)) => self.request(r),
            Ok(Message::Notification(n)) => self.notification(n),
            // This server sends no requests, so there is nothing to match.
            Ok(Message::Response(_)) => {}
        }
    }

    fn request(self: &Arc<Self>, r: Request) {
        let params = r.params.clone().unwrap_or(Value::Null);
        match r.method.as_str() {
            "initialize" => self.ok(r.id, initialize_result(&params)),
            "ping" => self.ok(r.id, json!({})),
            "tools/list" => self.ok(r.id, tools_list_json(&self.filter)),
            "tools/call" => self.tools_call(r.id, params),
            m if m.starts_with("familiar/") => {
                // The browser extension's MCP server reaches these two
                // through an mcp session (M5); every other admin method is
                // for the command line only.
                if self.kind == HelloKind::Cli || fm_proto::browser::is_browser_method(m) {
                    self.admin(r.id, r.method, params);
                } else {
                    self.err(
                        r.id,
                        METHOD_NOT_FOUND,
                        format!("{m} is only for the familiar-mac command line"),
                    );
                }
            }
            m => self.err(
                r.id,
                METHOD_NOT_FOUND,
                format!("method {m:?} is not supported"),
            ),
        }
    }

    fn notification(&self, n: Notification) {
        if n.method == "notifications/cancelled" {
            let id = n
                .params
                .as_ref()
                .and_then(|p| p.get("requestId"))
                .and_then(|v| serde_json::from_value::<Id>(v.clone()).ok());
            if let Some(id) = id
                && let Some(token) = self.lock_inflight().get(&id)
            {
                token.cancel();
            }
        }
        // notifications/initialized and anything else need no answer.
    }

    fn tools_call(self: &Arc<Self>, id: Id, params: Value) {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return self.err(id, INVALID_PARAMS, "tools/call needs params.name");
        };
        let args = params.get("arguments").cloned().unwrap_or(Value::Null);
        let token = params
            .get("_meta")
            .and_then(|m| m.get("progressToken"))
            .filter(|t| t.is_string() || t.is_number())
            .cloned();
        let call = match validate_with(&self.filter, name, args) {
            Ok(c) => c,
            Err(e) => return self.ok(id, output_result(ToolOutput::error(&e))),
        };
        let cancel = CancelToken::new();
        {
            let mut inflight = self.lock_inflight();
            if inflight.contains_key(&id) {
                drop(inflight);
                return self.err(
                    id,
                    INVALID_REQUEST,
                    "a call with this request id is still running",
                );
            }
            inflight.insert(id.clone(), cancel.clone());
        }
        let conn = Arc::clone(self);
        let thread_id = id.clone();
        let spawned = thread::Builder::new()
            .name(format!("fm-mcp-call-{}", call.name()))
            .spawn(move || conn.run_call(thread_id, call, cancel, token));
        if let Err(e) = spawned {
            self.lock_inflight().remove(&id);
            self.err(id, INTERNAL_ERROR, format!("cannot start the call: {e}"));
        }
    }

    fn run_call(&self, id: Id, call: ToolCall, cancel: CancelToken, token: Option<Value>) {
        let started = Instant::now();
        let sink = token.map(|t| Arc::new(TokenProgress::new(t, self.out.clone())));
        let progress: Arc<dyn ProgressSink> = match &sink {
            Some(s) => s.clone(),
            None => Arc::new(NoProgress),
        };
        let ctx = CallContext {
            session: self.session.clone(),
            client: Arc::clone(&self.client),
            progress,
            cancel: cancel.clone(),
            started: Instant::now(),
        };
        let ticker = sink
            .as_ref()
            .map(|s| Ticker::start(Arc::clone(s), self.interval, started));
        let handler = Arc::clone(&self.handler);
        let out = catch_unwind(AssertUnwindSafe(|| handler.call(&ctx, call)))
            .unwrap_or_else(|p| ToolOutput::error(&panic_error(p.as_ref())));
        if let Some(t) = ticker {
            t.stop();
        }
        if let Some(s) = &sink {
            s.close();
        }
        self.lock_inflight().remove(&id);
        // A cancelled request gets no response (MCP cancellation rules).
        if !cancel.is_cancelled() {
            self.ok(id, output_result(out));
        }
    }

    fn admin(self: &Arc<Self>, id: Id, method: String, params: Value) {
        let conn = Arc::clone(self);
        let thread_id = id.clone();
        let spawned = thread::Builder::new()
            .name("fm-mcp-admin".into())
            .spawn(move || {
                let ctx = CallContext::new(conn.session.clone(), Arc::clone(&conn.client));
                let handler = Arc::clone(&conn.handler);
                let r = catch_unwind(AssertUnwindSafe(|| handler.admin(&ctx, &method, params)))
                    .unwrap_or_else(|p| Err(panic_error(p.as_ref())));
                match r {
                    Ok(v) => conn.ok(thread_id, v),
                    Err(e) => conn.send(Message::Response(Response::err(
                        Some(thread_id),
                        RpcError {
                            code: TOOL_ERROR,
                            message: e.render(),
                            data: Some(json!({ "code": e.code })),
                        },
                    ))),
                }
            });
        if let Err(e) = spawned {
            self.err(id, INTERNAL_ERROR, format!("cannot start the call: {e}"));
        }
    }
}

fn panic_error(payload: &(dyn std::any::Any + Send)) -> ToolError {
    let what = payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no message".to_string());
    ToolError::new(
        ErrorCode::Internal,
        format!("the call failed inside {PRODUCT} (panic: {what})."),
    )
}

/// Progress for a call that carried a progress token. Values only increase:
/// a value at or below the last one sent is raised to one more than it.
struct TokenProgress {
    token: Value,
    out: Sender<String>,
    state: Mutex<ProgressState>,
}

#[derive(Default)]
struct ProgressState {
    last: Option<f64>,
    closed: bool,
}

impl TokenProgress {
    fn new(token: Value, out: Sender<String>) -> TokenProgress {
        TokenProgress {
            token,
            out,
            state: Mutex::new(ProgressState::default()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, ProgressState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn send(&self, progress: Option<f64>, total: Option<f64>, message: Option<&str>) {
        let mut st = self.lock();
        if st.closed {
            return;
        }
        let next = st.last.map_or(1.0, |l| l + 1.0);
        let value = match (progress, st.last) {
            (Some(p), Some(l)) if p > l => p,
            (Some(p), None) => p,
            _ => next,
        };
        st.last = Some(value);
        let mut params = Map::new();
        params.insert("progressToken".into(), self.token.clone());
        params.insert("progress".into(), json!(value));
        if let Some(t) = total {
            params.insert("total".into(), json!(t));
        }
        if let Some(m) = message {
            params.insert("message".into(), json!(m));
        }
        let n = Notification::new("notifications/progress", Some(Value::Object(params)));
        // Sent while holding the lock so values reach the writer in order.
        let _ = self.out.send(Message::Notification(n).to_line());
    }

    /// No progress after the result.
    fn close(&self) {
        self.lock().closed = true;
    }
}

impl ProgressSink for TokenProgress {
    fn progress(&self, progress: f64, total: Option<f64>, message: Option<&str>) {
        let p = progress.is_finite().then_some(progress);
        self.send(p, total, message);
    }
}

/// Sends a progress notification every interval while a call runs.
struct Ticker {
    stop: Sender<()>,
    thread: thread::JoinHandle<()>,
}

impl Ticker {
    fn start(sink: Arc<TokenProgress>, interval: Duration, started: Instant) -> Ticker {
        let (stop, rx) = mpsc::channel::<()>();
        let thread = thread::spawn(move || {
            // Stops on the stop message or when the call side is dropped.
            while let Err(RecvTimeoutError::Timeout) = rx.recv_timeout(interval) {
                let secs = started.elapsed().as_secs_f64();
                sink.send(None, None, Some(&format!("working, {secs:.0} s")));
            }
        });
        Ticker { stop, thread }
    }

    fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.thread.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_result_has_text_and_image_blocks() {
        let mut out = ToolOutput::text("frame (0, 0) 10x10");
        out.images.push(fm_proto::results::ImageBlock {
            mime_type: "image/png".into(),
            data: "AAAA".into(),
        });
        let v = output_result(out);
        assert_eq!(
            v["content"][0],
            json!({"type": "text", "text": "frame (0, 0) 10x10"})
        );
        assert_eq!(
            v["content"][1],
            json!({"type": "image", "data": "AAAA", "mimeType": "image/png"})
        );
        assert_eq!(v["isError"], false);
        let e = output_result(ToolOutput::error(&ToolError::stub("x")));
        assert_eq!(e["isError"], true);
        assert_eq!(e["content"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_100_kib_result_is_capped_under_18_kib() {
        let text: String = (0..4000)
            .map(|i| format!("row {i:05} of a long table.....\n"))
            .collect();
        assert!(text.len() >= 100 * 1024);
        let v = output_result(ToolOutput::text(text));
        let t = v["content"][0]["text"].as_str().unwrap();
        assert!(t.len() < 18 * 1024, "{} bytes", t.len());
        assert!(t.contains("[Cut at "));
    }

    #[test]
    fn progress_values_only_increase() {
        let (tx, rx) = mpsc::channel();
        let p = TokenProgress::new(json!("tok"), tx);
        p.progress(0.0, Some(3.0), Some("start"));
        p.send(None, None, None);
        p.progress(1.0, Some(3.0), None);
        p.progress(5.0, None, None);
        p.close();
        p.progress(6.0, None, None);
        let vals: Vec<f64> = rx
            .try_iter()
            .map(|l| {
                let v: Value = serde_json::from_str(&l).unwrap();
                assert_eq!(v["method"], "notifications/progress");
                assert_eq!(v["params"]["progressToken"], "tok");
                v["params"]["progress"].as_f64().unwrap()
            })
            .collect();
        assert_eq!(vals, vec![0.0, 1.0, 2.0, 5.0]);
    }
}
