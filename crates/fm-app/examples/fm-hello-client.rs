//! A small client for the app's bundle checks (crates/fm-app/scripts/bundle-checks.sh).
//! The script signs a copy with the dev helper's identifier, so the signed
//! dev app admits it like the real helper.
//!
//!   fm-hello-client hello  <socket> [session]   prints the hello answer
//!   fm-hello-client call   <socket> <method>    a CLI session: one admin request
//!
//! Exit codes: 0 answered, 1 refused or wrong answer, 2 no answer.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use fm_proto::wire::{Frame, Hello, HelloKind, PROTO};

fn hello(kind: HelloKind, session: Option<&str>) -> String {
    let mut env = BTreeMap::new();
    if let Some(s) = session {
        env.insert("FAMILIAR_SESSION".to_string(), s.to_string());
    }
    let mut line = Frame::Hello(Hello {
        proto: PROTO,
        kind,
        helper_version: fm_proto::VERSION.to_string(),
        initialize: serde_json::json!({"clientInfo": {"name": "fm-hello-client", "version": "0"}}),
        env,
        cwd: std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
    })
    .to_line();
    line.push('\n');
    line
}

fn connect(sock: &str) -> Result<(UnixStream, BufReader<UnixStream>), String> {
    let s = UnixStream::connect(sock).map_err(|e| format!("connect {sock}: {e}"))?;
    s.set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|e| e.to_string())?;
    let r = BufReader::new(s.try_clone().map_err(|e| e.to_string())?);
    Ok((s, r))
}

fn read_line(r: &mut BufReader<UnixStream>) -> Option<String> {
    let mut l = String::new();
    match r.read_line(&mut l) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(l.trim_end().to_string()),
    }
}

fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (cmd, sock) = match (args.first(), args.get(1)) {
        (Some(c), Some(s)) => (c.as_str(), s.as_str()),
        _ => {
            eprintln!("usage: fm-hello-client hello <socket> [session] | call <socket> <method>");
            return 64;
        }
    };
    let kind = if cmd == "call" {
        HelloKind::Cli
    } else {
        HelloKind::Mcp
    };
    let (mut s, mut r) = match connect(sock) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let session = if cmd == "hello" {
        args.get(2).map(String::as_str)
    } else {
        None
    };
    if let Err(e) = s.write_all(hello(kind, session).as_bytes()) {
        eprintln!("write hello: {e}");
        return 2;
    }
    let Some(answer) = read_line(&mut r) else {
        println!("no-answer");
        return 2;
    };
    println!("{answer}");
    match Frame::parse(&answer) {
        Ok(Frame::HelloAck(_)) => {}
        _ => return 1,
    }
    if cmd == "hello" {
        return 0;
    }
    let method = args.get(2).map(String::as_str).unwrap_or("familiar/status");
    let req = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": {}});
    if s.write_all(format!("{req}\n").as_bytes()).is_err() {
        println!("no-response");
        return 2;
    }
    match read_line(&mut r) {
        Some(l) => {
            println!("{l}");
            0
        }
        None => {
            println!("no-response");
            2
        }
    }
}

fn main() {
    std::process::exit(run());
}
