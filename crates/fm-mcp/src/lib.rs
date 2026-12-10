//! The JSON-RPC and MCP server core that runs inside the app, one
//! [`serve_connection`] per socket connection (DESIGN 5.3, 20.2), plus the
//! pieces the helper shares with it: protocol version negotiation and the
//! `initialize` answer ([`negotiate`]), the tool list for a filter
//! ([`tools_list_json`]) and argument repair and validation ([`validate`]).
//!
//! No async runtime: one reader (the caller's thread), one writer thread per
//! connection fed by a channel, and one thread per `tools/call` (DESIGN 19.2).

use std::collections::BTreeMap;

use fm_proto::errors::ToolError;
use fm_proto::tools::{TOOLS, ToolCall, tool_json};
use serde_json::{Value, json};

mod batch;
mod broadcast;
pub mod negotiate;
pub mod repair;
mod serve;
pub mod stub;

pub use broadcast::Broadcaster;
pub use negotiate::{
    LATEST_PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS, initialize_result, negotiate_version,
};
pub use serve::{
    ConnHandle, DISCONNECTED_NOTICE, ServeConfig, TOOL_ERROR, output_result, serve_connection,
};

/// Which tools a session sees: `FAMILIAR_MAC_TOOLS` (only these) and
/// `FAMILIAR_MAC_HIDE_TOOLS` (not these), comma-separated, from the hello env.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolFilter {
    pub only: Option<Vec<String>>,
    pub hide: Vec<String>,
}

impl ToolFilter {
    /// Reads the two variables from a hello's env.
    pub fn from_env(env: &BTreeMap<String, String>) -> ToolFilter {
        let list = |k: &str| {
            env.get(k).map(|v| {
                v.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect::<Vec<_>>()
            })
        };
        ToolFilter {
            // An empty FAMILIAR_MAC_TOOLS means "not set", as in the browser server.
            only: list("FAMILIAR_MAC_TOOLS").filter(|v| !v.is_empty()),
            hide: list("FAMILIAR_MAC_HIDE_TOOLS").unwrap_or_default(),
        }
    }

    /// Reads the two variables from this process's environment (the helper).
    pub fn from_process_env() -> ToolFilter {
        let mut env = BTreeMap::new();
        for k in ["FAMILIAR_MAC_TOOLS", "FAMILIAR_MAC_HIDE_TOOLS"] {
            if let Ok(v) = std::env::var(k) {
                env.insert(k.to_string(), v);
            }
        }
        ToolFilter::from_env(&env)
    }

    /// True when the session lists and may call `name`. Names compare by
    /// their table name, so `desktop_type` in a list also means `mac_type`
    /// and the other way round (fm_proto::os).
    pub fn allows(&self, name: &str) -> bool {
        let canon = |n: &str| fm_proto::os::canonical_tool(n).map_or(n.to_string(), str::to_string);
        let name = canon(name);
        let listed = match &self.only {
            Some(only) => only.iter().any(|n| canon(n) == name),
            None => true,
        };
        listed && !self.hide.iter().any(|n| canon(n) == name)
    }
}

/// The `tools/list` result for a filter: `{"tools": [...]}`, in table order,
/// each with its `inputSchema` and `readOnlyHint` / `destructiveHint`.
pub fn tools_list_json(filter: &ToolFilter) -> Value {
    let tools: Vec<Value> = TOOLS
        .iter()
        .filter(|t| filter.allows(t.name))
        .map(tool_json)
        .collect();
    json!({ "tools": tools })
}

/// Repairs and validates `tools/call` arguments against the tool table
/// (see [`repair`]): the arguments a model commonly gets wrong are fixed the
/// way the browser server fixes them, then everything is checked against the
/// table and parsed into the typed struct. Failures are `invalid_args` with
/// the expected shape and the tool's example.
pub fn validate(name: &str, args: Value) -> Result<ToolCall, ToolError> {
    repair::validate(name, args)
}

/// [`validate`] under a session's tool filter: a tool the filter hides is
/// `invalid_args` whether it is called directly or as a `mac_batch` step.
pub fn validate_with(filter: &ToolFilter, name: &str, args: Value) -> Result<ToolCall, ToolError> {
    repair::validate_with(filter, name, args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_proto::tools::SHIPPED;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn names(v: &Value) -> Vec<String> {
        v["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    fn tool<'a>(v: &'a Value, name: &str) -> &'a Value {
        v["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap()
    }

    #[test]
    fn filter_reads_both_variables() {
        let f = ToolFilter::from_env(&env(&[("FAMILIAR_MAC_TOOLS", "mac_read, mac_find")]));
        assert_eq!(f.only.unwrap(), vec!["mac_read", "mac_find"]);
        let f = ToolFilter::from_env(&env(&[("FAMILIAR_MAC_TOOLS", " , ")]));
        assert_eq!(f.only, None, "an empty list means not set");
    }

    #[test]
    fn unfiltered_list_has_the_shipped_tools_with_annotations() {
        let v = tools_list_json(&ToolFilter::default());
        assert_eq!(names(&v), SHIPPED);
        for t in v["tools"].as_array().unwrap() {
            let ann = &t["annotations"];
            assert!(ann["readOnlyHint"].is_boolean(), "{t}");
            if ann["readOnlyHint"] == false {
                assert!(ann["destructiveHint"].is_boolean(), "{t}");
            }
            assert_eq!(t["inputSchema"]["type"], "object");
        }
        assert_eq!(tool(&v, "mac_read")["annotations"]["readOnlyHint"], true);
        assert_eq!(
            tool(&v, "mac_press")["annotations"]["destructiveHint"],
            true
        );
    }

    #[test]
    fn list_is_limited_by_familiar_mac_tools() {
        let f = ToolFilter::from_env(&env(&[("FAMILIAR_MAC_TOOLS", "mac_find,mac_read,nope")]));
        assert_eq!(
            names(&tools_list_json(&f)),
            vec!["mac_read", "mac_find"],
            "table order, unknown names ignored"
        );
    }

    #[test]
    fn list_hides_familiar_mac_hide_tools() {
        let f = ToolFilter::from_env(&env(&[("FAMILIAR_MAC_HIDE_TOOLS", "mac_type,mac_menu")]));
        let n = names(&tools_list_json(&f));
        assert_eq!(n.len(), fm_proto::tools::SHIPPED.len() - 2);
        assert!(!n.contains(&"mac_type".to_string()));
        assert!(!n.contains(&"mac_menu".to_string()));
    }

    #[test]
    fn hide_applies_after_limit() {
        let f = ToolFilter::from_env(&env(&[
            ("FAMILIAR_MAC_TOOLS", "mac_read,mac_find"),
            ("FAMILIAR_MAC_HIDE_TOOLS", "mac_find"),
        ]));
        assert_eq!(names(&tools_list_json(&f)), vec!["mac_read"]);
        assert!(f.allows("mac_read"));
        assert!(!f.allows("mac_find"));
        assert!(!f.allows("mac_press"));
    }
}
