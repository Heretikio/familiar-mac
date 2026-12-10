//! Protocol version negotiation and the `initialize` answer (DESIGN 5.3).
//!
//! The supported versions are exactly the ones the two clients we test
//! against send: the official MCP TypeScript SDK 1.32.2 (its supported list)
//! and pi-mcp 1.8.0 (a subset of the SDK's). A client asking for one of them
//! gets it back; any other request gets the newest one, which is what the
//! MCP lifecycle rules ask of a server. pi speaks the 2026-07-28 revision only
//! through `server/discover` after `initialize` fails, so answering
//! `initialize` covers it.

use serde_json::{Value, json};

/// The newest version both clients speak.
pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";

/// Every version we answer with, newest first.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &[
    LATEST_PROTOCOL_VERSION,
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
    "2024-10-07",
];

/// The version to answer a client that asked for `requested`.
pub fn negotiate_version(requested: Option<&str>) -> &'static str {
    requested
        .and_then(|r| SUPPORTED_PROTOCOL_VERSIONS.iter().find(|v| **v == r))
        .copied()
        .unwrap_or(LATEST_PROTOCOL_VERSION)
}

/// The `initialize` result for a client's `initialize` params: the
/// negotiated version, server name and version, the tools capability (with
/// `listChanged`) and the server instructions.
pub fn initialize_result(params: &Value) -> Value {
    let requested = params.get("protocolVersion").and_then(Value::as_str);
    json!({
        "protocolVersion": negotiate_version(requested),
        "capabilities": { "tools": { "listChanged": true } },
        "serverInfo": {
            "name": fm_proto::tools::SERVER_NAME,
            "version": fm_proto::VERSION,
        },
        "instructions": fm_proto::tools::instructions(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pinned_version_is_answered_with_itself() {
        // Official SDK 1.32.2 SUPPORTED_PROTOCOL_VERSIONS.
        for v in [
            "2025-11-25",
            "2025-06-18",
            "2025-03-26",
            "2024-11-05",
            "2024-10-07",
        ] {
            assert_eq!(negotiate_version(Some(v)), v);
            let r = initialize_result(&json!({ "protocolVersion": v }));
            assert_eq!(r["protocolVersion"], v);
        }
        // pi-mcp 1.8.0 SUPPORTED_PROTOCOL_VERSIONS: a subset.
        for v in ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"] {
            assert!(SUPPORTED_PROTOCOL_VERSIONS.contains(&v));
        }
    }

    #[test]
    fn an_unknown_version_gets_the_newest() {
        assert_eq!(
            negotiate_version(Some("2026-07-28")),
            LATEST_PROTOCOL_VERSION
        );
        assert_eq!(
            negotiate_version(Some("1999-01-01")),
            LATEST_PROTOCOL_VERSION
        );
        assert_eq!(negotiate_version(None), LATEST_PROTOCOL_VERSION);
        let r = initialize_result(&json!({}));
        assert_eq!(r["protocolVersion"], LATEST_PROTOCOL_VERSION);
    }

    #[test]
    fn result_names_the_server_and_carries_the_instructions() {
        let r = initialize_result(&json!({ "protocolVersion": "2025-06-18" }));
        assert_eq!(r["serverInfo"]["name"], "familiar-mac");
        assert_eq!(r["serverInfo"]["version"], fm_proto::VERSION);
        assert_eq!(r["capabilities"]["tools"]["listChanged"], true);
        assert!(
            r["instructions"]
                .as_str()
                .unwrap()
                .starts_with("Familiar for Mac operates Mac apps")
        );
    }
}
