//! The error catalogue (DESIGN 6.4). Every code has one fixed next step, and
//! every error reaches the agent in the same two-line form:
//!
//! ```text
//! Error [stale_ref]: m13 no longer matches an element: its window closed.
//! Next step: call mac_read or mac_find again for fresh refs.
//! ```
//!
//! Specifics that belong to one error (the exact retry call, candidate refs,
//! matching apps, the expected shape) go in [`ToolError::details`], rendered
//! after the next step.

use std::fmt;

use serde::{Deserialize, Serialize};

macro_rules! codes {
    ($($variant:ident => $name:literal, $next:literal;)*) => {
        /// Every error code an agent can see.
        #[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[serde(rename_all = "snake_case")]
        pub enum ErrorCode { $($variant,)* }

        impl ErrorCode {
            /// All codes, in catalogue order.
            pub const ALL: &'static [ErrorCode] = &[$(ErrorCode::$variant,)*];

            /// The code as it appears in `Error [code]`.
            pub fn as_str(self) -> &'static str {
                match self { $(ErrorCode::$variant => $name,)* }
            }

            /// The fixed next step given to the agent.
            pub fn next_step(self) -> &'static str {
                match self { $(ErrorCode::$variant => $next,)* }
            }

            /// Parses a code name.
            pub fn parse(s: &str) -> Option<ErrorCode> {
                match s { $($name => Some(ErrorCode::$variant),)* _ => None }
            }
        }
    };
}

codes! {
    PermissionMissing => "permission_missing",
        "ask the user to open Familiar for Mac from the menu bar and grant the permission named above. Tree tools work without Screen Recording.";
    LaunchError => "launch_error",
        "Familiar for Mac was started the wrong way; ask the user to quit it from the menu bar and run `familiar-mac doctor`.";
    AppNotRunning => "app_not_running",
        "Familiar for Mac is not running and did not start; ask the user to open it or run `familiar-mac doctor`, then call again.";
    AppRestarted => "app_restarted",
        "read the window again before repeating the action.";
    AppUpdated => "app_updated",
        "Familiar for Mac was updated; restart this MCP session to use the new version.";
    AppNotFound => "app_not_found",
        "check the exact name: mac_context lists the running apps, and mac_open starts one that is not running (by name, bundle id or path to the .app).";
    AmbiguousApp => "ambiguous_app",
        "name one of the matching apps below by bundle id or pid:N, or call mac_context.";
    WindowNotFound => "window_not_found",
        "call mac_context for the current windows.";
    RefusedApp => "refused_app",
        "do not work around it; only the user can change the always-refused list.";
    RefusedField => "refused_field",
        "this is a password field; ask the user to type it.";
    StaleRef => "stale_ref",
        "call mac_read or mac_find again for fresh refs.";
    AmbiguousRef => "ambiguous_ref",
        "use one of the fresh candidate refs below, or call mac_read again.";
    BrowserRef => "browser_ref",
        "ref_N refs belong to the familiar browser server; use its tools for browser refs, or mac_read for m refs.";
    BrowserUnavailable => "browser_unavailable",
        "the Familiar browser extension is not reachable for this agent session; use the familiar server's own tools if you have them, or ask the user to open the browser that has Familiar, then call again.";
    BrowserError => "browser_error",
        "the browser's own tool failed or did not finish (the message says which); if it may have run, check the page with the familiar server's own tools before repeating it, otherwise fix the tool name or its input as the message says.";
    StaleFrame => "stale_frame",
        "the window was resized since the screenshot; take a new one.";
    AxTimeout => "ax_timeout",
        "the app did not answer in 2 s and the action may still happen; call mac_wait_for or read again before repeating.";
    TreeUnavailable => "tree_unavailable",
        "if the message says the tree was just switched on, call again once. Otherwise, or if it is still empty, try mac_menu_list or mac_find once (not the tool that just failed), then tell the user it cannot be operated yet.";
    NotSettable => "not_settable",
        "use the other way the message names, if any; for text, use mac_type on a text field; for a pop-up, try mac_press with action show_menu, then mac_menu with its ref; otherwise tell the user.";
    MenuItemDisabled => "menu_item_disabled",
        "act on the reason the message gives: answer an open sheet first, or give the item what it needs in that window (a selection or input), then call again. If no reason applies, the item cannot be used now: take another way or tell the user.";
    MenuItemNotFound => "menu_item_not_found",
        "use the exact titles of one of the items listed below, or call mac_menu_list (with path for a submenu) to see the menu, then call again.";
    BlockedByDialog => "blocked_by_dialog",
        "answer the sheet or alert first with its default or cancel button ref below.";
    NeedsTakeover => "needs_takeover",
        "do not repeat this call as it was. If a \"Retry with take-over\" line follows, that exact call uses the real mouse and keyboard while the user watches (the user can stop it). Otherwise take-over is off or cannot help: try another element (its row or button), a menu item with mac_menu, or tell the user this step needs the real mouse and keyboard.";
    TakeoverDisabled => "takeover_disabled",
        "take-over (the real mouse and keyboard) is off; continue with background tools, or tell the user this step needs them (only the user can turn take-over on).";
    TakeoverBusy => "takeover_busy",
        "another session holds the take-over lease; wait and retry, or work in the background.";
    UserActive => "user_active",
        "the user is using the mouse or keyboard; retry after a few seconds.";
    NeedsForeground => "needs_foreground",
        "this step works only with the app in front, and it was not brought forward. If the message says the user is active, retry in a few seconds, or ask the user to leave the Mac idle while the agent does it; otherwise ask the user to bring the app to the front, then call again. If the item needs a selection or input first, provide that instead.";
    ScreenLocked => "screen_locked",
        "ask the user to unlock the Mac (or wait until they do), then call again; do not retry in a loop while it is locked.";
    SecureInputActive => "secure_input_active",
        "a password prompt holds secure input; ask the user to finish it, then call again.";
    PermissionRequired => "permission_required",
        "tell the user to answer the Familiar for Mac prompt, then call again (the answer is kept).";
    Denied => "denied",
        "the user denied this action; do not retry it.";
    Paused => "paused",
        "the user paused all agents; do not retry until they resume.";
    Disconnected => "disconnected",
        "the user disconnected this agent from Familiar for Mac; do not retry. Tell the user; its tools come back when this MCP session is restarted.";
    InvalidArgs => "invalid_args",
        "fix the arguments as the message says (with the expected shape or the choices below, when given), then call again.";
    Internal => "internal",
        "this is a bug in Familiar for Mac; tell the user the message above. Reading again is safe.";
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An error result of a tool call or an admin method.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ToolError {
    pub code: ErrorCode,
    /// One sentence on what went wrong, without a trailing newline.
    pub message: String,
    /// Optional lines after the next step: the retry call, candidates, the
    /// expected shape with an example.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

impl ToolError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        ToolError {
            code,
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: impl Into<String>) -> Self {
        self.details = Some(details.into());
        self
    }

    /// The error every stub entry point returns until its package is built.
    pub fn stub(crate_name: &str) -> Self {
        ToolError::new(
            ErrorCode::Internal,
            format!("stub: {crate_name} is not built yet"),
        )
    }

    /// `Error [code]: message`, then `Next step: ...`, then the details if any.
    pub fn render(&self) -> String {
        let mut s = format!(
            "Error [{}]: {}\nNext step: {}",
            self.code,
            self.message,
            crate::os::localize(self.code.next_step())
        );
        if let Some(d) = &self.details {
            s.push('\n');
            s.push_str(d);
        }
        s
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.render())
    }
}

impl std::error::Error for ToolError {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn stale_ref_renders_exactly_like_the_design() {
        let e = ToolError::new(
            ErrorCode::StaleRef,
            "m13 no longer matches an element: its window closed.",
        );
        assert_eq!(
            e.render(),
            "Error [stale_ref]: m13 no longer matches an element: its window closed.\nNext step: call mac_read or mac_find again for fresh refs."
        );
    }

    #[test]
    fn every_code_has_a_next_step_and_a_unique_name() {
        let mut names = HashSet::new();
        for c in ErrorCode::ALL {
            assert!(!c.next_step().trim().is_empty(), "{c} has no next step");
            assert!(
                !c.next_step().contains('\u{2014}'),
                "{c} next step has an em dash"
            );
            assert!(names.insert(c.as_str()), "{c} is listed twice");
            assert_eq!(ErrorCode::parse(c.as_str()), Some(*c));
            let json = serde_json::to_string(c).unwrap();
            assert_eq!(json, format!("\"{}\"", c.as_str()));
        }
    }

    #[test]
    fn catalogue_has_every_design_code_plus_internal() {
        let design = [
            "permission_missing",
            "launch_error",
            "app_not_running",
            "app_restarted",
            "app_updated",
            "app_not_found",
            "ambiguous_app",
            "window_not_found",
            "refused_app",
            "refused_field",
            "stale_ref",
            "ambiguous_ref",
            "browser_ref",
            "browser_unavailable",
            "browser_error",
            "stale_frame",
            "ax_timeout",
            "tree_unavailable",
            "not_settable",
            "menu_item_disabled",
            "menu_item_not_found",
            "blocked_by_dialog",
            "needs_takeover",
            "takeover_disabled",
            "takeover_busy",
            "user_active",
            "needs_foreground",
            "screen_locked",
            "secure_input_active",
            "permission_required",
            "denied",
            "paused",
            "disconnected",
            "invalid_args",
            "internal",
        ];
        assert_eq!(ErrorCode::ALL.len(), design.len());
        for d in design {
            assert!(ErrorCode::parse(d).is_some(), "missing {d}");
        }
    }

    #[test]
    fn app_restarted_uses_the_design_next_step() {
        assert_eq!(
            ErrorCode::AppRestarted.next_step(),
            "read the window again before repeating the action."
        );
    }

    #[test]
    fn details_follow_the_next_step() {
        let e = ToolError::new(ErrorCode::AmbiguousRef, "m13 matches several elements.")
            .with_details("Candidates: m21, m22");
        let r = e.render();
        let lines: Vec<&str> = r.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("Error [ambiguous_ref]: "));
        assert!(lines[1].starts_with("Next step: "));
        assert!(lines[2].starts_with("Candidates: "));
    }

    #[test]
    fn next_steps_never_send_the_agent_to_settings_or_take_over_on_its_own() {
        // A next step is the same for every error of its code, so it never
        // tells the agent to send takeover: true (only a retry line in the
        // details does, when take-over is on) or to change a setting.
        for c in ErrorCode::ALL {
            let n = c.next_step();
            for dead in [
                "takeover: true",
                "in settings",
                "with a screenshot",
                "mac_computer with",
            ] {
                assert!(!n.contains(dead), "{c}: {n}");
            }
        }
        assert!(
            ErrorCode::NeedsTakeover
                .next_step()
                .contains("do not repeat")
        );
        assert!(ErrorCode::AppNotFound.next_step().contains("mac_open"));
        // DECISIONS 21: a missing menu item points at the read-only lister.
        assert!(
            ErrorCode::MenuItemNotFound
                .next_step()
                .contains("call mac_menu_list")
        );
        assert!(
            ErrorCode::TreeUnavailable
                .next_step()
                .contains("mac_menu_list or mac_find")
        );
        // Feedback item 9: the next step follows the reason the message
        // gives (an open sheet, a missing selection, the app in the
        // background) and no longer sends the agent to press something.
        let disabled = ErrorCode::MenuItemDisabled.next_step();
        assert!(disabled.contains("act on the reason the message gives"));
        assert!(!disabled.contains("mac_press"), "{disabled}");
        assert!(
            ErrorCode::ScreenLocked
                .next_step()
                .contains("ask the user to unlock the Mac")
        );
    }

    #[test]
    fn stub_error_text() {
        assert_eq!(
            ToolError::stub("fm-mcp").render().lines().next().unwrap(),
            "Error [internal]: stub: fm-mcp is not built yet"
        );
    }
}
