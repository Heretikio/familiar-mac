//! Audit records (DESIGN 12): one folder per agent session under
//! `~/.config/familiar/audits/<session>/`, holding `mac-session.json`
//! ([`SessionMeta`]) and `mac-actions.jsonl` (one [`AuditRecord`] per call).

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::errors::ErrorCode;
use crate::results::VerdictCode;

/// File names inside a session's audit folder.
pub const SESSION_FILE: &str = "mac-session.json";
pub const ACTIONS_FILE: &str = "mac-actions.jsonl";

/// The element an action touched.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct AuditElement {
    #[serde(rename = "ref")]
    pub element_ref: String,
    pub role: String,
    #[serde(default)]
    pub name: String,
}

/// The app, window and element a call targeted.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct AuditTarget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    pub pid: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<AuditElement>,
}

/// How the policy decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Decision {
    Auto,
    AskedAllowedOnce,
    AskedAllowedApp,
    Denied,
    Refused,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Decision::Auto => "auto",
            Decision::AskedAllowedOnce => "asked:allowed_once",
            Decision::AskedAllowedApp => "asked:allowed_app",
            Decision::Denied => "denied",
            Decision::Refused => "refused",
        }
    }

    pub fn parse(s: &str) -> Option<Decision> {
        [
            Decision::Auto,
            Decision::AskedAllowedOnce,
            Decision::AskedAllowedApp,
            Decision::Denied,
            Decision::Refused,
        ]
        .into_iter()
        .find(|d| d.as_str() == s)
    }
}

impl Serialize for Decision {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Decision {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Decision::parse(&s)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown decision {s:?}")))
    }
}

/// Background or take-over.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Background,
    Takeover,
}

/// What a step that needed its app in front did about it (DECISIONS 25).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ActivationOutcome {
    /// The app was brought forward for the step.
    BroughtForward,
    /// Not done: the user was using the mouse or keyboard.
    UserActive,
    /// Not done: the activation setting is `never`.
    Off,
    /// Tried, but macOS did not bring the app forward.
    Refused,
    /// Not done: the app in front is refused or secure input is on (the
    /// user may be typing a password).
    Guarded,
    /// The app came to the front by itself during an action; focus was
    /// given back when the rules allowed (DESIGN 8.1).
    SelfActivated,
}

/// The `activation` part of an audit line: a step that needed its app in
/// front, and what happened to focus.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct AuditActivation {
    pub outcome: ActivationOutcome,
    /// The app the step needed in front.
    pub app: String,
    /// The app that was in front before, when there was one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
    /// Focus went back to `previous` after the step.
    #[serde(default)]
    pub returned: bool,
    /// Milliseconds since the user's last real input, when it was read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_ms: Option<u64>,
}

/// The `screenshot` part of an audit line (DESIGN 12): the image's size
/// and hash, never the image itself (DECISIONS provisional "M3 and M4 build
/// packages" item 9).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct AuditShot {
    /// Size of the encoded image in bytes.
    pub bytes: u64,
    /// SHA-256 of the encoded image, lowercase hex.
    pub sha256: String,
}

/// One line of `mac-actions.jsonl`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct AuditRecord {
    /// RFC 3339 UTC with milliseconds.
    pub t: String,
    pub seq: u64,
    pub tool: String,
    /// Arguments after redaction.
    pub args: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<AuditTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    pub decision: Decision,
    pub mode: Mode,
    /// `ok` or `error:<code>`.
    pub result: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<VerdictCode>,
    #[serde(default)]
    pub changes: Vec<String>,
    pub ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Set when the step needed its app in front (DECISIONS 25).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation: Option<AuditActivation>,
    /// Set when the call returned a screenshot (M3): size and hash only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<AuditShot>,
}

/// The `result` field: `ok`, or `error:<code>`.
pub fn result_field(error: Option<ErrorCode>) -> String {
    match error {
        None => "ok".to_string(),
        Some(c) => format!("error:{c}"),
    }
}

/// One step of the process chain behind a helper.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ChainStep {
    pub pid: i32,
    pub path: String,
    /// Signing identifier, when the binary is signed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
}

/// `mac-session.json`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct SessionMeta {
    pub session: String,
    /// "Claude Code in ~/git/foo, via Herdr".
    pub client_name: String,
    pub process_chain: Vec<ChainStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub started: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<String>,
    pub app_version: String,
    pub approval_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_browser_session: Option<String>,
}

/// `2026-12-07T21:14:03.412Z` for a point in time.
pub fn rfc3339_utc(t: SystemTime) -> String {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = d.as_secs() as i64;
    let ms = d.subsec_millis();
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, day) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{day:02}T{:02}:{:02}:{:02}.{ms:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// The current time in RFC 3339 UTC.
pub fn now_rfc3339() -> String {
    rfc3339_utc(SystemTime::now())
}

/// Year, month, day for a count of days since 1970-01-01 (proleptic Gregorian).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn timestamps() {
        assert_eq!(rfc3339_utc(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        // 2026-12-07T21:14:03.412Z
        let t = UNIX_EPOCH + Duration::from_millis(1_796_678_043_412);
        assert_eq!(rfc3339_utc(t), "2026-12-07T21:14:03.412Z");
        // Leap day.
        let t = UNIX_EPOCH + Duration::from_secs(951_782_400);
        assert_eq!(rfc3339_utc(t), "2000-02-29T00:00:00.000Z");
        assert_eq!(now_rfc3339().len(), 24);
    }

    #[test]
    fn record_matches_the_design_line() {
        let design = r#"{"t":"2026-12-07T21:14:03.412Z","seq":12,"tool":"mac_set_value","args":{"ref":"m10","value":"Letter"},"target":{"bundle_id":"com.apple.TextEdit","pid":812,"window":"w4821","title":"Untitled 2","element":{"ref":"m10","role":"text field","name":"Save As:"}},"route":"ax-set-value","decision":"auto","mode":"background","result":"ok","verdict":"verified","changes":["value now \"Letter\""],"ms":84,"summary":"Names the file Letter"}"#;
        let r: AuditRecord = serde_json::from_str(design).unwrap();
        assert_eq!(r.decision, Decision::Auto);
        assert_eq!(r.verdict, Some(VerdictCode::Verified));
        assert_eq!(
            r.target
                .as_ref()
                .unwrap()
                .element
                .as_ref()
                .unwrap()
                .element_ref,
            "m10"
        );
        assert_eq!(serde_json::to_string(&r).unwrap(), design);
    }

    #[test]
    fn decisions_and_results() {
        for s in [
            "auto",
            "asked:allowed_once",
            "asked:allowed_app",
            "denied",
            "refused",
        ] {
            let d = Decision::parse(s).unwrap();
            assert_eq!(serde_json::to_string(&d).unwrap(), format!("\"{s}\""));
        }
        assert_eq!(result_field(None), "ok");
        assert_eq!(
            result_field(Some(ErrorCode::RefusedApp)),
            "error:refused_app"
        );
        assert_eq!(
            serde_json::to_string(&Mode::Takeover).unwrap(),
            "\"takeover\""
        );
    }

    #[test]
    fn session_meta_round_trips() {
        let m = SessionMeta {
            session: "s7f3a".into(),
            client_name: "Claude Code in ~/git/foo, via Herdr".into(),
            process_chain: vec![ChainStep {
                pid: 900,
                path: "/usr/local/bin/claude".into(),
                identifier: Some("com.anthropic.claude-code".into()),
            }],
            cwd: Some("/Users/u/git/foo".into()),
            started: "2026-12-07T21:14:03.412Z".into(),
            ended: None,
            app_version: "0.1.0".into(),
            approval_mode: "automatic".into(),
            linked_browser_session: None,
        };
        let s = serde_json::to_string(&m).unwrap();
        assert_eq!(serde_json::from_str::<SessionMeta>(&s).unwrap(), m);
    }
}
