//! Reading what the helper and the app print: stub messages, the
//! `familiar/status` grant, refs in tool results, and error codes. Pure, so
//! it is unit-tested.

use serde_json::Value;

/// The crate a stub message names: `stub: fm-engine is not built yet`.
pub fn stub_crate(text: &str) -> Option<String> {
    let i = text.find("stub: ")?;
    let rest = &text[i + "stub: ".len()..];
    let end = rest.find(" is not built yet")?;
    let name = rest[..end].trim();
    (!name.is_empty() && !name.contains(char::is_whitespace)).then(|| name.to_string())
}

/// The app's own Accessibility grant as `familiar/status` reports it. The
/// M1 contract does not pin the field name yet, so the usual spellings are
/// accepted: `grants.accessibility`, `accessibility`, `ax_trusted`,
/// `grants.ax`, as a boolean or as a string such as `"granted"`.
pub fn accessibility_grant(status: &Value) -> Option<bool> {
    let candidates = [
        status.pointer("/grants/accessibility"),
        status.pointer("/grants/ax"),
        status.pointer("/grants/ax_trusted"),
        status.get("accessibility"),
        status.get("ax_trusted"),
        status.pointer("/result/grants/accessibility"),
    ];
    for c in candidates.into_iter().flatten() {
        match c {
            Value::Bool(b) => return Some(*b),
            Value::String(s) => {
                let s = s.to_ascii_lowercase();
                if ["granted", "true", "yes", "on"].contains(&s.as_str()) {
                    return Some(true);
                }
                if ["missing", "denied", "false", "no", "off", "not granted"].contains(&s.as_str())
                {
                    return Some(false);
                }
            }
            Value::Object(o) => {
                if let Some(Value::Bool(b)) = o.get("granted") {
                    return Some(*b);
                }
            }
            _ => {}
        }
    }
    None
}

/// The error code of a rendered tool error: `Error [stale_ref]: ...`.
pub fn error_code(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix("Error [")?;
    let end = rest.find(']')?;
    Some(&rest[..end])
}

/// The first element ref (`m13`) on a line containing every word of `needle`
/// (case-insensitive).
pub fn find_ref(text: &str, needle: &str) -> Option<String> {
    let words: Vec<String> = needle
        .split_whitespace()
        .map(|w| w.to_lowercase())
        .collect();
    for line in text.lines() {
        let lower = line.to_lowercase();
        if words.iter().all(|w| lower.contains(w.as_str()))
            && let Some(r) = first_ref(line)
        {
            return Some(r);
        }
    }
    None
}

/// The window ref (`w4821`) on the first line that contains `title`.
pub fn window_ref(text: &str, title: &str) -> Option<String> {
    text.lines().filter(|l| l.contains(title)).find_map(|l| {
        l.split(|c: char| !c.is_ascii_alphanumeric())
            .find(|w| {
                w.len() > 1 && w.starts_with('w') && w[1..].chars().all(|c| c.is_ascii_digit())
            })
            .map(String::from)
    })
}

/// Whether `tools/list` has `tool`, and, when `param` is given, that
/// parameter in its input schema.
pub fn listed(tools: &[Value], tool: &str, param: Option<&str>) -> bool {
    tools
        .iter()
        .find(|t| t.get("name").and_then(Value::as_str) == Some(tool))
        .is_some_and(|t| {
            param.is_none_or(|p| t.pointer(&format!("/inputSchema/properties/{p}")).is_some())
        })
}

/// The first `[m<n>]` in a line.
pub fn first_ref(line: &str) -> Option<String> {
    let mut rest = line;
    while let Some(i) = rest.find("[m") {
        let after = &rest[i + 2..];
        let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() && after[digits.len()..].starts_with(']') {
            return Some(format!("m{digits}"));
        }
        rest = after;
    }
    None
}

/// The text of an MCP `tools/call` result and whether it is an error.
pub fn tool_text(result: &Value) -> (String, bool) {
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = result
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    (text, is_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stub_messages_name_their_crate() {
        assert_eq!(
            stub_crate("Error [internal]: stub: fm-engine is not built yet\nNext step: x")
                .as_deref(),
            Some("fm-engine")
        );
        assert_eq!(
            stub_crate("familiar-mac status: Error [internal]: stub: fm-helper is not built yet")
                .as_deref(),
            Some("fm-helper")
        );
        assert_eq!(stub_crate("all good"), None);
        assert_eq!(stub_crate("stub: is not built yet"), None);
    }

    #[test]
    fn grants_in_several_spellings() {
        assert_eq!(
            accessibility_grant(&json!({"grants": {"accessibility": false}})),
            Some(false)
        );
        assert_eq!(
            accessibility_grant(&json!({"grants": {"accessibility": "granted"}})),
            Some(true)
        );
        assert_eq!(
            accessibility_grant(&json!({"accessibility": true})),
            Some(true)
        );
        assert_eq!(
            accessibility_grant(&json!({"ax_trusted": false})),
            Some(false)
        );
        assert_eq!(
            accessibility_grant(&json!({"grants": {"accessibility": {"granted": true}}})),
            Some(true)
        );
        assert_eq!(
            accessibility_grant(&json!({"grants": {"accessibility": "missing"}})),
            Some(false)
        );
        assert_eq!(accessibility_grant(&json!({"version": "0.1.0"})), None);
    }

    #[test]
    fn refs_and_codes() {
        let find = "Found 2 element(s) matching \"save\":\n[m13] button \"Save\" in sheet \"Save As\" at (612, 401)\n[m14] button \"Cancel\" at (1, 2)";
        assert_eq!(find_ref(find, "button save").as_deref(), Some("m13"));
        assert_eq!(find_ref(find, "cancel").as_deref(), Some("m14"));
        assert_eq!(find_ref(find, "nothing"), None);
        assert_eq!(first_ref(" text area [m7] focused").as_deref(), Some("m7"));
        assert_eq!(first_ref("[mx] [m] [m12x] [m3]").as_deref(), Some("m3"));
        assert_eq!(
            error_code("Error [stale_ref]: m13 no longer..."),
            Some("stale_ref")
        );
        assert_eq!(error_code("Pressed button"), None);
    }

    #[test]
    fn tool_results() {
        let r = json!({"content": [{"type": "text", "text": "a"}, {"type": "image", "data": "x"}, {"type": "text", "text": "b"}], "isError": true});
        assert_eq!(tool_text(&r), ("a\nb".to_string(), true));
        assert_eq!(tool_text(&json!({})), (String::new(), false));
    }

    #[test]
    fn window_refs_and_listed_tools() {
        let ctx = "Familiar Fixture pid:9 tree=full\n  w9100 \"Fixture Form\" 480x640\n  w9200 \"Fixture List\" 520x640";
        assert_eq!(window_ref(ctx, "Fixture List").as_deref(), Some("w9200"));
        assert_eq!(window_ref(ctx, "Fixture Web"), None);
        let tools = vec![serde_json::json!({
            "name": "mac_read",
            "inputSchema": {"properties": {"app": {}, "offset": {}}}
        })];
        assert!(listed(&tools, "mac_read", None));
        assert!(listed(&tools, "mac_read", Some("offset")));
        assert!(!listed(&tools, "mac_read", Some("limit")));
        assert!(!listed(&tools, "mac_key", None));
    }
}
