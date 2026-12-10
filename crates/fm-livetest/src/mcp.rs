//! A small MCP client over the helper's stdio (`familiar-mac mcp`): one
//! long-lived session, so refs from one call stay valid for the next.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub struct Session {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    next_id: u64,
    /// Notifications received so far (method names).
    pub notifications: Vec<String>,
    stderr: std::sync::Arc<std::sync::Mutex<String>>,
}

impl Session {
    /// Starts `<helper> mcp` with the given environment.
    pub fn start(helper: &std::path::Path, env: &[(&str, String)]) -> Result<Session, String> {
        let mut cmd = Command::new(helper);
        cmd.arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", helper.display()))?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(v) = serde_json::from_str::<Value>(&line)
                    && tx.send(v).is_err()
                {
                    break;
                }
            }
        });
        let err = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let err2 = err.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                let mut e = err2.lock().unwrap_or_else(|p| p.into_inner());
                e.push_str(&line);
                e.push('\n');
            }
        });
        Ok(Session {
            child,
            stdin,
            rx,
            next_id: 1,
            notifications: Vec::new(),
            stderr: err,
        })
    }

    /// What the helper wrote on stderr so far.
    pub fn stderr(&self) -> String {
        self.stderr
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn send(&mut self, v: &Value) -> Result<(), String> {
        let mut line = v.to_string();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("the helper closed its input: {e}"))
    }

    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    /// Sends a request and waits for its response: `Ok(result)` or
    /// `Err(message)` for a JSON-RPC error, a timeout or a closed helper.
    pub fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(v) => {
                    if v.get("id").and_then(Value::as_u64) == Some(id) {
                        if let Some(e) = v.get("error") {
                            return Err(format!("JSON-RPC error: {e}"));
                        }
                        return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                    }
                    if let Some(m) = v.get("method").and_then(Value::as_str) {
                        self.notifications.push(m.to_string());
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!(
                        "no answer to {method} within {} s",
                        timeout.as_secs()
                    ));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!(
                        "the helper exited during {method}: {}",
                        self.stderr().trim()
                    ));
                }
            }
        }
    }

    /// Reads notifications that arrive within `d`.
    pub fn drain(&mut self, d: Duration) {
        let deadline = Instant::now() + d;
        while let Ok(v) = self
            .rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            if let Some(m) = v.get("method").and_then(Value::as_str) {
                self.notifications.push(m.to_string());
            }
        }
    }

    /// `initialize` then `notifications/initialized`.
    pub fn initialize(&mut self) -> Result<Value, String> {
        let r = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "fm-livetest", "version": env!("CARGO_PKG_VERSION")}
            }),
            Duration::from_secs(15),
        )?;
        self.notify("notifications/initialized", json!({}))?;
        Ok(r)
    }

    /// `tools/call`, returning the text and whether it is an error.
    pub fn call(
        &mut self,
        tool: &str,
        args: Value,
        timeout: Duration,
    ) -> Result<(String, bool), String> {
        let r = self.request(
            "tools/call",
            json!({"name": tool, "arguments": args}),
            timeout,
        )?;
        Ok(crate::parse::tool_text(&r))
    }

    pub fn tool_names(&mut self) -> Result<Vec<String>, String> {
        Ok(self
            .tools()?
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str).map(String::from))
            .collect())
    }

    /// The `tools/list` entries (name, description, inputSchema, annotations).
    pub fn tools(&mut self) -> Result<Vec<Value>, String> {
        let r = self.request("tools/list", json!({}), Duration::from_secs(15))?;
        Ok(r.get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
