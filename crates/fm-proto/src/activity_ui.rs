//! Messages between the Activity page and the app (DESIGN 12, 13, 19.6;
//! DECISIONS provisional "M3 and M4 build packages" item 8). The page is
//! read-only: it asks for a session and a filter, and for Reveal in Finder
//! and Copy as text; the app reads the audit and sends what to show, with
//! every typed text already reduced to its length (fm_proto::audit_view).

use serde::{Deserialize, Serialize};

use crate::audit_view::Outcome;

/// Page to app.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActivityToApp {
    /// The page loaded and wants the current state.
    Ready,
    /// Show this session.
    Select { session: String },
    /// Show only actions on this app and with this outcome (`None`: all).
    Filter {
        #[serde(default)]
        app: Option<String>,
        #[serde(default)]
        outcome: Option<Outcome>,
    },
    /// Reveal the session's folder in Finder.
    Reveal { session: String },
    /// Copy the session (as filtered) as text.
    Copy { session: String },
}

/// One session in the list.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    pub id: String,
    pub client: String,
    /// `2026-12-07 21:14` in the Mac's time zone.
    pub started: String,
    /// Still open (no end recorded).
    pub open: bool,
    pub actions: usize,
    /// Apps touched, most actions first.
    pub apps: Vec<String>,
    pub refusals: usize,
    pub errors: usize,
}

/// One action in the selected session.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ActionRow {
    pub seq: u64,
    /// `21:14:03` in the Mac's time zone.
    pub time: String,
    pub app: String,
    pub tool: String,
    /// The agent's summary, else the element; typed text masked.
    pub what: String,
    /// `typed 6 chars`, `password field (input not recorded)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed: Option<String>,
    pub outcome: Outcome,
    /// `verified`, `refused (refused_app)`.
    pub outcome_label: String,
    /// `asked: allowed once`, `take-over`, `activation brought forward`.
    pub flags: Vec<String>,
    /// The indented detail lines of `familiar-mac audit show`.
    pub details: Vec<String>,
}

/// The selected session.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct SessionDetail {
    pub id: String,
    /// The header lines of `familiar-mac audit show`.
    pub header: Vec<String>,
    /// Every app in the session (for the app filter).
    pub apps: Vec<String>,
    /// Matching actions, newest first, at most [`ACTION_ROWS`].
    pub rows: Vec<ActionRow>,
    /// How many actions match the filter (may exceed `rows.len()`).
    pub matching: usize,
    pub total: usize,
}

/// Most action rows sent to the page at once.
pub const ACTION_ROWS: usize = 500;
/// Most sessions listed.
pub const SESSION_ROWS: usize = 200;

/// App to page.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AppToActivity {
    State {
        /// The audit folder (shown, and what Reveal opens).
        root: String,
        sessions: Vec<SessionRow>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected: Option<SessionDetail>,
        #[serde(default)]
        filter_app: Option<String>,
        #[serde(default)]
        filter_outcome: Option<Outcome>,
        /// A one-line note (copied, could not read, ...).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_messages_parse() {
        let cases = [
            (r#"{"type":"ready"}"#, ActivityToApp::Ready),
            (
                r#"{"type":"select","session":"s7f3a"}"#,
                ActivityToApp::Select {
                    session: "s7f3a".into(),
                },
            ),
            (
                r#"{"type":"filter","app":"TextEdit","outcome":"no_change"}"#,
                ActivityToApp::Filter {
                    app: Some("TextEdit".into()),
                    outcome: Some(Outcome::NoChange),
                },
            ),
            (
                r#"{"type":"reveal","session":"s7f3a"}"#,
                ActivityToApp::Reveal {
                    session: "s7f3a".into(),
                },
            ),
            (
                r#"{"type":"copy","session":"s7f3a"}"#,
                ActivityToApp::Copy {
                    session: "s7f3a".into(),
                },
            ),
        ];
        for (json, msg) in cases {
            assert_eq!(serde_json::from_str::<ActivityToApp>(json).unwrap(), msg);
            assert_eq!(serde_json::to_string(&msg).unwrap(), json);
        }
        assert_eq!(
            serde_json::from_str::<ActivityToApp>(r#"{"type":"filter"}"#).unwrap(),
            ActivityToApp::Filter {
                app: None,
                outcome: None
            }
        );
        for bad in [
            r#"{"type":"delete","session":"s7f3a"}"#,
            r#"{"type":"filter","outcome":"great"}"#,
            r#"{"type":"select"}"#,
        ] {
            assert!(serde_json::from_str::<ActivityToApp>(bad).is_err(), "{bad}");
        }
    }
}
