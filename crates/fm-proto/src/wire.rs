//! Helper to app framing (DESIGN 4.2): newline-delimited JSON. The helper's
//! first line is a [`Hello`]; the app answers with a [`HelloAck`] or a
//! [`HelloError`]; after the ack every line is an unchanged MCP JSON-RPC message.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::errors::ErrorCode;

/// Version of the hello handshake.
pub const PROTO: u32 = 1;

/// Longest accepted line, in bytes, excluding the newline.
pub const MAX_LINE: usize = 16 * 1024 * 1024;

/// Which kind of session the helper opens.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum HelloKind {
    /// `familiar-mac mcp`: a stdio MCP session for an agent.
    Mcp,
    /// `familiar-mac <cmd>`: a one-shot CLI session (may call `familiar/*` admin methods).
    Cli,
}

/// First line from the helper.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Hello {
    pub proto: u32,
    pub kind: HelloKind,
    pub helper_version: String,
    /// The MCP client's `initialize` params, passed on every (re)connect.
    pub initialize: Value,
    /// Selected environment of the helper (FAMILIAR_SESSION, FAMILIAR_SESSION_NAME,
    /// FAMILIAR_MAC_TOOLS, FAMILIAR_MAC_HIDE_TOOLS).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub cwd: String,
}

/// The app's answer when it admits the session.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct HelloAck {
    pub proto: u32,
    pub app_version: String,
    pub session: String,
}

/// The app's answer when it refuses the session (launch_error, app_updated, ...).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct HelloError {
    pub code: ErrorCode,
    pub message: String,
}

/// Any handshake line, tagged by `type`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Frame {
    Hello(Hello),
    HelloAck(HelloAck),
    HelloError(HelloError),
}

impl Frame {
    /// Parses one handshake line.
    pub fn parse(line: &str) -> Result<Frame, serde_json::Error> {
        serde_json::from_str(line)
    }

    /// One line of JSON without the trailing newline.
    pub fn to_line(&self) -> String {
        serde_json::to_string(self).expect("frames always serialize")
    }
}

/// Reads one line, without its newline, refusing lines over `max` bytes.
///
/// Returns `Ok(None)` at end of stream. A final line without a newline is
/// returned as a line. Invalid UTF-8 and oversized lines are `InvalidData`
/// errors; after an oversized line the rest of that line is discarded, so the
/// stream stays usable.
pub fn read_line_capped<R: BufRead>(r: &mut R, max: usize) -> io::Result<Option<String>> {
    let mut buf: Vec<u8> = Vec::new();
    let mut too_long = false;
    loop {
        let chunk = match r.fill_buf() {
            Ok(c) => c,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if chunk.is_empty() {
            if too_long {
                return Err(oversized(max));
            }
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        let (take, done) = match chunk.iter().position(|b| *b == b'\n') {
            Some(i) => (i, true),
            None => (chunk.len(), false),
        };
        if !too_long {
            if buf.len() + take > max {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&chunk[..take]);
            }
        }
        let consumed = if done { take + 1 } else { take };
        r.consume(consumed);
        if done {
            if too_long {
                return Err(oversized(max));
            }
            break;
        }
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "line is not valid UTF-8"))
}

/// Reads one line with the standard cap of [`MAX_LINE`].
pub fn read_line<R: BufRead>(r: &mut R) -> io::Result<Option<String>> {
    read_line_capped(r, MAX_LINE)
}

fn oversized(max: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("line longer than {max} bytes"),
    )
}

/// Writes `line` plus a newline and flushes. The line must not contain a newline.
pub fn write_line<W: Write>(w: &mut W, line: &str) -> io::Result<()> {
    if line.contains('\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a frame line cannot contain a newline",
        ));
    }
    if line.len() > MAX_LINE {
        return Err(oversized(MAX_LINE));
    }
    let mut out = Vec::with_capacity(line.len() + 1);
    out.extend_from_slice(line.as_bytes());
    out.push(b'\n');
    w.write_all(&out)?;
    w.flush()
}

/// Serializes `value` as one compact JSON line and writes it.
pub fn write_json<W: Write, T: Serialize>(w: &mut W, value: &T) -> io::Result<()> {
    let line = serde_json::to_string(value).map_err(io::Error::other)?;
    write_line(w, &line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    fn sample_hello() -> Hello {
        let mut env = BTreeMap::new();
        env.insert("FAMILIAR_SESSION".to_string(), "s7f3a".to_string());
        env.insert("FAMILIAR_SESSION_NAME".to_string(), "letter".to_string());
        Hello {
            proto: PROTO,
            kind: HelloKind::Mcp,
            helper_version: "0.1.0".into(),
            initialize: serde_json::json!({"protocolVersion": "2025-06-18"}),
            env,
            cwd: "/Users/u/git/foo".into(),
        }
    }

    #[test]
    fn hello_matches_design_json_and_round_trips() {
        let f = Frame::Hello(sample_hello());
        let line = f.to_line();
        assert_eq!(
            line,
            r#"{"type":"hello","proto":1,"kind":"mcp","helper_version":"0.1.0","initialize":{"protocolVersion":"2025-06-18"},"env":{"FAMILIAR_SESSION":"s7f3a","FAMILIAR_SESSION_NAME":"letter"},"cwd":"/Users/u/git/foo"}"#
        );
        assert_eq!(Frame::parse(&line).unwrap(), f);
        let cli = r#"{"type":"hello","proto":1,"kind":"cli","helper_version":"0.1.0","initialize":{},"env":{},"cwd":"/"}"#;
        match Frame::parse(cli).unwrap() {
            Frame::Hello(h) => assert_eq!(h.kind, HelloKind::Cli),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn hello_ack_matches_design_json_and_round_trips() {
        let design = r#"{"type":"hello_ack","proto":1,"app_version":"0.1.0","session":"s7f3a"}"#;
        let f = Frame::parse(design).unwrap();
        assert_eq!(
            f,
            Frame::HelloAck(HelloAck {
                proto: 1,
                app_version: "0.1.0".into(),
                session: "s7f3a".into()
            })
        );
        assert_eq!(f.to_line(), design);
    }

    #[test]
    fn hello_error_round_trips() {
        let line = r#"{"type":"hello_error","code":"launch_error","message":"Familiar for Mac was started the wrong way."}"#;
        let f = Frame::parse(line).unwrap();
        match &f {
            Frame::HelloError(e) => assert_eq!(e.code, ErrorCode::LaunchError),
            other => panic!("{other:?}"),
        }
        assert_eq!(f.to_line(), line);
    }

    #[test]
    fn lines_round_trip_through_the_framer() {
        let mut out = Vec::new();
        write_json(&mut out, &Frame::Hello(sample_hello())).unwrap();
        write_line(&mut out, r#"{"jsonrpc":"2.0","method":"ping","id":1}"#).unwrap();
        let mut r = BufReader::new(&out[..]);
        let first = read_line(&mut r).unwrap().unwrap();
        assert!(matches!(Frame::parse(&first).unwrap(), Frame::Hello(_)));
        assert_eq!(
            read_line(&mut r).unwrap().unwrap(),
            r#"{"jsonrpc":"2.0","method":"ping","id":1}"#
        );
        assert_eq!(read_line(&mut r).unwrap(), None);
    }

    #[test]
    fn oversized_line_is_refused_and_the_stream_recovers() {
        let mut data = vec![b'x'; 100];
        data.push(b'\n');
        data.extend_from_slice(b"ok\n");
        // Small buffer so the long line arrives in several chunks.
        let mut r = BufReader::with_capacity(7, &data[..]);
        let err = read_line_capped(&mut r, 50).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(read_line_capped(&mut r, 50).unwrap().unwrap(), "ok");
    }

    #[test]
    fn line_at_the_cap_is_accepted_and_crlf_is_trimmed() {
        let mut data = vec![b'y'; 50];
        data.extend_from_slice(b"\nab\r\n");
        let mut r = BufReader::new(&data[..]);
        assert_eq!(read_line_capped(&mut r, 50).unwrap().unwrap().len(), 50);
        assert_eq!(read_line_capped(&mut r, 50).unwrap().unwrap(), "ab");
    }

    #[test]
    fn writer_refuses_embedded_newlines() {
        let mut out = Vec::new();
        assert!(write_line(&mut out, "a\nb").is_err());
        assert!(out.is_empty());
    }
}
