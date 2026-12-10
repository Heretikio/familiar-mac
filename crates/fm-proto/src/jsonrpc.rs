//! JSON-RPC 2.0 messages as MCP uses them: one message per line, no batches.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;

/// A request id: number or string.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Hash)]
#[serde(untagged)]
pub enum Id {
    Num(i64),
    Str(String),
}

impl std::fmt::Display for Id {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Id::Num(n) => write!(f, "{n}"),
            Id::Str(s) => write!(f, "{s:?}"),
        }
    }
}

fn v2() -> String {
    "2.0".to_string()
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Request {
    #[serde(default = "v2")]
    pub jsonrpc: String,
    pub id: Id,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Notification {
    #[serde(default = "v2")]
    pub jsonrpc: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        RpcError {
            code,
            message: message.into(),
            data: None,
        }
    }
}

/// A response. `id` is `None` (serialized as null) only for errors about a
/// message whose id could not be read.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Response {
    #[serde(default = "v2")]
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    pub fn ok(id: Id, result: Value) -> Self {
        Response {
            jsonrpc: v2(),
            id: Some(id),
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Option<Id>, error: RpcError) -> Self {
        Response {
            jsonrpc: v2(),
            id,
            result: None,
            error: Some(error),
        }
    }
}

impl Request {
    pub fn new(id: Id, method: impl Into<String>, params: Option<Value>) -> Self {
        Request {
            jsonrpc: v2(),
            id,
            method: method.into(),
            params,
        }
    }
}

impl Notification {
    pub fn new(method: impl Into<String>, params: Option<Value>) -> Self {
        Notification {
            jsonrpc: v2(),
            method: method.into(),
            params,
        }
    }
}

/// One parsed line.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Request(Request),
    Notification(Notification),
    Response(Response),
}

impl Message {
    /// Compact JSON without a newline.
    pub fn to_line(&self) -> String {
        let r = match self {
            Message::Request(m) => serde_json::to_string(m),
            Message::Notification(m) => serde_json::to_string(m),
            Message::Response(m) => serde_json::to_string(m),
        };
        r.expect("messages always serialize")
    }
}

/// Parses one line into a message. On failure the error is ready to send back
/// in a response with the id from [`ParseFailure::id`] (null when unknown).
pub fn parse(line: &str) -> Result<Message, ParseFailure> {
    let value: Value = serde_json::from_str(line).map_err(|e| ParseFailure {
        id: None,
        error: RpcError::new(PARSE_ERROR, format!("parse error: {e}")),
    })?;
    let Value::Object(obj) = value else {
        return Err(invalid(
            None,
            "expected one JSON-RPC object (batches are not supported)",
        ));
    };
    let id = read_id(&obj);
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(invalid(id, "jsonrpc must be \"2.0\""));
    }
    let value = Value::Object(obj);
    let has = |k: &str| value.get(k).is_some();
    if has("method") {
        if value.get("id").is_some_and(|v| !v.is_null()) {
            serde_json::from_value(value)
                .map(Message::Request)
                .map_err(|e| invalid(id, &format!("invalid request: {e}")))
        } else {
            serde_json::from_value(value)
                .map(Message::Notification)
                .map_err(|e| invalid(None, &format!("invalid notification: {e}")))
        }
    } else if has("result") || has("error") {
        serde_json::from_value(value)
            .map(Message::Response)
            .map_err(|e| invalid(id, &format!("invalid response: {e}")))
    } else {
        Err(invalid(id, "not a request, notification or response"))
    }
}

/// Why a line could not be parsed, with the id to answer to if one was readable.
#[derive(Debug, Clone, PartialEq)]
pub struct ParseFailure {
    pub id: Option<Id>,
    pub error: RpcError,
}

impl ParseFailure {
    /// The error response to send back.
    pub fn response(&self) -> Response {
        Response::err(self.id.clone(), self.error.clone())
    }
}

fn read_id(obj: &Map<String, Value>) -> Option<Id> {
    obj.get("id")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
}

fn invalid(id: Option<Id>, msg: &str) -> ParseFailure {
    ParseFailure {
        id,
        error: RpcError::new(INVALID_REQUEST, msg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_each_kind() {
        match parse(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#).unwrap() {
            Message::Request(r) => {
                assert_eq!(r.id, Id::Num(1));
                assert_eq!(r.method, "tools/list");
                assert_eq!(r.params, None);
            }
            m => panic!("{m:?}"),
        }
        match parse(
            r#"{"jsonrpc":"2.0","id":"a","method":"tools/call","params":{"name":"mac_context"}}"#,
        )
        .unwrap()
        {
            Message::Request(r) => {
                assert_eq!(r.id, Id::Str("a".into()));
                assert_eq!(r.params, Some(json!({"name":"mac_context"})));
            }
            m => panic!("{m:?}"),
        }
        assert!(matches!(
            parse(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).unwrap(),
            Message::Notification(_)
        ));
        assert!(matches!(
            parse(r#"{"jsonrpc":"2.0","id":3,"result":{}}"#).unwrap(),
            Message::Response(_)
        ));
        match parse(r#"{"jsonrpc":"2.0","id":4,"error":{"code":-32601,"message":"no"}}"#).unwrap() {
            Message::Response(r) => assert_eq!(r.error.unwrap().code, METHOD_NOT_FOUND),
            m => panic!("{m:?}"),
        }
    }

    #[test]
    fn errors_carry_the_right_codes_and_ids() {
        let e = parse("{not json").unwrap_err();
        assert_eq!(e.error.code, PARSE_ERROR);
        assert_eq!(e.id, None);
        let e = parse(r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#).unwrap_err();
        assert_eq!(e.error.code, INVALID_REQUEST);
        let e = parse(r#"{"jsonrpc":"1.0","id":9,"method":"ping"}"#).unwrap_err();
        assert_eq!(e.id, Some(Id::Num(9)));
        let e = parse(r#"{"jsonrpc":"2.0","id":5}"#).unwrap_err();
        assert_eq!(e.error.code, INVALID_REQUEST);
        assert_eq!(
            e.response().id,
            Some(Id::Num(5)),
            "answers to the id it could read"
        );
    }

    #[test]
    fn responses_serialize_compactly() {
        let ok = Message::Response(Response::ok(Id::Num(1), json!({"tools": []})));
        assert_eq!(
            ok.to_line(),
            r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#
        );
        let err = Message::Response(Response::err(None, RpcError::new(PARSE_ERROR, "bad")));
        assert_eq!(
            err.to_line(),
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"bad"}}"#
        );
        let n = Message::Notification(Notification::new("notifications/tools/list_changed", None));
        assert_eq!(
            n.to_line(),
            r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#
        );
    }
}
