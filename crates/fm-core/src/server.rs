//! The socket server (DESIGN 4.1 to 4.4): one accept thread; per connection
//! the peer checks, the parent chain, the hello, the session, then the MCP
//! layer (`fm_mcp::serve_connection`) on that connection's own thread.

use fm_proto::os::{Os, PRODUCT};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use fm_mcp::{ConnHandle, ServeConfig, ToolFilter};
use fm_proto::audit::{SessionMeta, now_rfc3339};
use fm_proto::errors::ErrorCode;
use fm_proto::handler::{ClientInfo, ToolHandler};
use fm_proto::ids::SessionId;
use fm_proto::wire::{Frame, Hello, HelloAck, HelloError, PROTO};
use fm_sec::{PeerCheck, PeerError, PeerInfo};

use crate::chain;
use crate::dispatcher::Dispatcher;
use crate::sessions::Opened;
use crate::state::{AppState, UiEvent};

/// How long a new connection gets to send its hello.
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest hello line accepted (it carries the client's initialize params).
pub const MAX_HELLO: usize = 1024 * 1024;

/// The peer check of DESIGN 4.3 on credentials already read (lets tests
/// forge a peer). A signed app demands the helper's signature; an unsigned
/// build checks the uid only.
pub fn check_peer(info: &PeerInfo, expected_helper: &str) -> Result<PeerCheck, PeerError> {
    fm_sec::check_peer_info(info, expected_helper)
}

/// Reads the hello line byte by byte, so nothing after it is consumed
/// (the client may send its first JSON-RPC message right behind it).
pub fn read_hello_line(stream: &mut UnixStream) -> io::Result<String> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let n = stream.read(&mut byte)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "closed before the hello",
            ));
        }
        if byte[0] == b'\n' {
            break;
        }
        if buf.len() >= MAX_HELLO {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "hello too long"));
        }
        buf.push(byte[0]);
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    String::from_utf8(buf)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "hello is not UTF-8"))
}

fn send_frame(stream: &mut UnixStream, f: &Frame) -> io::Result<()> {
    let mut line = f.to_line();
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()
}

fn hello_error(stream: &mut UnixStream, code: ErrorCode, message: &str) {
    let _ = send_frame(
        stream,
        &Frame::HelloError(HelloError {
            code,
            message: message.to_string(),
        }),
    );
}

/// Who is behind a connection.
pub fn identify(peer_pid: i32, hello_cwd: &str, home: &Path) -> ClientInfo {
    let steps = chain::walk(peer_pid);
    // The agent's working directory as the kernel reports it; the hello's
    // cwd only when the agent's cannot be read.
    let cwd = steps
        .get(1)
        .and_then(|s| chain::proc_cwd(s.pid))
        .or_else(|| chain::proc_cwd(peer_pid))
        .or_else(|| (!hello_cwd.is_empty()).then(|| hello_cwd.to_string()));
    let display_name = chain::display_name(&steps, cwd.as_deref(), home);
    ClientInfo {
        display_name,
        kind: fm_proto::wire::HelloKind::Mcp,
        pid: peer_pid,
        cwd,
        chain: steps.iter().map(chain::Step::to_chain_step).collect(),
    }
}

/// Serves `listener` on an accept thread with the app's dispatcher.
pub fn start_accepting(state: Arc<AppState>, listener: UnixListener) {
    let handler: Arc<dyn ToolHandler> = Arc::new(Dispatcher::new(state.clone()));
    state.listening.store(true, Ordering::SeqCst);
    std::thread::Builder::new()
        .name("accept".into())
        .spawn(move || accept_loop(state, listener, handler))
        .expect("accept thread");
}

/// Hands the socket over to a new instance ("Restart Familiar"): stops
/// accepting, waits for the accept loop to close its listener (the socket
/// file stays; the new instance removes it once nothing answers), then runs
/// `open`. When `open` fails, this instance binds the socket again and goes
/// on serving, so a failed restart never leaves it running but unreachable.
pub fn hand_over(
    state: &Arc<AppState>,
    open: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    state.accepting.store(false, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(2);
    while state.listening.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let Err(why) = open() else {
        return Ok(());
    };
    state.accepting.store(true, Ordering::SeqCst);
    if state.listening.load(Ordering::SeqCst) {
        // The old loop never stopped; it is still serving.
        return Err(why);
    }
    match crate::socket::bind(&state.socket_path) {
        Ok((l, _)) => {
            state
                .log
                .log("socket: listening again after the failed restart");
            start_accepting(state.clone(), l);
            Err(why)
        }
        Err(e) => Err(format!(
            "{why}; and the socket could not be bound again ({e}), so quit {PRODUCT} and open it again"
        )),
    }
}

/// Runs the accept loop until `state.accepting` goes false.
pub fn accept_loop(state: Arc<AppState>, listener: UnixListener, handler: Arc<dyn ToolHandler>) {
    let fd = listener.as_raw_fd();
    state.listening.store(true, Ordering::SeqCst);
    while state.accepting.load(Ordering::SeqCst) {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        let rc = unsafe { libc::poll(&mut pfd, 1, 250) };
        if rc <= 0 {
            continue;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let st = state.clone();
                let h = handler.clone();
                std::thread::spawn(move || handle_connection(st, stream, h));
            }
            Err(e) => {
                state.log.log(&format!("socket: accept failed: {e}"));
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    drop(listener);
    state.listening.store(false, Ordering::SeqCst);
    state.log.log("socket: no longer accepting");
}

/// What a refused helper is told: on the Mac its signature is not the
/// app's; Linux builds are not signed, and the installed file decides.
pub fn refused_helper_text(os: Os, app_name: &str, why: &str) -> String {
    match os {
        Os::Mac => format!("this helper is not the one signed for {app_name} ({why})."),
        Os::Linux => format!("this helper is not the one installed with {app_name} ({why})."),
    }
}

/// One connection, start to end.
pub fn handle_connection(
    state: Arc<AppState>,
    mut stream: UnixStream,
    handler: Arc<dyn ToolHandler>,
) {
    let info = match fm_sec::peer_info(stream.as_raw_fd()) {
        Ok(i) => i,
        Err(e) => {
            state.log.log(&format!("socket: cannot read the peer: {e}"));
            return;
        }
    };
    let expected = state.variant.helper_id();
    match check_peer(&info, expected) {
        Ok(how) => state.log.log(&format!(
            "socket: pid {} admitted: {}",
            info.pid,
            how.describe()
        )),
        Err(PeerError::WrongUser { peer, .. }) => {
            state.log.log(&format!(
                "socket: refused pid {} running as uid {peer}",
                info.pid
            ));
            return;
        }
        Err(e) => {
            state
                .log
                .log(&format!("socket: refused pid {}: {e}", info.pid));
            hello_error(
                &mut stream,
                ErrorCode::AppUpdated,
                &refused_helper_text(Os::CURRENT, state.variant.app_name(), &e.to_string()),
            );
            return;
        }
    }
    let _ = stream.set_read_timeout(Some(HELLO_TIMEOUT));
    let line = match read_hello_line(&mut stream) {
        Ok(l) => l,
        Err(e) => {
            state
                .log
                .log(&format!("socket: no hello from pid {}: {e}", info.pid));
            return;
        }
    };
    let hello: Hello = match Frame::parse(&line) {
        Ok(Frame::Hello(h)) => h,
        Ok(_) | Err(_) => {
            hello_error(
                &mut stream,
                ErrorCode::InvalidArgs,
                "the first line must be a hello frame.",
            );
            return;
        }
    };
    if hello.proto != PROTO {
        hello_error(
            &mut stream,
            ErrorCode::AppUpdated,
            &format!(
                "the helper speaks hello version {}, this app speaks {PROTO}.",
                hello.proto
            ),
        );
        return;
    }
    let _ = stream.set_read_timeout(None);
    let mut client = identify(info.pid, &hello.cwd, &state.env.home);
    client.kind = hello.kind;
    let client = Arc::new(client);
    let handle = ConnHandle::new(stream.try_clone().ok());
    let opened = admit(&state, &hello, client.clone(), handle.clone());
    let ack = Frame::HelloAck(HelloAck {
        proto: PROTO,
        app_version: fm_proto::VERSION.to_string(),
        session: opened.id.to_string(),
    });
    if let Err(e) = send_frame(&mut stream, &ack) {
        state
            .log
            .log(&format!("socket: cannot answer the hello: {e}"));
        state
            .sessions
            .close(&opened.id, opened.conn, Instant::now());
        return;
    }
    state.log.log(&format!(
        "session {}: {} ({}), {}",
        opened.id,
        client.display_name,
        if opened.resumed { "resumed" } else { "new" },
        match hello.kind {
            fm_proto::wire::HelloKind::Mcp => "mcp",
            fm_proto::wire::HelloKind::Cli => "cli",
        }
    ));
    state.ui.send(UiEvent::SessionsChanged);
    let config = ServeConfig {
        filter: ToolFilter::from_env(&hello.env),
        handle: Some(handle),
        ..ServeConfig::default()
    };
    let r = fm_mcp::serve_connection(stream, hello, opened.id.clone(), client, handler, config);
    if let Err(e) = r {
        state
            .log
            .log(&format!("session {}: connection ended: {e}", opened.id));
    }
    state
        .sessions
        .close(&opened.id, opened.conn, Instant::now());
    state.ui.send(UiEvent::SessionsChanged);
}

/// Opens or resumes the session and writes its audit header.
pub fn admit(
    state: &AppState,
    hello: &Hello,
    client: Arc<ClientInfo>,
    stream: ConnHandle,
) -> Opened {
    let requested = hello.env.get("FAMILIAR_SESSION").map(String::as_str);
    let opened = state
        .sessions
        .open(requested, client.clone(), stream, Instant::now());
    if requested
        .and_then(SessionId::new)
        .is_some_and(|r| r != opened.id)
    {
        state.log.log(&format!(
            "session {}: FAMILIAR_SESSION {:?} is in use by another agent, so this one got its own session",
            opened.id,
            requested.unwrap_or_default()
        ));
    }
    // A resumed session keeps its audit header (who started it, and when).
    if opened.resumed && state.audit.has_session(&opened.id) {
        return opened;
    }
    let meta = SessionMeta {
        session: opened.id.to_string(),
        client_name: client.display_name.clone(),
        process_chain: client.chain.clone(),
        cwd: client.cwd.clone(),
        started: now_rfc3339(),
        ended: None,
        app_version: fm_proto::VERSION.to_string(),
        approval_mode: serde_json::to_value(state.settings.effective().approval)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(|| "automatic".into()),
        linked_browser_session: None,
    };
    if let Err(e) = state.audit.start_session(&opened.id, meta) {
        state
            .log
            .log(&format!("audit: cannot start {}: {e}", opened.id));
    }
    opened
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatcher::Dispatcher;
    use crate::socket;
    use crate::testutil::{TestEngine, TestUi, test_state};
    use fm_proto::wire::HelloKind;
    use std::collections::BTreeMap;
    use std::io::BufRead;

    #[test]
    fn the_same_uid_unsigned_client_is_accepted_and_a_forged_uid_is_refused() {
        let (a, _b) = UnixStream::pair().unwrap();
        let info = fm_sec::peer_info(a.as_raw_fd()).unwrap();
        assert_eq!(
            check_peer(&info, "io.heretik.familiar-mac.dev.helper").unwrap(),
            PeerCheck::UidOnly
        );
        let forged = PeerInfo {
            uid: info.uid + 1,
            ..info
        };
        assert!(matches!(
            check_peer(&forged, "io.heretik.familiar-mac.dev.helper"),
            Err(PeerError::WrongUser { .. })
        ));
    }

    #[test]
    fn a_refused_helper_hears_the_word_of_its_system() {
        let mac = refused_helper_text(Os::Mac, "Familiar for Mac", "x");
        assert_eq!(
            mac,
            "this helper is not the one signed for Familiar for Mac (x)."
        );
        let linux = refused_helper_text(Os::Linux, "Familiar for Linux", "x");
        assert!(!linux.contains("signed"), "{linux}");
        assert!(
            linux.contains("installed with Familiar for Linux"),
            "{linux}"
        );
    }

    #[test]
    fn hello_is_read_without_consuming_what_follows() {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        b.write_all(b"{\"type\":\"hello\"}\n{\"jsonrpc\":\"2.0\"}\n")
            .unwrap();
        assert_eq!(read_hello_line(&mut a).unwrap(), "{\"type\":\"hello\"}");
        let mut r = io::BufReader::new(a);
        let mut next = String::new();
        r.read_line(&mut next).unwrap();
        assert_eq!(next, "{\"jsonrpc\":\"2.0\"}\n");
    }

    fn hello_line(session: Option<&str>) -> String {
        let mut env = BTreeMap::new();
        if let Some(s) = session {
            env.insert("FAMILIAR_SESSION".to_string(), s.to_string());
        }
        let mut l = Frame::Hello(Hello {
            proto: PROTO,
            kind: HelloKind::Mcp,
            helper_version: "0.1.0".into(),
            initialize: serde_json::json!({}),
            env,
            cwd: "/".into(),
        })
        .to_line();
        l.push('\n');
        l
    }

    fn read_frame(s: &mut UnixStream) -> Frame {
        Frame::parse(&read_hello_line(s).unwrap()).unwrap()
    }

    #[test]
    fn serves_a_hello_over_a_real_socket() {
        let engine = TestEngine::ok("x");
        let ui = TestUi::new();
        let st = test_state("server-hello", engine.clone(), ui.clone());
        let (listener, _) = socket::bind(&st.socket_path).unwrap();
        let handler: Arc<dyn ToolHandler> = Arc::new(Dispatcher::new(st.clone()));
        let st2 = st.clone();
        let t = std::thread::spawn(move || accept_loop(st2, listener, handler));

        let mut c = UnixStream::connect(&st.socket_path).unwrap();
        c.write_all(hello_line(Some("letter-7")).as_bytes())
            .unwrap();
        match read_frame(&mut c) {
            Frame::HelloAck(a) => {
                assert_eq!(a.session, "letter-7");
                assert_eq!(a.proto, PROTO);
            }
            other => panic!("{other:?}"),
        }
        // The session exists, with its client named from the chain and an audit header.
        let views = st.sessions.views();
        let v = views.iter().find(|v| v.id.as_str() == "letter-7").unwrap();
        assert!(!v.client.is_empty());
        assert!(
            st.audit
                .root()
                .join("letter-7")
                .join("mac-session.json")
                .exists()
        );
        drop(c);

        // A generated id when the client sets none.
        let mut c2 = UnixStream::connect(&st.socket_path).unwrap();
        c2.write_all(hello_line(None).as_bytes()).unwrap();
        match read_frame(&mut c2) {
            Frame::HelloAck(a) => assert!(a.session.starts_with('s') && a.session.len() == 5),
            other => panic!("{other:?}"),
        }
        drop(c2);

        // A wrong first line gets a hello_error.
        let mut c3 = UnixStream::connect(&st.socket_path).unwrap();
        c3.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":1}\n")
            .unwrap();
        assert!(matches!(read_frame(&mut c3), Frame::HelloError(_)));

        // Wait until the connections are closed (the MCP layer returns), then
        // the sessions are kept, and end_session runs only after expiry.
        let t0 = Instant::now();
        while st.sessions.connected_count() > 0 && t0.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let id = fm_proto::ids::SessionId::new("letter-7").unwrap();
        assert!(st.sessions.contains(&id), "kept after disconnect");
        assert!(st.reap_sessions(Instant::now()).is_empty());
        assert!(engine.ended().is_empty());
        let later =
            Instant::now() + crate::sessions::KEEP_AFTER_DISCONNECT + Duration::from_secs(1);
        let gone = st.reap_sessions(later);
        assert!(gone.contains(&id));
        assert!(engine.ended().contains(&id));
        let meta =
            std::fs::read_to_string(st.audit.root().join("letter-7").join("mac-session.json"))
                .unwrap();
        assert!(meta.contains("\"ended\""));
        assert!(ui.events().contains(&UiEvent::SessionsChanged));

        st.accepting.store(false, Ordering::SeqCst);
        t.join().unwrap();
    }

    #[test]
    fn a_failed_restart_keeps_serving_and_a_good_one_frees_the_socket() {
        let st = test_state("restart", TestEngine::ok("x"), TestUi::new());
        let (l, _) = socket::bind(&st.socket_path).unwrap();
        start_accepting(st.clone(), l);
        assert!(socket::answers(&st.socket_path, Duration::from_secs(1)));

        // The new instance does not start: this one binds again and serves.
        let r = hand_over(&st, || {
            // While the new instance would start, nothing answers here.
            assert!(!st.listening.load(Ordering::SeqCst));
            Err("it did not start".into())
        });
        assert_eq!(r, Err("it did not start".to_string()));
        assert!(st.accepting.load(Ordering::SeqCst));
        let mut c = UnixStream::connect(&st.socket_path).unwrap();
        c.write_all(hello_line(None).as_bytes()).unwrap();
        assert!(matches!(read_frame(&mut c), Frame::HelloAck(_)));
        drop(c);

        // It starts: this instance stops answering, and a new instance can bind.
        assert_eq!(hand_over(&st, || Ok(())), Ok(()));
        assert!(!st.listening.load(Ordering::SeqCst));
        assert!(!socket::answers(
            &st.socket_path,
            Duration::from_millis(300)
        ));
        let (_l2, left) = socket::bind(&st.socket_path).unwrap();
        assert_eq!(left, socket::Leftover::RemovedDead);
    }
}
