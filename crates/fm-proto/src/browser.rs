//! The two JSON-RPC methods the Familiar browser extension's MCP server
//! calls through `familiar-mac mcp` (M5 contract, DESIGN 10.3): they are not
//! listed tools, and they are answered for mcp sessions as well as cli ones.
//!
//! ```text
//! familiar/browser/window {browser, window, tab}
//!     -> {"window": "w<id>" | null, "pid": 640, "dialogs": [{"window", "role", "title"}]}
//! familiar/browser/input  {browser, window, tab, action, coordinate, text,
//!                          modifiers, scroll_direction, scroll_amount}
//!     -> an MCP tool result (content plus isError) with a verdict
//! ```
//!
//! The facts come from the extension (`window_map`, `os_input_target`,
//! `extension/familiar/sessions/window-map.js` in the browser repo), so
//! every field is optional here and unknown fields are ignored: the
//! extension may add some, and a missing one only weakens the match.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::errors::{ErrorCode, ToolError};

/// Finds the browser window that holds a tab, and the dialogs over it.
pub const METHOD_WINDOW: &str = "familiar/browser/window";
/// A click, scroll or keystroke for a tab, in CSS viewport pixels.
pub const METHOD_INPUT: &str = "familiar/browser/input";

/// True for the `familiar/browser/*` methods mcp sessions may call.
pub fn is_browser_method(method: &str) -> bool {
    method == METHOD_WINDOW || method == METHOD_INPUT
}

/// Which browser the extension runs in (`identity.device()`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct BrowserFacts {
    /// "Chrome", "Brave", "Edge", "Opera", "Firefox", "LibreWolf".
    pub name: String,
    pub display_name: String,
    pub device_id: String,
    pub extension_version: String,
}

/// A window's bounds as the browser reports them: screen points with the
/// origin at the top-left of the main display, the space of AX frames.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Default)]
#[serde(default)]
pub struct Bounds {
    pub left: Option<f64>,
    pub top: Option<f64>,
    pub width: Option<f64>,
    pub height: Option<f64>,
}

impl Bounds {
    /// `[x, y, w, h]` when all four are known and the size is not empty.
    pub fn rect(&self) -> Option<[f64; 4]> {
        match (self.left, self.top, self.width, self.height) {
            (Some(x), Some(y), Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some([x, y, w, h]),
            _ => None,
        }
    }
}

/// One tab as the extension sees it.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct TabFacts {
    pub tab_id: Option<i64>,
    pub title: String,
    pub url: String,
    pub active: bool,
    /// Familiar manages the tab (it is in a Familiar group).
    pub familiar: bool,
    /// The tab group's title ("Familiar: pi"), when it is Familiar's.
    pub group: Option<String>,
    pub session: Option<String>,
    pub in_session: bool,
    /// Page zoom (1 is 100 %); null when the browser cannot say.
    pub zoom: Option<f64>,
}

/// One browser window as the extension sees it.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct WindowFacts {
    pub window_id: Option<i64>,
    pub bounds: Bounds,
    pub focused: bool,
    /// "normal", "minimized", "maximized", "fullscreen".
    pub state: String,
    pub incognito: bool,
    /// Title and URL of the tab the window shows.
    pub title: String,
    pub url: String,
    pub active_tab: Option<TabFacts>,
    pub familiar_tabs: Vec<Value>,
}

/// What both methods carry: the browser, the window and the tab.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct BrowserTarget {
    pub browser: BrowserFacts,
    pub window: WindowFacts,
    pub tab: TabFacts,
}

impl BrowserTarget {
    /// The title and URL of the tab the window shows: the tab's own when it
    /// is the active one, else the window's.
    pub fn shown(&self) -> (&str, &str) {
        if self.tab.active || self.window.title.is_empty() {
            (&self.tab.title, &self.tab.url)
        } else {
            (&self.window.title, &self.window.url)
        }
    }

    /// The page zoom, 1 when unknown or out of the browser's range.
    pub fn zoom(&self) -> f64 {
        match self.tab.zoom {
            Some(z) if z.is_finite() && (0.1..=10.0).contains(&z) => z,
            _ => 1.0,
        }
    }

    /// The group title to look for in the tab strip ("Familiar: pi").
    pub fn group(&self) -> Option<&str> {
        self.tab
            .group
            .as_deref()
            .map(str::trim)
            .filter(|g| !g.is_empty())
    }
}

/// The actions of `familiar/browser/input`.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InputAction {
    LeftClick,
    RightClick,
    DoubleClick,
    TripleClick,
    Hover,
    Scroll,
    Type,
    Key,
}

impl InputAction {
    pub fn as_str(self) -> &'static str {
        match self {
            InputAction::LeftClick => "left_click",
            InputAction::RightClick => "right_click",
            InputAction::DoubleClick => "double_click",
            InputAction::TripleClick => "triple_click",
            InputAction::Hover => "hover",
            InputAction::Scroll => "scroll",
            InputAction::Type => "type",
            InputAction::Key => "key",
        }
    }

    /// The pointer actions, which need a coordinate.
    pub fn is_pointer(self) -> bool {
        !matches!(self, InputAction::Type | InputAction::Key)
    }
}

/// `familiar/browser/input` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct InputArgs {
    #[serde(flatten)]
    pub target: BrowserTarget,
    pub action: InputAction,
    /// CSS viewport pixels of the tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinate: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modifiers: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_direction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_amount: Option<f64>,
}

/// One native dialog over a browser window.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Dialog {
    /// `w<id>`: read it with `mac_read`. A sheet has no window of its own
    /// in the accessibility tree, so it carries its browser window's id.
    pub window: String,
    /// `AXSheet`, `AXDialog`, `AXSystemDialog`.
    pub role: String,
    pub title: String,
}

/// The answer of `familiar/browser/window`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct WindowAnswer {
    /// `w<id>`, or null when no window matched.
    pub window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<i32>,
    pub dialogs: Vec<Dialog>,
}

fn bad_params(method: &str, e: impl std::fmt::Display) -> ToolError {
    ToolError::new(
        ErrorCode::InvalidArgs,
        format!("{method}: the parameters do not have the expected shape ({e})."),
    )
    .with_details(
        "Expected {browser, window, tab} as the extension's window_map or os_input_target answers them.",
    )
}

/// Parses `familiar/browser/window` parameters.
pub fn parse_target(params: &Value) -> Result<BrowserTarget, ToolError> {
    serde_json::from_value(params.clone()).map_err(|e| bad_params(METHOD_WINDOW, e))
}

/// Parses `familiar/browser/input` parameters.
pub fn parse_input(params: &Value) -> Result<InputArgs, ToolError> {
    serde_json::from_value(params.clone()).map_err(|e| bad_params(METHOD_INPUT, e))
}

/// Key names the browser's computer tool uses (xdotool style) that
/// `mac_key` spells another way: the browser input's key text and
/// modifiers as `mac_key` text (the engine sends it; the approval reads it).
pub fn mac_key_text(text: &str, modifiers: Option<&str>) -> String {
    let mods: Vec<String> = modifiers
        .unwrap_or("")
        .split(['+', ' ', ','])
        .filter(|m| !m.is_empty())
        .map(|m| match m.to_ascii_lowercase().as_str() {
            "super" | "meta" | "command" | "cmd" => "cmd".to_string(),
            "control" | "ctrl" => "ctrl".to_string(),
            "alt" | "option" | "opt" => "opt".to_string(),
            other => other.to_string(),
        })
        .collect();
    text.split_whitespace()
        .map(|chord| {
            let parts: Vec<String> = chord
                .split('+')
                .map(|p| {
                    let l = p.to_ascii_lowercase().replace('_', "");
                    match l.as_str() {
                        "super" | "meta" => "cmd".to_string(),
                        "alt" => "opt".to_string(),
                        "backspace" => "Delete".to_string(),
                        "delete" if p != "Delete" => "ForwardDelete".to_string(),
                        "pagedown" | "next" => "PageDown".to_string(),
                        "pageup" | "prior" => "PageUp".to_string(),
                        "arrowup" => "Up".to_string(),
                        "arrowdown" => "Down".to_string(),
                        "arrowleft" => "Left".to_string(),
                        "arrowright" => "Right".to_string(),
                        _ => p.to_string(),
                    }
                })
                .collect();
            let mut all = mods.clone();
            all.extend(parts);
            all.join("+")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn facts() -> Value {
        json!({
            "browser": {"name": "Chrome", "displayName": "Chrome", "deviceId": "d1", "extensionVersion": "1.2.3"},
            "window": {"windowId": 7, "bounds": {"left": 100, "top": 60, "width": 1100, "height": 760},
                       "focused": true, "state": "normal", "incognito": false, "title": "Inbox", "url": "https://mail.example/",
                       "activeTab": null, "familiarTabs": [], "later": 1},
            "tab": {"tabId": 42, "title": "Inbox", "url": "https://mail.example/", "active": true, "familiar": true,
                    "group": "Familiar: pi", "session": "abc", "inSession": true, "zoom": 1.25}
        })
    }

    #[test]
    fn parses_the_extension_facts_and_ignores_new_fields() {
        let t = parse_target(&facts()).unwrap();
        assert_eq!(t.browser.name, "Chrome");
        assert_eq!(t.window.bounds.rect(), Some([100.0, 60.0, 1100.0, 760.0]));
        assert_eq!(t.tab.tab_id, Some(42));
        assert_eq!(t.group(), Some("Familiar: pi"));
        assert_eq!(t.zoom(), 1.25);
        assert_eq!(t.shown(), ("Inbox", "https://mail.example/"));
    }

    #[test]
    fn zoom_defaults_to_one() {
        let mut t = parse_target(&facts()).unwrap();
        t.tab.zoom = None;
        assert_eq!(t.zoom(), 1.0);
        t.tab.zoom = Some(0.0);
        assert_eq!(t.zoom(), 1.0);
    }

    #[test]
    fn input_takes_the_target_flat() {
        let mut v = facts();
        v["action"] = json!("left_click");
        v["coordinate"] = json!([10, 20.5]);
        let a = parse_input(&v).unwrap();
        assert_eq!(a.action, InputAction::LeftClick);
        assert_eq!(a.coordinate, Some([10.0, 20.5]));
        assert_eq!(a.target.tab.tab_id, Some(42));
        assert!(a.action.is_pointer());
        v["action"] = json!("drag");
        let e = parse_input(&v).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgs);
    }

    #[test]
    fn the_answer_has_the_contract_shape() {
        let a = WindowAnswer {
            window: Some("w4821".into()),
            pid: Some(640),
            dialogs: vec![Dialog {
                window: "w4821".into(),
                role: "AXSheet".into(),
                title: "Print".into(),
            }],
        };
        assert_eq!(
            serde_json::to_value(&a).unwrap(),
            json!({"window": "w4821", "pid": 640, "dialogs": [{"window": "w4821", "role": "AXSheet", "title": "Print"}]})
        );
        let none = WindowAnswer::default();
        assert_eq!(
            serde_json::to_value(&none).unwrap(),
            json!({"window": null, "dialogs": []})
        );
    }

    #[test]
    fn only_the_two_methods_are_browser_methods() {
        assert!(is_browser_method("familiar/browser/window"));
        assert!(is_browser_method("familiar/browser/input"));
        assert!(!is_browser_method("familiar/status"));
        assert!(!is_browser_method("familiar/browser/other"));
    }
}
