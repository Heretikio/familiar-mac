//! A stub [`ToolHandler`] for this crate's tests, the helper's integration
//! tests and the protocol tests (through `fm-testserver`). It never touches
//! a real app. What each tool does here:
//!
//! | Tool | Stub behaviour |
//! |---|---|
//! | `mac_context` | lists Finder (and the fixture when `FM_TESTSERVER_FIXTURE=1`), the session and the arguments |
//! | `mac_find` | echo: `echo <arguments as JSON>` |
//! | `mac_wait_for` | slow: runs `timeout_s` seconds (default 10), stops early when cancelled; with `text: "progress"` it also reports progress itself every 100 ms |
//! | `mac_type` | crash on demand: `text: "panic"` panics inside the handler; `text: "exit"` ends the process (only in `fm-testserver`, which allows it) |
//! | `mac_read` | a result of about 100 KiB (to test the byte cap) |
//! | `mac_open` | a text block and a 1x1 PNG image block |
//! | others | `stub <tool> <arguments>` |
//!
//! Admin methods: `familiar/status` (an object naming the stub),
//! `familiar/quit` (sets [`StubHandler::quit_requested`]), `familiar/fail`
//! (a `ToolError`). Every call, cancellation and closed session is recorded
//! in [`StubHandler::events`] and, when a log path is set, appended to it as
//! one JSON line each.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{CallContext, ToolHandler};
use fm_proto::ids::SessionId;
use fm_proto::results::{ImageBlock, ToolOutput};
use fm_proto::tools::ToolCall;
use serde_json::{Value, json};

/// A 1x1 transparent PNG.
pub const TINY_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

/// See the module documentation.
#[derive(Default)]
pub struct StubHandler {
    events: Mutex<Vec<Value>>,
    log: Option<PathBuf>,
    /// `mac_type` with `exit` may end the process (fm-testserver only).
    pub allow_exit: bool,
    /// `mac_context` also lists the fixture app.
    pub fixture_running: bool,
    quit: AtomicBool,
}

impl StubHandler {
    pub fn new() -> StubHandler {
        StubHandler::default()
    }

    /// A handler that also appends every event to `log`.
    pub fn with_log(log: Option<PathBuf>) -> StubHandler {
        StubHandler {
            log,
            ..StubHandler::default()
        }
    }

    /// Records one event.
    pub fn record(&self, event: Value) {
        if let Some(path) = &self.log
            && let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path)
        {
            let _ = writeln!(f, "{event}");
        }
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(event);
    }

    /// Everything recorded so far.
    pub fn events(&self) -> Vec<Value> {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// True once an event with `event == kind` (and `tool == tool` when given) was recorded.
    pub fn saw(&self, kind: &str, tool: Option<&str>) -> bool {
        self.events()
            .iter()
            .any(|e| e["event"] == kind && tool.is_none_or(|t| e["tool"] == t))
    }

    /// True after a `familiar/quit`.
    pub fn quit_requested(&self) -> bool {
        self.quit.load(Ordering::SeqCst)
    }

    fn slow(&self, ctx: &CallContext, seconds: f64, report: bool) -> ToolOutput {
        let start = Instant::now();
        let length = Duration::from_secs_f64(seconds.clamp(0.0, 30.0));
        let mut last_report = Instant::now();
        let mut step = 0.0;
        while start.elapsed() < length {
            if ctx.cancel.is_cancelled() {
                self.record(json!({"event": "cancelled", "tool": "mac_wait_for", "session": ctx.session.as_str()}));
                return ToolOutput::text(format!(
                    "cancelled after {:.1} s",
                    start.elapsed().as_secs_f64()
                ));
            }
            if report && last_report.elapsed() >= Duration::from_millis(100) {
                step += 1.0;
                ctx.progress.progress(step, None, Some("stub step"));
                last_report = Instant::now();
            }
            thread::sleep(Duration::from_millis(5));
        }
        ToolOutput::text(format!("waited {seconds} s"))
    }
}

impl ToolHandler for StubHandler {
    fn call(&self, ctx: &CallContext, call: ToolCall) -> ToolOutput {
        let args = call.args_json();
        self.record(json!({
            "event": "call",
            "tool": call.name(),
            "args": args,
            "session": ctx.session.as_str(),
        }));
        match call {
            ToolCall::Context(_) => {
                let mut s = format!(
                    "Familiar for Mac test server, session {}, client {}.\nApps:\n  Finder (com.apple.finder) pid:1",
                    ctx.session, ctx.client.display_name
                );
                if self.fixture_running {
                    s.push_str("\n  Familiar Fixture (io.heretik.familiar-mac.fixture) pid:2");
                }
                s.push_str(&format!("\nArguments: {args}"));
                ToolOutput::text(s)
            }
            ToolCall::Find(_) => ToolOutput::text(format!("echo {args}")),
            ToolCall::WaitFor(a) => self.slow(
                ctx,
                a.timeout_s.unwrap_or(10.0),
                a.text.as_deref() == Some("progress"),
            ),
            ToolCall::Type(a) => match a.text.as_str() {
                "panic" => panic!("crash on demand"),
                "exit" if self.allow_exit => std::process::exit(70),
                t => ToolOutput::text(format!("typed {t:?}")),
            },
            ToolCall::Read(_) => ToolOutput::text(
                (0..4000)
                    .map(|i| format!("  static text \"row {i:05}\" [m{i}]\n"))
                    .collect::<String>(),
            ),
            ToolCall::Open(_) => ToolOutput {
                text: "opened (stub); image frame (0, 0) 1x1".into(),
                images: vec![ImageBlock {
                    mime_type: "image/png".into(),
                    data: TINY_PNG.into(),
                }],
                is_error: false,
            },
            other => ToolOutput::text(format!("stub {} {args}", other.name())),
        }
    }

    fn admin(&self, ctx: &CallContext, method: &str, params: Value) -> Result<Value, ToolError> {
        self.record(json!({"event": "admin", "method": method, "params": params}));
        match method {
            "familiar/status" => Ok(json!({
                "app": "fm-testserver",
                "app_version": fm_proto::VERSION,
                "variant": "test",
                "session": ctx.session.as_str(),
                "client": ctx.client.display_name,
            })),
            "familiar/quit" => {
                self.quit.store(true, Ordering::SeqCst);
                Ok(json!({ "quitting": true }))
            }
            "familiar/fail" => Err(ToolError::new(
                ErrorCode::Internal,
                "the stub failed on purpose.",
            )),
            m => Err(ToolError::new(
                ErrorCode::InvalidArgs,
                format!("there is no admin method {m:?}."),
            )),
        }
    }

    fn session_closed(&self, session: &SessionId) {
        self.record(json!({"event": "closed", "session": session.as_str()}));
    }
}
