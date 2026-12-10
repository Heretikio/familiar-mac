//! Messages between the onboarding page and the app (DESIGN 19.6). The page
//! posts [`UiToApp`] through `window.webkit.messageHandlers.familiar`; the app
//! answers with [`AppToUi`] through `familiarReceive(<json>)`. The page never
//! decides anything itself.

use serde::{Deserialize, Serialize};

/// A permission the onboarding page shows.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    Accessibility,
    ScreenRecording,
}

/// Page to app.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiToApp {
    /// The page loaded and wants the current state.
    Ready,
    /// "Grant..." was clicked (honoured only after the person check, DESIGN 11.5).
    Grant { grant: Grant },
    /// Open the System Settings pane for a grant (fixed allowlist on the native side).
    OpenPane { grant: Grant },
    /// Run the Test row (read Finder's menu bar).
    RunTest,
    /// Relaunch Familiar for Mac (after a Screen Recording grant).
    Restart,
}

/// What the app shows about each grant, from silent checks only.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GrantsState {
    pub accessibility: bool,
    pub screen_recording: bool,
}

/// The startup responsibility check (DESIGN 3.2).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ResponsibilityState {
    pub ok: bool,
    /// `responsibility` or `ppid`.
    pub method: String,
    pub pid: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responsible_pid: Option<i32>,
}

/// The Test row's result.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct TestResult {
    pub ok: bool,
    pub detail: String,
}

/// App to page.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AppToUi {
    State {
        grants: GrantsState,
        responsibility: ResponsibilityState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        test: Option<TestResult>,
        /// Screen Recording was granted but reads false until a restart.
        #[serde(default)]
        restart_needed: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_messages_parse() {
        let cases = [
            (r#"{"type":"ready"}"#, UiToApp::Ready),
            (
                r#"{"type":"grant","grant":"accessibility"}"#,
                UiToApp::Grant {
                    grant: Grant::Accessibility,
                },
            ),
            (
                r#"{"type":"open_pane","grant":"screen_recording"}"#,
                UiToApp::OpenPane {
                    grant: Grant::ScreenRecording,
                },
            ),
            (r#"{"type":"run_test"}"#, UiToApp::RunTest),
            (r#"{"type":"restart"}"#, UiToApp::Restart),
        ];
        for (json, msg) in cases {
            assert_eq!(serde_json::from_str::<UiToApp>(json).unwrap(), msg);
            assert_eq!(serde_json::to_string(&msg).unwrap(), json);
        }
        assert!(serde_json::from_str::<UiToApp>(r#"{"type":"approve"}"#).is_err());
    }

    #[test]
    fn state_round_trips() {
        let s = AppToUi::State {
            grants: GrantsState {
                accessibility: true,
                screen_recording: false,
            },
            responsibility: ResponsibilityState {
                ok: true,
                method: "responsibility".into(),
                pid: 812,
                responsible_pid: Some(812),
            },
            test: Some(TestResult {
                ok: true,
                detail: "Finder menu bar: Finder, File, Edit".into(),
            }),
            restart_needed: false,
        };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.starts_with(
            r#"{"type":"state","grants":{"accessibility":true,"screen_recording":false}"#
        ));
        assert_eq!(serde_json::from_str::<AppToUi>(&json).unwrap(), s);
    }
}
