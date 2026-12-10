//! serve_connection over a real socket pair with the stub handler: framing,
//! negotiation, tools/list filtering, validation, the byte cap, progress,
//! cancellation, panics, admin methods and list_changed.

use std::collections::BTreeMap;
use std::io::{BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use fm_mcp::stub::StubHandler;
use fm_mcp::{Broadcaster, ServeConfig, serve_connection};
use fm_proto::handler::{ClientInfo, ToolHandler};
use fm_proto::ids::SessionId;
use fm_proto::wire::{Hello, HelloKind, MAX_LINE, PROTO, read_line, write_line};
use serde_json::{Value, json};

struct Peer {
    w: UnixStream,
    r: BufReader<UnixStream>,
    handler: Arc<StubHandler>,
    server: Option<thread::JoinHandle<std::io::Result<()>>>,
    broadcaster: Broadcaster,
}

struct Opts {
    kind: HelloKind,
    env: Vec<(&'static str, &'static str)>,
    interval: Duration,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            kind: HelloKind::Mcp,
            env: vec![],
            interval: Duration::from_millis(100),
        }
    }
}

fn start(opts: Opts) -> Peer {
    let (server_end, client_end) = UnixStream::pair().unwrap();
    let handler = Arc::new(StubHandler::new());
    let env: BTreeMap<String, String> = opts
        .env
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let hello = Hello {
        proto: PROTO,
        kind: opts.kind,
        helper_version: "0.1.0".into(),
        initialize: json!({}),
        env,
        cwd: "/".into(),
    };
    let broadcaster = Broadcaster::new();
    let config = ServeConfig {
        progress_interval: opts.interval,
        broadcaster: broadcaster.clone(),
        ..ServeConfig::default()
    };
    let h: Arc<dyn ToolHandler> = handler.clone();
    let client = Arc::new(ClientInfo::named("serve test", opts.kind));
    let session = SessionId::new("s-test").unwrap();
    let server =
        thread::spawn(move || serve_connection(server_end, hello, session, client, h, config));
    client_end
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    Peer {
        w: client_end.try_clone().unwrap(),
        r: BufReader::new(client_end),
        handler,
        server: Some(server),
        broadcaster,
    }
}

impl Peer {
    fn send(&mut self, v: Value) {
        write_line(&mut self.w, &v.to_string()).unwrap();
    }

    fn recv(&mut self) -> Value {
        let line = read_line(&mut self.r)
            .expect("a line before the timeout")
            .expect("not end of stream");
        serde_json::from_str(&line).unwrap()
    }

    /// Reads until the response with `id`, returning it and the notifications seen first.
    fn response(&mut self, id: i64) -> (Value, Vec<Value>) {
        let mut notes = Vec::new();
        loop {
            let v = self.recv();
            if v.get("id") == Some(&json!(id)) {
                return (v, notes);
            }
            assert!(v.get("method").is_some(), "unexpected message {v}");
            notes.push(v);
        }
    }

    fn call(&mut self, id: i64, name: &str, args: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}}));
        self.response(id).0
    }

    fn ping(&mut self, id: i64) {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": "ping"}));
        let (r, _) = self.response(id);
        assert_eq!(r["result"], json!({}));
    }

    fn close(mut self) -> Arc<StubHandler> {
        self.w.shutdown(std::net::Shutdown::Both).unwrap();
        self.server.take().unwrap().join().unwrap().unwrap();
        self.handler.clone()
    }
}

fn text(result: &Value) -> &str {
    result["result"]["content"][0]["text"].as_str().unwrap()
}

#[test]
fn newline_framing_two_messages_in_one_write() {
    let mut p = start(Opts::default());
    let both = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n";
    p.w.write_all(both.as_bytes()).unwrap();
    assert_eq!(p.recv()["id"], 1);
    assert_eq!(p.recv()["id"], 2);
    // Blank lines are ignored; a line that is not JSON gets a parse error.
    p.w.write_all(b"\n\nnot json\n").unwrap();
    let e = p.recv();
    assert_eq!(e["id"], Value::Null);
    assert_eq!(e["error"]["code"], -32700);
    p.ping(3);
    p.close();
}

#[test]
fn an_oversized_line_is_refused_and_the_connection_goes_on() {
    let mut p = start(Opts::default());
    let mut w = p.w.try_clone().unwrap();
    let writer = thread::spawn(move || {
        let mut big = vec![b' '; MAX_LINE + 10];
        big.push(b'\n');
        w.write_all(&big).unwrap();
    });
    let e = p.recv();
    writer.join().unwrap();
    assert_eq!(e["error"]["code"], -32700);
    assert!(
        e["error"]["message"]
            .as_str()
            .unwrap()
            .contains("line longer than"),
        "{e}"
    );
    p.ping(1);
    p.close();
}

#[test]
fn initialize_negotiates_through_the_connection() {
    let mut p = start(Opts::default());
    for (i, (asked, answered)) in [
        ("2025-11-25", "2025-11-25"),
        ("2025-06-18", "2025-06-18"),
        ("2025-03-26", "2025-03-26"),
        ("2024-11-05", "2024-11-05"),
        ("2024-10-07", "2024-10-07"),
        ("2030-01-01", "2025-11-25"),
    ]
    .into_iter()
    .enumerate()
    {
        let id = i as i64 + 1;
        p.send(json!({"jsonrpc": "2.0", "id": id, "method": "initialize", "params": {"protocolVersion": asked, "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}}));
        let (r, _) = p.response(id);
        assert_eq!(r["result"]["protocolVersion"], answered, "asked {asked}");
        assert_eq!(r["result"]["serverInfo"]["name"], "familiar-mac");
    }
    p.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    p.ping(99);
    p.close();
}

#[test]
fn tools_list_follows_the_hello_env() {
    let mut p = start(Opts {
        env: vec![
            (
                "FAMILIAR_MAC_TOOLS",
                "mac_context,mac_read,mac_find,mac_press",
            ),
            ("FAMILIAR_MAC_HIDE_TOOLS", "mac_press"),
        ],
        ..Opts::default()
    });
    p.send(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    let (r, _) = p.response(1);
    let names: Vec<&str> = r["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["mac_context", "mac_read", "mac_find"]);
    // A hidden tool cannot be called either.
    let r = p.call(2, "mac_press", json!({"ref": "m1"}));
    assert_eq!(r["result"]["isError"], true);
    assert!(
        text(&r).starts_with("Error [invalid_args]: mac_press is not available in this session.")
    );
    assert!(!p.handler.saw("call", Some("mac_press")));
    p.close();
}

#[test]
fn a_hidden_tool_cannot_run_as_a_batch_step() {
    let mut p = start(Opts {
        env: vec![("FAMILIAR_MAC_HIDE_TOOLS", "mac_type,mac_set_value")],
        ..Opts::default()
    });
    let r = p.call(
        1,
        "mac_batch",
        json!({"actions": [
            {"name": "mac_read", "input": {"app": "TextEdit"}},
            {"name": "mac_type", "input": {"text": "hi"}},
        ]}),
    );
    assert_eq!(r["result"]["isError"], true);
    assert!(
        text(&r).starts_with(
            "Error [invalid_args]: step 2 (mac_type): mac_type is not available in this session."
        ),
        "{}",
        text(&r)
    );
    assert!(!p.handler.saw("call", Some("mac_batch")));
    // A batch of tools the session has still runs.
    let r = p.call(
        2,
        "mac_batch",
        json!({"actions": [{"name": "mac_read", "input": {"app": "TextEdit"}}]}),
    );
    assert_eq!(r["result"]["isError"], false, "{}", text(&r));
    assert!(p.handler.saw("call", Some("mac_batch")));
    p.close();
}

#[test]
fn unfiltered_list_has_the_shipped_tools() {
    let mut p = start(Opts::default());
    p.send(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    let (r, _) = p.response(1);
    assert_eq!(
        r["result"]["tools"].as_array().unwrap().len(),
        fm_proto::tools::SHIPPED.len()
    );
    p.close();
}

#[test]
fn an_invalid_call_is_an_invalid_args_result_with_an_example() {
    let mut p = start(Opts::default());
    let r = p.call(1, "mac_find", json!({"limit": "lots"}));
    assert_eq!(r["result"]["isError"], true);
    let t = text(&r);
    assert!(t.starts_with("Error [invalid_args]: mac_find: "), "{t}");
    assert!(t.contains("query is required"), "{t}");
    assert!(
        t.contains("\nExample: {\"query\":\"save button\",\"app\":\"TextEdit\"}"),
        "{t}"
    );
    assert!(
        !p.handler.saw("call", Some("mac_find")),
        "the handler never saw it"
    );
    p.close();
}

#[test]
fn repaired_arguments_reach_the_handler() {
    let mut p = start(Opts::default());
    let r = p.call(
        1,
        "mac_find",
        json!({"query": "save", "limit": "3", "app": "TextEdit.app"}),
    );
    assert_eq!(r["result"]["isError"], false);
    assert_eq!(
        text(&r),
        r#"echo {"app":"TextEdit","limit":3,"query":"save"}"#
    );
    p.close();
}

#[test]
fn a_100_kib_result_is_capped_under_18_kib() {
    let mut p = start(Opts::default());
    let r = p.call(1, "mac_read", json!({}));
    let t = text(&r);
    assert!(t.len() < 18 * 1024, "{} bytes", t.len());
    assert!(t.contains("[Cut at "), "has the continuation note");
    p.close();
}

#[test]
fn images_come_back_as_image_blocks() {
    let mut p = start(Opts::default());
    let r = p.call(1, "mac_open", json!({"app": "TextEdit"}));
    let content = r["result"]["content"].as_array().unwrap();
    assert_eq!(content[0]["type"], "text");
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mimeType"], "image/png");
    p.close();
}

#[test]
fn a_slow_call_with_a_token_gets_progress_at_the_interval() {
    let mut p = start(Opts {
        interval: Duration::from_millis(100),
        ..Opts::default()
    });
    let started = Instant::now();
    p.send(
        json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {
        "name": "mac_wait_for", "arguments": {"idle": true, "timeout_s": 0.55},
        "_meta": {"progressToken": "tok-7"}}}),
    );
    let (r, notes) = p.response(7);
    let took = started.elapsed();
    assert_eq!(text(&r), "waited 0.55 s");
    let progress: Vec<&Value> = notes
        .iter()
        .filter(|n| n["method"] == "notifications/progress")
        .collect();
    // 0.55 s at 100 ms: five ticks, give or take scheduling.
    assert!(
        (3..=6).contains(&progress.len()),
        "{} progress notifications in {took:?}",
        progress.len()
    );
    let mut last = 0.0;
    for n in &progress {
        assert_eq!(n["params"]["progressToken"], "tok-7");
        let v = n["params"]["progress"].as_f64().unwrap();
        assert!(v > last, "increasing");
        last = v;
    }
    // Nothing after the result.
    p.ping(8);
    p.close();
}

#[test]
fn a_numeric_token_and_handler_progress_are_passed_on() {
    let mut p = start(Opts {
        interval: Duration::from_secs(60),
        ..Opts::default()
    });
    p.send(
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "mac_wait_for", "arguments": {"text": "progress", "timeout_s": 0.35},
        "_meta": {"progressToken": 42}}}),
    );
    let (_, notes) = p.response(1);
    assert!(notes.len() >= 2, "{notes:?}");
    assert_eq!(notes[0]["params"]["progressToken"], 42);
    assert_eq!(notes[0]["params"]["message"], "stub step");
    p.close();
}

#[test]
fn a_slow_call_without_a_token_gets_no_progress() {
    let mut p = start(Opts {
        interval: Duration::from_millis(50),
        ..Opts::default()
    });
    p.send(
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "mac_wait_for", "arguments": {"idle": true, "timeout_s": 0.4}}}),
    );
    let (r, notes) = p.response(1);
    assert_eq!(r["result"]["isError"], false);
    assert!(notes.is_empty(), "{notes:?}");
    p.close();
}

#[test]
fn cancellation_reaches_the_handler_and_no_result_is_sent() {
    let mut p = start(Opts::default());
    p.send(
        json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {
        "name": "mac_wait_for", "arguments": {"timeout_s": 20}}}),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !p.handler.saw("call", Some("mac_wait_for")) {
        assert!(Instant::now() < deadline, "call never started");
        thread::sleep(Duration::from_millis(5));
    }
    p.send(json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 5, "reason": "test"}}));
    while !p.handler.saw("cancelled", Some("mac_wait_for")) {
        assert!(
            Instant::now() < deadline,
            "cancel never reached the handler"
        );
        thread::sleep(Duration::from_millis(5));
    }
    thread::sleep(Duration::from_millis(50));
    // The next message is the ping's answer, not a result for id 5.
    p.send(json!({"jsonrpc": "2.0", "id": 6, "method": "ping"}));
    let next = p.recv();
    assert_eq!(next["id"], 6, "{next}");
    p.close();
}

#[test]
fn a_panic_in_the_handler_is_an_internal_error_and_the_connection_goes_on() {
    let mut p = start(Opts::default());
    let r = p.call(1, "mac_type", json!({"text": "panic"}));
    assert_eq!(r["result"]["isError"], true);
    let t = text(&r);
    assert!(
        t.starts_with(
            "Error [internal]: the call failed inside Familiar for Mac (panic: crash on demand)."
        ),
        "{t}"
    );
    p.ping(2);
    let r = p.call(3, "mac_find", json!({"query": "still here"}));
    assert_eq!(r["result"]["isError"], false);
    p.close();
}

#[test]
fn admin_methods_only_for_cli_sessions() {
    let mut p = start(Opts::default());
    p.send(json!({"jsonrpc": "2.0", "id": 1, "method": "familiar/status"}));
    let (r, _) = p.response(1);
    assert_eq!(r["error"]["code"], -32601);
    assert!(!p.handler.saw("admin", None));
    p.close();

    let mut p = start(Opts {
        kind: HelloKind::Cli,
        ..Opts::default()
    });
    p.send(json!({"jsonrpc": "2.0", "id": 1, "method": "familiar/status"}));
    let (r, _) = p.response(1);
    assert_eq!(r["result"]["app"], "fm-testserver");
    assert_eq!(r["result"]["session"], "s-test");
    p.send(json!({"jsonrpc": "2.0", "id": 2, "method": "familiar/fail"}));
    let (r, _) = p.response(2);
    assert_eq!(r["error"]["code"], fm_mcp::TOOL_ERROR);
    assert_eq!(r["error"]["data"]["code"], "internal");
    assert!(
        r["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("Error [internal]: the stub failed on purpose.")
    );
    p.close();
}

#[test]
fn unknown_methods_and_bad_params() {
    let mut p = start(Opts::default());
    p.send(json!({"jsonrpc": "2.0", "id": 1, "method": "resources/list"}));
    assert_eq!(p.response(1).0["error"]["code"], -32601);
    p.send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {}}));
    assert_eq!(p.response(2).0["error"]["code"], -32602);
    p.send(json!({"jsonrpc": "2.0", "id": "x", "result": {}}));
    p.ping(3);
    p.close();
}

#[test]
fn list_changed_is_broadcast() {
    let mut p = start(Opts::default());
    p.ping(1);
    assert_eq!(p.broadcaster.tools_list_changed(), 1);
    let n = p.recv();
    assert_eq!(n["method"], "notifications/tools/list_changed");
    let b = p.broadcaster.clone();
    p.close();
    assert_eq!(b.connections(), 0, "unregistered when the connection ends");
}

#[test]
fn closing_cancels_running_calls_and_reports_the_session() {
    let mut p = start(Opts::default());
    p.send(
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "mac_wait_for", "arguments": {"timeout_s": 20}}}),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !p.handler.saw("call", Some("mac_wait_for")) {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    let h = p.close();
    while !h.saw("cancelled", Some("mac_wait_for")) {
        assert!(Instant::now() < deadline, "running call was not cancelled");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(h.saw("closed", None));
}

#[test]
fn the_two_browser_methods_reach_the_handler_from_mcp_sessions() {
    // M5: the browser extension's MCP server calls these through an mcp
    // session; every other familiar/* method stays for the command line.
    let mut p = start(Opts::default());
    for (id, m) in [
        (1, "familiar/browser/window"),
        (2, "familiar/browser/input"),
    ] {
        p.send(json!({"jsonrpc": "2.0", "id": id, "method": m, "params": {"tab": {"tabId": 4}}}));
        let (r, _) = p.response(id);
        // The stub has no such admin method: it answers with a tool error,
        // which proves the call got past the cli-only gate.
        assert_eq!(r["error"]["code"], fm_mcp::TOOL_ERROR, "{m}: {r}");
        assert!(p.handler.saw("admin", None));
    }
    p.send(json!({"jsonrpc": "2.0", "id": 3, "method": "familiar/browser/other"}));
    assert_eq!(p.response(3).0["error"]["code"], -32601);
    p.send(json!({"jsonrpc": "2.0", "id": 4, "method": "familiar/quit"}));
    assert_eq!(p.response(4).0["error"]["code"], -32601);
    p.close();
}
