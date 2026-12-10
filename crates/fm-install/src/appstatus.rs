//! What the running app says about itself (`familiar/status`, through the
//! installed helper's `status --json`). Grants always come from here: this
//! process never checks a grant itself, because from a terminal it would get
//! the terminal's grants (DESIGN 3.2 rule 1).

use std::path::Path;

use fm_proto::ui::{GrantsState, ResponsibilityState};
use serde_json::Value;

use crate::ctx::Ctx;
use crate::sys::Cmd;

/// The parts of `familiar/status` setup and doctor read. Fields the app does
/// not send stay `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppStatus {
    pub version: Option<String>,
    pub commit: Option<String>,
    pub variant: Option<String>,
    pub grants: Option<GrantsState>,
    pub responsibility: Option<ResponsibilityState>,
    pub launch_state: Option<String>,
    /// The browser bridge as the app sees it (M5), when it reports it.
    pub bridge: Option<Value>,
    /// The app could not register the stop key (another app holds it),
    /// when it reports it.
    pub stop_key_unavailable: Option<bool>,
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

/// Parses `status --json` output: the status object itself, or a JSON-RPC
/// response carrying it in `result`.
pub fn parse(text: &str) -> Result<AppStatus, String> {
    let v: Value =
        serde_json::from_str(text.trim()).map_err(|e| format!("status is not JSON ({e})"))?;
    let v = match v.get("result") {
        Some(r) if r.is_object() => r.clone(),
        _ => v,
    };
    if !v.is_object() {
        return Err("status is not a JSON object".into());
    }
    Ok(AppStatus {
        version: s(&v, "version"),
        commit: s(&v, "commit"),
        variant: s(&v, "variant"),
        grants: v
            .get("grants")
            .and_then(|g| serde_json::from_value(g.clone()).ok()),
        responsibility: v
            .get("responsibility")
            .and_then(|r| serde_json::from_value(r.clone()).ok()),
        launch_state: s(&v, "launch_state"),
        bridge: v.get("bridge").filter(|b| b.is_object()).cloned(),
        stop_key_unavailable: v.get("stop_key_unavailable").and_then(Value::as_bool),
    })
}

/// Asks the running app through `helper status --json`.
pub fn query(ctx: &Ctx, helper: &Path) -> Result<AppStatus, String> {
    if !ctx.fs.exists(helper) {
        return Err(format!("{} does not exist", helper.display()));
    }
    let out = ctx.run(Cmd::new(helper.to_string_lossy()).args(["status", "--json"]));
    if !out.ok() {
        return Err(out.first_error_line());
    }
    parse(&out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_status_object_and_an_envelope() {
        let body = r#"{"version":"0.1.0","commit":"abc1234","variant":"prod",
            "grants":{"accessibility":true,"screen_recording":false},
            "responsibility":{"ok":true,"method":"responsibility","pid":812,"responsible_pid":812},
            "sessions":[],"socket":"/x/mac.sock","launch_state":"ok"}"#;
        let a = parse(body).unwrap();
        assert_eq!(a.version.as_deref(), Some("0.1.0"));
        assert!(a.grants.unwrap().accessibility);
        assert_eq!(a.responsibility.as_ref().unwrap().method, "responsibility");
        let b = parse(&format!(r#"{{"jsonrpc":"2.0","id":1,"result":{body}}}"#)).unwrap();
        assert_eq!(a, b);
        assert!(parse("nope").is_err());
        assert_eq!(a.stop_key_unavailable, None);
        let partial = parse(r#"{"version":"0.1.0"}"#).unwrap();
        assert_eq!(partial.grants, None);
        let held = parse(r#"{"stop_key_unavailable":true}"#).unwrap();
        assert_eq!(held.stop_key_unavailable, Some(true));
    }
}
