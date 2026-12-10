//! Test server for the helper's integration tests and the protocol tests:
//! binds `FAMILIAR_MAC_SOCK`, answers each hello and serves
//! [`fm_mcp::stub::StubHandler`] (echo, slow with progress, cancellable,
//! crash on demand). It never touches a real app.
//!
//! Environment:
//! - `FAMILIAR_MAC_SOCK` (required): the socket to bind; a leftover file there is replaced.
//! - `FM_TESTSERVER_LOG`: append every hello, call, cancellation and closed session as JSON lines.
//! - `FM_TESTSERVER_PROGRESS_MS`: progress interval of running calls (default 5000).
//! - `FM_TESTSERVER_HELLO_ERROR`: answer every hello with a hello_error of this code (for example `app_updated`).
//! - `FM_TESTSERVER_FIXTURE=1`: `mac_context` also lists the fixture app.
//! - `FM_TESTSERVER_DISCONNECT_MS`: this long after each hello, end the
//!   connection with the disconnect notice, as the menu's Disconnect does.

use std::io::BufReader;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use fm_mcp::stub::StubHandler;
use fm_mcp::{ConnHandle, DISCONNECTED_NOTICE, ServeConfig, serve_connection};
use fm_proto::errors::ErrorCode;
use fm_proto::handler::ClientInfo;
use fm_proto::ids::SessionId;
use fm_proto::wire::{Frame, HelloAck, HelloError, PROTO, read_line, write_line};
use serde_json::json;

fn main() -> ExitCode {
    let Some(sock) = std::env::var_os("FAMILIAR_MAC_SOCK").filter(|s| !s.is_empty()) else {
        eprintln!("fm-testserver: set FAMILIAR_MAC_SOCK to the socket path");
        return ExitCode::from(2);
    };
    let sock = PathBuf::from(sock);
    let log = std::env::var_os("FM_TESTSERVER_LOG").map(PathBuf::from);
    let interval = std::env::var("FM_TESTSERVER_PROGRESS_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(5));
    let hello_error = match std::env::var("FM_TESTSERVER_HELLO_ERROR") {
        Ok(v) if !v.is_empty() => match ErrorCode::parse(&v) {
            Some(c) => Some(c),
            None => {
                eprintln!("fm-testserver: unknown error code {v:?}");
                return ExitCode::from(2);
            }
        },
        _ => None,
    };

    if let Some(dir) = sock.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::remove_file(&sock);
    let listener = match UnixListener::bind(&sock) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("fm-testserver: cannot bind {}: {e}", sock.display());
            return ExitCode::from(1);
        }
    };
    eprintln!("fm-testserver: listening on {}", sock.display());

    let mut handler = StubHandler::with_log(log);
    handler.allow_exit = true;
    handler.fixture_running = std::env::var("FM_TESTSERVER_FIXTURE").as_deref() == Ok("1");
    let handler = Arc::new(handler);

    // familiar/quit: stop accepting, give in-flight answers a moment, exit.
    {
        let handler = Arc::clone(&handler);
        let sock = sock.clone();
        thread::spawn(move || {
            while !handler.quit_requested() {
                thread::sleep(Duration::from_millis(20));
            }
            let _ = std::fs::remove_file(&sock);
            thread::sleep(Duration::from_millis(200));
            std::process::exit(0);
        });
    }

    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let handler = Arc::clone(&handler);
        thread::spawn(move || serve_one(stream, handler, interval, hello_error));
    }
    ExitCode::SUCCESS
}

fn serve_one(
    stream: UnixStream,
    handler: Arc<StubHandler>,
    interval: Duration,
    hello_error: Option<ErrorCode>,
) {
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut writer = stream;
    let _ = read_half.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(read_half);
    let hello = match read_line(&mut reader)
        .ok()
        .flatten()
        .map(|l| Frame::parse(&l))
    {
        Some(Ok(Frame::Hello(h))) => h,
        _ => {
            let f = Frame::HelloError(HelloError {
                code: ErrorCode::InvalidArgs,
                message: "the first line must be a hello.".into(),
            });
            let _ = write_line(&mut writer, &f.to_line());
            return;
        }
    };
    handler.record(json!({"event": "hello", "hello": hello}));
    if let Some(code) = hello_error {
        let f = Frame::HelloError(HelloError {
            code,
            message: "fm-testserver refuses this session on purpose.".into(),
        });
        let _ = write_line(&mut writer, &f.to_line());
        return;
    }
    let session = hello
        .env
        .get("FAMILIAR_SESSION")
        .and_then(|s| SessionId::new(s))
        .unwrap_or_else(SessionId::generate);
    let ack = Frame::HelloAck(HelloAck {
        proto: PROTO,
        app_version: fm_proto::VERSION.to_string(),
        session: session.as_str().to_string(),
    });
    if write_line(&mut writer, &ack.to_line()).is_err() {
        return;
    }
    let _ = reader.get_ref().set_read_timeout(None);
    // Lines the hello reader buffered past the hello would be lost; the
    // helper sends nothing before the ack, so the buffer is empty here.
    let mut client = ClientInfo::named("fm-testserver client", hello.kind);
    client.cwd = Some(hello.cwd.clone());
    let stream = reader.into_inner();
    let handle = ConnHandle::new(stream.try_clone().ok());
    if let Some(ms) = std::env::var("FM_TESTSERVER_DISCONNECT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        let h = handle.clone();
        let handler = Arc::clone(&handler);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(ms));
            handler.record(json!({"event": "disconnect"}));
            h.close_with_notice(
                DISCONNECTED_NOTICE,
                Some(json!({"message": "the user disconnected this agent from fm-testserver."})),
            );
        });
    }
    let config = ServeConfig {
        progress_interval: interval,
        handle: Some(handle),
        ..ServeConfig::default()
    };
    let handler: Arc<dyn fm_proto::handler::ToolHandler> = handler;
    let _ = serve_connection(stream, hello, session, Arc::new(client), handler, config);
}
