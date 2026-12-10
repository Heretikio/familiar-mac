//! The helper against fm-testserver on a real socket: tools/list with the
//! app down and up, a call in flight when the app dies, reconnecting after a
//! restart, app_not_running after the wait, the hello's env and cwd,
//! app_updated, progress and cancellation through the relay, and the CLI.
//!
//! Sockets live under `FM_TEST_SCRATCH` when set (a short scratch
//! folder), else the system temp folder. Nothing here starts an
//! app: a helper outside a bundle never runs `open`.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const HELPER: &str = env!("CARGO_BIN_EXE_familiar-mac");

fn bin_dir() -> PathBuf {
    Path::new(HELPER).parent().unwrap().to_path_buf()
}

/// fm-testserver lives in another package; build it once, next to the helper.
fn testserver() -> PathBuf {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
            let mut cmd = Command::new(cargo);
            cmd.current_dir(&root)
                .args(["build", "-q", "-p", "fm-mcp", "--bin", "fm-testserver"]);
            if bin_dir().ends_with("release") {
                cmd.arg("--release");
            }
            let st = cmd.status().expect("cargo runs");
            assert!(st.success(), "building fm-testserver failed");
            let p = bin_dir().join("fm-testserver");
            assert!(p.exists(), "{p:?}");
            p
        })
        .clone()
}

/// A folder for one test, removed when the test passes (kept on failure).
struct Scratch(PathBuf);

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if !thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn scratch() -> Scratch {
    static N: AtomicU32 = AtomicU32::new(0);
    let base = std::env::var_os("FM_TEST_SCRATCH")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!(
        "fmh-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("mac.sock");
    assert!(
        sock.as_os_str().len() < 100,
        "socket path too long for a Unix socket: {sock:?}"
    );
    Scratch(dir)
}

struct Server {
    child: Child,
    log: PathBuf,
}

impl Server {
    fn start(dir: &Path, extra: &[(&str, &str)]) -> Server {
        let sock = dir.join("mac.sock");
        let log = dir.join("server.log");
        let mut cmd = Command::new(testserver());
        cmd.env("FAMILIAR_MAC_SOCK", &sock)
            .env("FM_TESTSERVER_LOG", &log)
            .env("FM_TESTSERVER_PROGRESS_MS", "100")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let child = cmd.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::os::unix::net::UnixStream::connect(&sock).is_err() {
            assert!(Instant::now() < deadline, "fm-testserver did not start");
            thread::sleep(Duration::from_millis(10));
        }
        Server { child, log }
    }

    fn events(&self) -> Vec<Value> {
        events(&self.log)
    }

    fn wait_for(&self, kind: &str, tool: Option<&str>) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if self
                .events()
                .iter()
                .any(|e| e["event"] == kind && tool.is_none_or(|t| e["tool"] == t))
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "no {kind} event: {:?}",
                self.events()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.kill();
    }
}

fn events(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

struct Helper {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
}

fn helper_command(dir: &Path, extra: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(HELPER);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("FAMILIAR_MAC_SOCK", dir.join("mac.sock"))
        .env("FAMILIAR_MAC_START_WAIT_MS", "3000")
        .current_dir(dir);
    for (k, v) in extra {
        cmd.env(k, v);
    }
    cmd
}

impl Helper {
    fn start(dir: &Path, extra: &[(&str, &str)]) -> Helper {
        let mut child = helper_command(dir, extra)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let v: Value = serde_json::from_str(&line).expect("stdout carries only JSON-RPC");
                if tx.send(v).is_err() {
                    break;
                }
            }
        });
        let mut h = Helper { child, stdin, rx };
        h.send(
            json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "relay-test", "version": "1.0"}}}),
        );
        let (r, _) = h.response(0);
        assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
        h.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        h
    }

    fn send(&mut self, v: Value) {
        writeln!(self.stdin, "{v}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn response(&mut self, id: i64) -> (Value, Vec<Value>) {
        let mut notes = Vec::new();
        loop {
            let v = self
                .rx
                .recv_timeout(Duration::from_secs(15))
                .unwrap_or_else(|_| panic!("no response {id}; saw {notes:?}"));
            if v.get("id") == Some(&json!(id)) {
                return (v, notes);
            }
            notes.push(v);
        }
    }

    fn list(&mut self, id: i64) -> Vec<String> {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"}));
        let (r, _) = self.response(id);
        r["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    fn call(&mut self, id: i64, name: &str, args: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}}));
        self.response(id).0
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn text(r: &Value) -> String {
    r["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no text in {r}"))
        .to_string()
}

#[test]
fn tools_list_is_compiled_in_while_down_and_relayed_while_up() {
    let dir = scratch();
    let mut h = Helper::start(&dir, &[]);
    let down = h.list(1);
    assert_eq!(down.len(), fm_proto::tools::SHIPPED.len(), "{down:?}");
    assert!(down.iter().all(|n| n.starts_with("mac_")));

    let server = Server::start(&dir, &[]);
    h.send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    let (r, notes) = h.response(2);
    let up: Vec<String> = r["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(up, down);
    // The client listed from the compiled table: it is told to list again
    // once the app answers, since the app's listing may differ.
    assert!(
        notes
            .iter()
            .any(|n| n["method"] == "notifications/tools/list_changed"),
        "{notes:?}"
    );
    server.wait_for("hello", None);
    let hellos = server
        .events()
        .iter()
        .filter(|e| e["event"] == "hello")
        .count();
    assert_eq!(hellos, 1, "the list went through the app");
    drop(server);

    // Down again: answered from the table, no error.
    thread::sleep(Duration::from_millis(100));
    assert_eq!(h.list(3).len(), fm_proto::tools::SHIPPED.len());
}

#[test]
fn a_call_in_flight_when_the_app_dies_gets_app_restarted_and_the_next_call_reconnects() {
    let dir = scratch();
    let mut server = Server::start(&dir, &[]);
    let mut h = Helper::start(&dir, &[]);
    h.send(
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "mac_wait_for", "arguments": {"timeout_s": 20}}}),
    );
    server.wait_for("call", Some("mac_wait_for"));
    server.kill();
    let (r, _) = h.response(1);
    assert_eq!(r["result"]["isError"], true);
    assert_eq!(
        text(&r),
        "Error [app_restarted]: Familiar for Mac restarted during this call; the action may or may not have happened.\nNext step: read the window again before repeating the action."
    );

    let server = Server::start(&dir, &[]);
    let r = h.call(2, "mac_find", json!({"query": "again"}));
    assert_eq!(r["result"]["isError"], false, "{r}");
    assert_eq!(text(&r), r#"echo {"query":"again"}"#);
    let calls: Vec<Value> = server
        .events()
        .into_iter()
        .filter(|e| e["event"] == "call" && e["tool"] == "mac_wait_for")
        .collect();
    // The log spans both server runs: the slow call reached the first one only.
    assert_eq!(calls.len(), 1, "nothing was resent: {calls:?}");
}

#[test]
fn a_call_while_the_app_restarts_waits_for_it() {
    // Build fm-testserver first: a first build inside the helper's wait
    // (cargo under a full workspace test run) can outlast it.
    testserver();
    let dir = scratch();
    let mut h = Helper::start(&dir, &[]);
    h.send(
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "mac_find", "arguments": {"query": "late"}}}),
    );
    thread::sleep(Duration::from_millis(400));
    let _server = Server::start(&dir, &[]);
    let (r, _) = h.response(1);
    assert_eq!(text(&r), r#"echo {"query":"late"}"#);
}

#[test]
fn with_no_app_a_call_gets_app_not_running_after_the_wait() {
    let dir = scratch();
    let mut h = Helper::start(&dir, &[("FAMILIAR_MAC_START_WAIT_MS", "600")]);
    let started = Instant::now();
    let r = h.call(1, "mac_context", json!({}));
    let took = started.elapsed();
    assert_eq!(r["result"]["isError"], true);
    let t = text(&r);
    assert!(
        t.starts_with(
            "Error [app_not_running]: Familiar for Mac is not running: nothing answered on "
        ),
        "{t}"
    );
    assert!(t.contains("within 0.6 s"), "{t}");
    assert!(t.contains("\nNext step: "), "{t}");
    assert!(took >= Duration::from_millis(600), "{took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");
    // The helper is still serving.
    h.send(json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}));
    assert_eq!(h.response(2).0["result"], json!({}));
}

#[test]
fn calls_queued_behind_a_failed_start_do_not_each_wait_again() {
    let dir = scratch();
    let mut h = Helper::start(&dir, &[("FAMILIAR_MAC_START_WAIT_MS", "1000")]);
    let started = Instant::now();
    for id in 1..=4 {
        h.send(
            json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
            "name": "mac_context", "arguments": {}}}),
        );
    }
    // The answers may come in any order.
    let mut seen = Vec::new();
    while seen.len() < 4 {
        let r =
            h.rx.recv_timeout(Duration::from_secs(15))
                .expect("an answer");
        assert!(text(&r).starts_with("Error [app_not_running]"), "{r}");
        seen.push(r["id"].as_i64().unwrap());
    }
    seen.sort();
    assert_eq!(seen, vec![1, 2, 3, 4]);
    let took = started.elapsed();
    // One wait of 1 s, not four in a row.
    assert!(took < Duration::from_millis(2500), "{took:?}");
}

#[test]
fn a_disconnect_from_the_menu_is_reported_as_such_and_not_undone() {
    let dir = scratch();
    let server = Server::start(&dir, &[("FM_TESTSERVER_DISCONNECT_MS", "500")]);
    let mut h = Helper::start(&dir, &[]);
    h.send(
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "mac_wait_for", "arguments": {"timeout_s": 20}}}),
    );
    let (r, _) = h.response(1);
    assert_eq!(r["result"]["isError"], true);
    let t = text(&r);
    assert!(t.starts_with("Error [disconnected]: the user disconnected this agent from fm-testserver. The action may or may not have happened.\nNext step: "), "{t}");
    // The next call does not reconnect behind the user's back.
    let r = h.call(2, "mac_find", json!({"query": "again"}));
    assert!(text(&r).starts_with("Error [disconnected]"), "{r}");
    thread::sleep(Duration::from_millis(200));
    let hellos = server
        .events()
        .into_iter()
        .filter(|e| e["event"] == "hello")
        .count();
    assert_eq!(hellos, 1, "{:?}", server.events());
    // tools/list still answers, from the compiled table.
    assert_eq!(h.list(3).len(), fm_proto::tools::SHIPPED.len());
}

#[test]
fn the_hello_carries_env_cwd_and_the_client_initialize() {
    let dir = scratch();
    let mut h = Helper::start(
        &dir,
        &[
            ("FAMILIAR_SESSION", "fmtest-1"),
            ("FAMILIAR_SESSION_NAME", "relay tester"),
            ("FAMILIAR_MAC_TOOLS", "mac_find,mac_context"),
            ("FAMILIAR_MAC_HIDE_TOOLS", "mac_context"),
            ("UNRELATED_SECRET", "not passed on"),
        ],
    );
    // Hidden by the helper's own env while down...
    assert_eq!(h.list(1), vec!["mac_find"]);
    let server = Server::start(&dir, &[]);
    let r = h.call(2, "mac_find", json!({"query": "hi"}));
    assert_eq!(r["result"]["isError"], false, "{r}");
    // ...and by the app's filter from the hello once up.
    assert_eq!(h.list(3), vec!["mac_find"]);
    let hello = server
        .events()
        .into_iter()
        .find(|e| e["event"] == "hello")
        .expect("a hello")["hello"]
        .clone();
    assert_eq!(hello["kind"], "mcp");
    assert_eq!(hello["proto"], 1);
    assert_eq!(hello["helper_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        hello["env"],
        json!({
            "FAMILIAR_SESSION": "fmtest-1",
            "FAMILIAR_SESSION_NAME": "relay tester",
            "FAMILIAR_MAC_TOOLS": "mac_find,mac_context",
            "FAMILIAR_MAC_HIDE_TOOLS": "mac_context",
        })
    );
    let cwd = PathBuf::from(hello["cwd"].as_str().unwrap());
    assert_eq!(cwd.canonicalize().unwrap(), dir.canonicalize().unwrap());
    assert_eq!(hello["initialize"]["clientInfo"]["name"], "relay-test");
    assert_eq!(hello["initialize"]["protocolVersion"], "2025-06-18");
    // The session id came from FAMILIAR_SESSION.
    let call = server
        .events()
        .into_iter()
        .find(|e| e["event"] == "call")
        .unwrap();
    assert_eq!(call["session"], "fmtest-1");
}

#[test]
fn app_updated_from_the_app_passes_through() {
    let dir = scratch();
    let _server = Server::start(&dir, &[("FM_TESTSERVER_HELLO_ERROR", "app_updated")]);
    let mut h = Helper::start(&dir, &[]);
    let r = h.call(1, "mac_context", json!({}));
    assert_eq!(r["result"]["isError"], true);
    let t = text(&r);
    assert!(
        t.starts_with("Error [app_updated]: fm-testserver refuses this session on purpose.\nNext step: Familiar for Mac was updated; restart this MCP session"),
        "{t}"
    );
}

#[test]
fn progress_and_cancellation_go_through_the_relay() {
    let dir = scratch();
    let server = Server::start(&dir, &[]);
    let mut h = Helper::start(&dir, &[]);
    h.send(
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "mac_wait_for", "arguments": {"idle": true, "timeout_s": 0.45},
        "_meta": {"progressToken": "p1"}}}),
    );
    let (r, notes) = h.response(1);
    assert_eq!(text(&r), "waited 0.45 s");
    assert!(
        notes
            .iter()
            .filter(
                |n| n["method"] == "notifications/progress" && n["params"]["progressToken"] == "p1"
            )
            .count()
            >= 2,
        "{notes:?}"
    );

    h.send(
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
        "name": "mac_wait_for", "arguments": {"timeout_s": 20}}}),
    );
    server.wait_for("call", Some("mac_wait_for"));
    let before = Instant::now();
    h.send(
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 2}}),
    );
    server.wait_for("cancelled", Some("mac_wait_for"));
    assert!(before.elapsed() < Duration::from_secs(5));
    h.send(json!({"jsonrpc": "2.0", "id": 3, "method": "ping"}));
    let (r, notes) = h.response(3);
    assert_eq!(r["result"], json!({}));
    assert!(
        notes.iter().all(|n| n.get("id") != Some(&json!(2))),
        "{notes:?}"
    );
}

#[test]
fn a_crash_inside_the_handler_is_internal_and_the_session_goes_on() {
    let dir = scratch();
    let _server = Server::start(&dir, &[]);
    let mut h = Helper::start(&dir, &[]);
    let r = h.call(1, "mac_type", json!({"text": "panic"}));
    assert!(text(&r).starts_with("Error [internal]: "), "{r}");
    let r = h.call(2, "mac_find", json!({"query": "ok"}));
    assert_eq!(r["result"]["isError"], false);
}

fn cli(dir: &Path, extra: &[(&str, &str)], args: &[&str]) -> Output {
    helper_command(dir, extra).args(args).output().unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

#[test]
fn cli_call_status_selftest_and_quit() {
    let dir = scratch();
    let mut server = Server::start(&dir, &[("FM_TESTSERVER_FIXTURE", "1")]);

    let o = cli(
        &dir,
        &[],
        &["call", "mac_find", r#"{"query":"from the cli"}"#],
    );
    assert!(o.status.success(), "{o:?}");
    assert_eq!(stdout(&o).trim(), r#"echo {"query":"from the cli"}"#);
    let hello = server
        .events()
        .into_iter()
        .find(|e| e["event"] == "hello")
        .unwrap();
    assert_eq!(hello["hello"]["kind"], "cli");

    let o = cli(&dir, &[], &["call", "mac_find", "{}"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stdout(&o).starts_with("Error [invalid_args]: "));

    let o = cli(&dir, &[], &["status", "--json"]);
    assert!(o.status.success(), "{o:?}");
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["running"], true);
    assert_eq!(v["app"], "fm-testserver");

    let o = cli(&dir, &[], &["status"]);
    assert!(o.status.success());
    assert!(stdout(&o).starts_with("Familiar for Mac "), "{o:?}");

    let o = cli(&dir, &[], &["selftest"]);
    let out = stdout(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("ok   mac_context lists Finder"), "{out}");
    assert!(out.contains("ok   mac_read the fixture"), "{out}");

    let o = cli(&dir, &[], &["quit"]);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(stdout(&o).trim(), "Familiar for Mac quit.");
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the server did not exit");
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        server
            .events()
            .iter()
            .any(|e| e["event"] == "admin" && e["method"] == "familiar/quit")
    );
    server.kill();

    let o = cli(&dir, &[], &["status", "--json"]);
    assert_eq!(o.status.code(), Some(1));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["running"], false);
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .starts_with("Error [app_not_running]")
    );

    let o = cli(&dir, &[], &["quit"]);
    assert!(o.status.success());
    assert_eq!(stdout(&o).trim(), "Familiar for Mac is not running.");

    let o = cli(
        &dir,
        &[("FAMILIAR_MAC_START_WAIT_MS", "300")],
        &["call", "mac_context"],
    );
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).starts_with("Error [app_not_running]"));

    let o = cli(
        &dir,
        &[("FAMILIAR_MAC_START_WAIT_MS", "300")],
        &["selftest"],
    );
    assert_eq!(o.status.code(), Some(1));
    assert!(stdout(&o).starts_with("FAIL connect: Error [app_not_running]"));
}

#[test]
fn selftest_without_the_fixture_skips_the_read() {
    let dir = scratch();
    let _server = Server::start(&dir, &[]);
    let o = cli(&dir, &[], &["selftest"]);
    let out = stdout(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("skip mac_read the fixture"), "{out}");
}

#[test]
fn version_and_tools() {
    let dir = scratch();
    let o = cli(&dir, &[], &["version"]);
    assert!(stdout(&o).starts_with(&format!("familiar-mac {} ", env!("CARGO_PKG_VERSION"))));
    let o = cli(&dir, &[], &["tools", "--json"]);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(
        v["tools"].as_array().unwrap().len(),
        fm_proto::tools::SHIPPED.len()
    );
}

#[test]
fn a_browser_method_as_the_first_request_connects_to_the_app() {
    // M5: the browser extension's MCP server may start with
    // familiar/browser/window; the helper connects for it as for a call
    // instead of answering that the app is not running.
    let dir = scratch();
    let server = Server::start(&dir, &[]);
    let mut h = Helper::start(&dir, &[]);
    h.send(json!({"jsonrpc": "2.0", "id": 1, "method": "familiar/browser/window", "params": {"tab": {"tabId": 4}}}));
    let (r, _) = h.response(1);
    // The test server's stub has no browser methods: its own error came back.
    assert_eq!(r["error"]["code"], -32000, "{r}");
    server.wait_for("admin", None);
}

#[test]
fn with_no_app_a_browser_method_gets_app_not_running_as_an_rpc_error() {
    let dir = scratch();
    let mut h = Helper::start(&dir, &[("FAMILIAR_MAC_START_WAIT_MS", "300")]);
    h.send(json!({"jsonrpc": "2.0", "id": 1, "method": "familiar/browser/input", "params": {}}));
    let (r, _) = h.response(1);
    assert_eq!(r["error"]["code"], -32000, "{r}");
    let m = r["error"]["message"].as_str().unwrap();
    // The browser side maps app_not_running to mac_unavailable.
    assert!(
        m.starts_with("app_not_running: Familiar for Mac is not running"),
        "{m}"
    );
}
