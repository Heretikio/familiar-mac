//! A one-shot CLI session with the app (hello kind `cli`), for `call`,
//! `status`, `quit` and `selftest`.

use std::io;
use std::time::Duration;

use fm_proto::errors::ToolError;
use fm_proto::jsonrpc::{self, Id, Message, Request, RpcError};
use fm_proto::wire::{HelloAck, HelloKind, read_line, write_line};
use serde_json::{Value, json};

use crate::link::{self, LinkError, Target};
use crate::mcp::app_restarted;

pub struct CliSession {
    pub target: Target,
    pub ack: HelloAck,
    conn: link::Connected,
    next_id: i64,
}

/// Why a request got no result.
#[derive(Debug)]
pub enum RequestError {
    /// The app answered with a JSON-RPC error.
    Rpc(RpcError),
    /// The connection dropped before the answer.
    Dropped,
}

impl RequestError {
    /// One message for the terminal.
    pub fn render(&self) -> String {
        match self {
            RequestError::Rpc(e) => e.message.clone(),
            RequestError::Dropped => app_restarted().render(),
        }
    }
}

impl CliSession {
    /// Opens a session; with `start`, starts the app when nothing answers
    /// and waits for it (like a call from an agent).
    pub fn open(start: bool) -> Result<CliSession, Box<(Target, LinkError)>> {
        let target = Target::from_process();
        let hello = link::hello(
            HelloKind::Cli,
            json!({"clientInfo": {"name": "familiar-mac-cli", "version": fm_proto::VERSION}}),
        );
        match link::connect(&target, &hello, start) {
            Ok(conn) => Ok(CliSession {
                ack: conn.ack.clone(),
                target,
                conn,
                next_id: 0,
            }),
            Err(e) => Err(Box::new((target, e))),
        }
    }

    /// Sends one request and waits for its answer, skipping notifications.
    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, RequestError> {
        self.next_id += 1;
        let id = Id::Num(self.next_id);
        let req = Message::Request(Request::new(id.clone(), method, Some(params)));
        write_line(&mut self.conn.writer, &req.to_line()).map_err(|_| RequestError::Dropped)?;
        loop {
            let line = match read_line(&mut self.conn.reader) {
                Ok(Some(l)) => l,
                Ok(None) | Err(_) => return Err(RequestError::Dropped),
            };
            if let Ok(Message::Response(r)) = jsonrpc::parse(&line)
                && r.id.as_ref() == Some(&id)
            {
                return match (r.result, r.error) {
                    (_, Some(e)) => Err(RequestError::Rpc(e)),
                    (Some(v), None) => Ok(v),
                    (None, None) => Ok(Value::Null),
                };
            }
        }
    }

    /// Waits up to `limit` for the app to close this connection.
    pub fn wait_for_close(&mut self, limit: Duration) -> bool {
        if self
            .conn
            .reader
            .get_ref()
            .set_read_timeout(Some(limit))
            .is_err()
        {
            return false;
        }
        loop {
            match read_line(&mut self.conn.reader) {
                Ok(Some(_)) => continue,
                Ok(None) => return true,
                Err(e) if e.kind() == io::ErrorKind::InvalidData => continue,
                Err(e) => {
                    return !matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    );
                }
            }
        }
    }
}

/// The text of a link error for the terminal.
pub fn link_error_text(target: &Target, e: &LinkError, waited: bool) -> String {
    e.to_tool_error(target, waited).render()
}

/// The text blocks of a `tools/call` result, joined; images are named.
pub fn result_text(result: &Value) -> String {
    let mut parts = Vec::new();
    for block in result["content"].as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => parts.push(block["text"].as_str().unwrap_or("").to_string()),
            Some("image") => parts.push(format!(
                "[image {}, {} bytes of base64]",
                block["mimeType"].as_str().unwrap_or("?"),
                block["data"].as_str().map_or(0, str::len)
            )),
            Some(other) => parts.push(format!("[{other} block]")),
            None => {}
        }
    }
    parts.join("\n")
}

/// Calls one tool and returns (text, is_error).
pub fn call_tool(s: &mut CliSession, name: &str, args: Value) -> (String, bool) {
    match s.request("tools/call", json!({"name": name, "arguments": args})) {
        Ok(r) => (result_text(&r), r["isError"] == true),
        Err(e) => (e.render(), true),
    }
}

/// A ToolError for a CLI failure that is not the app's.
pub fn usage_error(message: &str) -> ToolError {
    ToolError::new(fm_proto::errors::ErrorCode::InvalidArgs, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_text_joins_blocks() {
        let r = json!({"content": [
            {"type": "text", "text": "a"},
            {"type": "image", "mimeType": "image/png", "data": "AAAA"}
        ], "isError": false});
        assert_eq!(result_text(&r), "a\n[image image/png, 4 bytes of base64]");
    }
}
