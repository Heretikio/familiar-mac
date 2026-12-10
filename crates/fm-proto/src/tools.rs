//! Tool definitions as data (DESIGN 5.3, 6.2). The table is the single source
//! for `tools/list` (through [`tool_json`]) and for validation; each tool also
//! has a typed argument struct, and a test feeds every example through
//! [`ToolCall::parse`], so table, schemas and structs cannot drift.
//!
//! [`SHIPPED`] lists the tools this build ships (M1's 11 plus M2's mac_key,
//! mac_menu_list, mac_window, mac_quit and mac_batch), each with exactly the
//! parameters it advertises; every count in tests and scripts follows it.
//! [`hidden_params`] lists the parameters a tool still accepts without
//! advertising them (DECISIONS 19 and 20): `takeover` and `activate`, and
//! `list` on mac_menu until M3. M3 built take-over: `takeover`, `activate`
//! and mac_window's `focus` are advertised only while take-over is on in
//! settings ([`set_takeover_listed`], which the app sets from its settings);
//! otherwise they stay hidden, as DECISIONS 20 says.

use crate::os::TOOL_PREFIX;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::errors::{ErrorCode, ToolError};

/// The MCP server name: the helper's name, `familiar-mac` on the Mac and
/// `familiar-desktop` on Linux (the name it is registered under,
/// provisional decision 10 of the Linux scaffold).
pub const SERVER_NAME: &str = crate::os::HELPER;

/// Server `instructions` (DESIGN 5.4). The first line doubles as pi's summary.
pub const INSTRUCTIONS: &str = "Familiar for Mac operates Mac apps in the background through their accessibility trees. Call mac_context first, then mac_read or mac_find for refs, then act with mac_press, mac_set_value, mac_menu or mac_type. Every action reports what changed. Prefer mac_menu to shortcuts and refs to coordinates. When a window shows too little through accessibility, mac_computer takes a screenshot; send coordinates in the points its result states, never image pixels. For a page in a browser that has the Familiar extension, the familiar server's tools are richer; use mac_read for other browsers and for native dialogs.";

/// [`INSTRUCTIONS`] as this system shows them: unchanged on the Mac; on Linux
/// with the listed tool names and "desktop apps" (`crate::os::localize`).
pub fn instructions() -> std::borrow::Cow<'static, str> {
    instructions_on(crate::os::Os::CURRENT)
}

/// [`instructions`] for `os`.
pub fn instructions_on(os: crate::os::Os) -> std::borrow::Cow<'static, str> {
    match os {
        crate::os::Os::Mac => std::borrow::Cow::Borrowed(INSTRUCTIONS),
        crate::os::Os::Linux => std::borrow::Cow::Owned(
            crate::os::localize_on(os, INSTRUCTIONS)
                .replace("operates Mac apps", "operates desktop apps")
                .replace(
                    "When a window shows too little through accessibility, desktop_computer takes a screenshot; send coordinates in the points its result states, never image pixels.",
                    "Screenshots are not available on Linux yet: when a window shows too little through accessibility, try desktop_menu_list or desktop_find, or tell the user.",
                ),
        ),
    }
}

/// The JSON type of one parameter. Schemas stay flat: no nested objects.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParamType {
    String,
    Integer {
        min: i64,
        max: i64,
    },
    Number {
        min: f64,
        max: f64,
    },
    Boolean,
    /// One of a fixed list of strings.
    Enum(&'static [&'static str]),
    /// A string, or an array of strings (menu paths).
    StringOrList,
    /// A string, number or boolean (`mac_set_value` value).
    Scalar,
    /// `mac_batch` steps: 1 to 25 objects `{name, input}` (the one nesting).
    Actions,
    /// An array of exactly this many numbers (`coordinate` `[x, y]`,
    /// `region` `[x0, y0, x1, y1]`).
    Numbers(usize),
}

/// One parameter of a tool.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Param {
    pub name: &'static str,
    pub ty: ParamType,
    pub required: bool,
    pub description: &'static str,
}

/// MCP tool annotations (pi uses them for permission extensions).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Annotations {
    pub read_only: bool,
    pub destructive: bool,
}

const READ: Annotations = Annotations {
    read_only: true,
    destructive: false,
};
const ACT: Annotations = Annotations {
    read_only: false,
    destructive: true,
};
const LAUNCH: Annotations = Annotations {
    read_only: false,
    destructive: false,
};

/// One tool.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToolDef {
    pub name: &'static str,
    /// One or two sentences.
    pub description: &'static str,
    /// One example argument object, as JSON.
    pub example: &'static str,
    pub params: &'static [Param],
    pub annotations: Annotations,
    /// The milestone that ships it.
    pub milestone: u8,
}

const fn p(name: &'static str, ty: ParamType, description: &'static str) -> Param {
    Param {
        name,
        ty,
        required: false,
        description,
    }
}

const fn req(name: &'static str, ty: ParamType, description: &'static str) -> Param {
    Param {
        name,
        ty,
        required: true,
        description,
    }
}

use ParamType::{
    Actions, Boolean, Enum, Integer, Number, Numbers, Scalar, String as Str, StringOrList,
};

const APP: Param = p("app", Str, "App name, bundle id or pid:N.");
const WINDOW: Param = p("window", Str, "Window ref w<id> from mac_context.");
const REF: Param = req("ref", Str, "Element ref m<n> from mac_read or mac_find.");
const ACTION_SUMMARY: Param = p(
    "action_summary",
    Str,
    "Short truthful phrase of the intended outcome, shown in prompts and the audit.",
);
const RETURN: Param = p(
    "return",
    Enum(&["changes", "none", "tree"]),
    "What to report after acting. Default changes.",
);
/// Advertised only while take-over is on in settings (DECISIONS 20, M3);
/// always accepted, so older clients do not break.
const TAKEOVER: Param = p(
    "takeover",
    Boolean,
    "Use the real mouse and keyboard (take-over) for a step the background cannot do. The user sees an indicator and can stop it. Send it only as the retry a needs_takeover error gives.",
);
/// Advertised only while take-over is on in settings (DECISIONS 20, M3):
/// `activate: true` is a take-over, `takeover_disabled` while it is off.
const ACTIVATE: Param = p(
    "activate",
    Boolean,
    "Bring the app to the front of the user's screen (take-over, shown to the user). Leave it out to open the app in the background.",
);
/// Deprecated alias on `mac_menu` until M3 (DECISIONS 19): lists like
/// `mac_menu_list`, with a note naming it.
const LIST_ALIAS: Param = p(
    "list",
    Boolean,
    "Deprecated: list instead of pressing. Use mac_menu_list.",
);
const MAX_CHARS: Param = p(
    "max_chars",
    Integer {
        min: 100,
        max: 60000,
    },
    "Output limit in characters. Default 12000.",
);

/// `mac_computer` actions (DESIGN 6.2).
pub const COMPUTER_ACTIONS: &[&str] = &[
    "screenshot",
    "zoom",
    "left_click",
    "right_click",
    "double_click",
    "triple_click",
    "hover",
    "left_click_drag",
    "scroll",
    "type",
    "key",
    "wait",
];

/// Accessibility actions `mac_press` accepts.
pub const PRESS_ACTIONS: &[&str] = &[
    "press",
    "confirm",
    "cancel",
    "pick",
    "open",
    "show_menu",
    "increment",
    "decrement",
    "scroll_to",
    "raise",
];

/// Every tool this build ships, in `tools/list` order.
pub static TOOLS: &[ToolDef] = &[
    ToolDef {
        name: "mac_context",
        description: "Lists running apps and their windows (w<id>), with the permissions and mode Familiar for Mac has. Call it first to pick a target.",
        example: r#"{"app":"TextEdit"}"#,
        params: &[
            p("app", Str, "Only this app (name, bundle id or pid:N)."),
            p("windows", Boolean, "List windows. Default true."),
            p(
                "all",
                Boolean,
                "Include background-only apps. Default false.",
            ),
            p(
                "displays",
                Boolean,
                "List displays (ids, frames, scale). Default false.",
            ),
        ],
        annotations: READ,
        milestone: 1,
    },
    ToolDef {
        name: "mac_open",
        description: "Launches or reopens an app in the background, optionally with a file or URL, and returns its windows once the first one appears (up to 15 s).",
        example: r#"{"app":"TextEdit","file":"~/Documents/Letter.rtf"}"#,
        params: &[
            req("app", Str, "App name, bundle id, or path to the .app."),
            p("file", Str, "File to open with it."),
            p("url", Str, "URL to open with it."),
        ],
        annotations: LAUNCH,
        milestone: 1,
    },
    ToolDef {
        name: "mac_read",
        description: "Reads a window's accessibility tree, one line per element, with refs (m<n>) to act on. Targets the window or app given, else this session's last window, else the frontmost one.",
        example: r#"{"window":"w4821"}"#,
        params: &[
            WINDOW,
            APP,
            p("ref_id", Str, "Read only this element's subtree."),
            p(
                "scope",
                Enum(&["window", "page"]),
                "window reads the whole window, browser controls included; page only a browser's web page, headed by its URL. Default window.",
            ),
            p(
                "filter",
                Enum(&["auto", "interactive", "all"]),
                "auto drops layout noise, interactive keeps only controls (named by their labels), all keeps everything. Default auto.",
            ),
            p(
                "depth",
                Integer { min: 1, max: 100 },
                "Levels after shaping. Default 25.",
            ),
            MAX_CHARS,
            p(
                "visible_only",
                Boolean,
                "Skip elements outside the window. Default true.",
            ),
            p(
                "full_values",
                Boolean,
                "Show long values in full. Default false.",
            ),
            p(
                "frames",
                Boolean,
                "Add each element's frame in window points. Default false.",
            ),
            p(
                "diff",
                Boolean,
                "Only what changed since your last read of this window. Default false.",
            ),
            p(
                "offset",
                Integer {
                    min: 0,
                    max: 100000,
                },
                "Skip this many children of ref_id (paging).",
            ),
            p(
                "limit",
                Integer { min: 1, max: 500 },
                "Show at most this many children of ref_id.",
            ),
        ],
        annotations: READ,
        milestone: 1,
    },
    ToolDef {
        name: "mac_find",
        description: "Finds elements matching every word of a query by role, name, value or label, with refs and positions in window points; given only app, a miss names the app's other windows that match. Cheaper than mac_read when you know what you want.",
        example: r#"{"query":"save button","app":"TextEdit"}"#,
        params: &[
            req("query", Str, "Words to match."),
            WINDOW,
            APP,
            p(
                "role",
                Str,
                "Only this role, as mac_read shows it or as an AX role, for example button, radio or AXPopUpButton.",
            ),
            p(
                "limit",
                Integer { min: 1, max: 20 },
                "Most results. Default 10.",
            ),
        ],
        annotations: READ,
        milestone: 1,
    },
    ToolDef {
        name: "mac_get_text",
        description: "Returns the text of a window or element in reading order, skipping password fields. The cheap way to read a document, mail body or article.",
        example: r#"{"window":"w4821"}"#,
        params: &[
            WINDOW,
            APP,
            p("ref", Str, "Only this element's text."),
            MAX_CHARS,
        ],
        annotations: READ,
        milestone: 1,
    },
    ToolDef {
        name: "mac_press",
        description: "Performs an accessibility action on an element in the background: press by default (which selects a row or list item and focuses a text field), show_menu for its context menu. Reports what changed and a verdict.",
        example: r#"{"ref":"m13","action_summary":"Saves the letter"}"#,
        params: &[
            REF,
            p(
                "action",
                Enum(PRESS_ACTIONS),
                "Accessibility action. Default press.",
            ),
            ACTION_SUMMARY,
            RETURN,
        ],
        annotations: ACT,
        milestone: 1,
    },
    ToolDef {
        name: "mac_set_value",
        description: "Sets a text field, checkbox, switch, radio button or pop-up to a value and reads it back. Password fields are refused.",
        example: r#"{"ref":"m10","value":"Letter"}"#,
        params: &[
            REF,
            req("value", Scalar, "Text, number or true/false."),
            p(
                "mode",
                Enum(&["replace", "insert", "append"]),
                "For text: replace, insert at the caret, or append. Default replace.",
            ),
            p(
                "submit",
                Boolean,
                "Confirm afterwards, like pressing Return. Default false.",
            ),
            ACTION_SUMMARY,
            RETURN,
        ],
        annotations: ACT,
        milestone: 1,
    },
    ToolDef {
        name: "mac_type",
        description: "Types text into the focused element, or into ref after focusing it, by inserting it through accessibility or by key events sent to the app alone.",
        example: r#"{"text":"Dear Sam,","ref":"m7"}"#,
        params: &[
            req("text", Str, "Text to type."),
            p("ref", Str, "Element ref m<n> to focus first."),
            p(
                "method",
                Enum(&["auto", "insert", "keys"]),
                "keys sends key events (a newline presses Return, a tab presses Tab); auto tries insert, then keys, but never sends a newline or tab as keys. Default auto.",
            ),
            ACTION_SUMMARY,
            RETURN,
        ],
        annotations: ACT,
        milestone: 1,
    },
    ToolDef {
        name: "mac_key",
        description: "Presses keys in the background, sent to the app alone, at its focused element or at ref after focusing it. Prefer mac_menu for menu shortcuts.",
        example: r#"{"text":"Down Down Return","ref":"m21"}"#,
        params: &[
            req(
                "text",
                Str,
                "Keys like cmd+s, or several separated by spaces: Down Down Return.",
            ),
            APP,
            p("ref", Str, "Element ref m<n> to focus first."),
            p(
                "repeat",
                Integer { min: 1, max: 100 },
                "Times to press the keys. Default 1.",
            ),
            ACTION_SUMMARY,
            RETURN,
        ],
        annotations: ACT,
        milestone: 2,
    },
    ToolDef {
        name: "mac_menu",
        description: "Picks a menu item by path in an app's menu bar (or in ref's context menu), preferred to shortcuts; an item disabled only because the app is in the background may bring the app forward for that step, then focus goes back. To see what a menu holds, call mac_menu_list.",
        example: r#"{"app":"TextEdit","path":"Format > Font > Bold"}"#,
        params: &[
            p(
                "app",
                Str,
                "App name, bundle id or pid:N. Leave it out with ref.",
            ),
            p(
                "path",
                StringOrList,
                "The item to pick: titles separated by > or /, or an array of titles.",
            ),
            p(
                "ref",
                Str,
                "Open this element's context menu and pick path in it.",
            ),
            ACTION_SUMMARY,
            RETURN,
        ],
        annotations: ACT,
        milestone: 1,
    },
    ToolDef {
        name: "mac_menu_list",
        description: "Lists an app's menu bar, or the submenu at path, with each item's enabled state and shortcut, pressing nothing. With ref it lists that element's context menu and closes it again.",
        example: r#"{"app":"TextEdit","path":"Format > Font"}"#,
        params: &[
            p(
                "app",
                Str,
                "App name, bundle id or pid:N. Leave it out with ref.",
            ),
            p(
                "path",
                StringOrList,
                "The submenu to list: titles separated by > or /, or an array of titles. Default the menu bar.",
            ),
            p("ref", Str, "List this element's context menu instead."),
        ],
        annotations: READ,
        milestone: 2,
    },
    ToolDef {
        name: "mac_window",
        description: "Changes a window in the background: raise (within its app, not activating it), minimize, restore, close (the app may ask to save; also allowed on a refused app), zoom, fullscreen, move or resize. Reports the window state after.",
        example: r#"{"window":"w4821","action":"resize","width":900,"height":700}"#,
        params: &[
            req("window", Str, "Window ref w<id> from mac_context."),
            req(
                "action",
                Enum(&[
                    "raise",
                    "minimize",
                    "restore",
                    "close",
                    "zoom",
                    "fullscreen",
                    "move",
                    "resize",
                ]),
                "What to do to the window.",
            ),
            p(
                "x",
                Number {
                    min: -50000.0,
                    max: 50000.0,
                },
                "move: left edge, global points.",
            ),
            p(
                "y",
                Number {
                    min: -50000.0,
                    max: 50000.0,
                },
                "move: top edge, global points.",
            ),
            p(
                "width",
                Number {
                    min: 1.0,
                    max: 50000.0,
                },
                "resize: width in points.",
            ),
            p(
                "height",
                Number {
                    min: 1.0,
                    max: 50000.0,
                },
                "resize: height in points.",
            ),
            ACTION_SUMMARY,
            RETURN,
        ],
        annotations: ACT,
        milestone: 2,
    },
    ToolDef {
        name: "mac_quit",
        description: "Quits an app the way its own Quit menu item does, so it can still ask to save, and reports whether it quit. Also allowed on an app of the always-refused list, whose windows and dialogs are then never read.",
        example: r#"{"app":"TextEdit","action_summary":"Quits TextEdit"}"#,
        params: &[
            req("app", Str, "App name, bundle id or pid:N."),
            ACTION_SUMMARY,
        ],
        annotations: ACT,
        milestone: 2,
    },
    ToolDef {
        name: "mac_wait_for",
        description: "Waits until a condition holds in a window and says what happened: text shown or gone, an element, a ref gone or at a value, a new window, a title, or idle.",
        example: r#"{"app":"TextEdit","title_contains":"Letter","timeout_s":10}"#,
        params: &[
            WINDOW,
            APP,
            p("text", Str, "Text that should appear."),
            p("text_gone", Str, "Text that should disappear."),
            p("element", Str, "A mac_find query that should match."),
            p("ref_gone", Str, "Element ref that should disappear."),
            p(
                "ref",
                Str,
                "Element ref whose value to watch, with value_is.",
            ),
            p("value_is", Str, "The value ref should reach."),
            p("new_window", Boolean, "A new window should open."),
            p(
                "title_contains",
                Str,
                "Text the window title should contain.",
            ),
            p("idle", Boolean, "Nothing should change for 500 ms."),
            p(
                "timeout_s",
                Number {
                    min: 0.1,
                    max: 30.0,
                },
                "Seconds to wait. Default 10.",
            ),
        ],
        annotations: READ,
        milestone: 1,
    },
    ToolDef {
        name: "mac_computer",
        description: "Screenshots of a window or display (zoom, marks) and clicks, drags, scrolls, hover, typing and keys at a ref or coordinate, in the background; a click with a ref is the same accessibility press as mac_press. Coordinates are in the points the screenshot result states (window points for a window), never image pixels.",
        example: r#"{"action":"left_click","coordinate":[412,230],"screenshot_id":"s1"}"#,
        params: &[
            req(
                "action",
                Enum(COMPUTER_ACTIONS),
                "What to do. screenshot and zoom need Screen Recording.",
            ),
            WINDOW,
            p(
                "display",
                Str,
                "Instead of window: \"main\" or \"display:<id>\" from mac_context displays.",
            ),
            p(
                "ref",
                Str,
                "Element ref m<n>: clicks press it like mac_press.",
            ),
            p(
                "coordinate",
                Numbers(2),
                "[x, y] in the frame of the screenshot: window or display points.",
            ),
            p(
                "screenshot_id",
                Str,
                "s<n>: the screenshot the coordinates refer to. Default the latest of the target.",
            ),
            p(
                "start_coordinate",
                Numbers(2),
                "[x, y] where left_click_drag presses.",
            ),
            p(
                "region",
                Numbers(4),
                "[x0, y0, x1, y1] for zoom, in frame points.",
            ),
            p("text", Str, "For type: the text. For key: keys like cmd+s."),
            p(
                "modifiers",
                Str,
                "Keys held during a click: cmd, ctrl, opt, shift, joined with +.",
            ),
            p(
                "scroll_direction",
                Enum(&["up", "down", "left", "right"]),
                "For scroll.",
            ),
            p(
                "scroll_amount",
                Integer { min: 1, max: 10 },
                "Wheel notches for scroll. Default 3.",
            ),
            p(
                "duration",
                Number {
                    min: 0.0,
                    max: 10.0,
                },
                "Seconds for wait.",
            ),
            p(
                "repeat",
                Integer { min: 1, max: 100 },
                "For key: times to send it.",
            ),
            p(
                "scale",
                Number { min: 0.1, max: 1.0 },
                "Shrink the image (0.1 to 1); coordinates stay in points.",
            ),
            p(
                "marks",
                Boolean,
                "Number the interactive elements on the image and list their refs.",
            ),
            p(
                "save_to_disk",
                Boolean,
                "Also save the image as a file and give its path.",
            ),
            ACTION_SUMMARY,
            RETURN,
        ],
        annotations: ACT,
        milestone: 3,
    },
    ToolDef {
        name: "mac_batch",
        description: "Runs 1 to 25 tool calls in order, each checked like its own call; stops at an error, an Unverifiable result or a wait that timed out, but goes on after No change. Steps default to return none and the last step's full result is returned.",
        example: r#"{"actions":[{"name":"mac_set_value","input":{"ref":"m10","value":"Letter"}},{"name":"mac_press","input":{"ref":"m13"}}]}"#,
        params: &[req(
            "actions",
            Actions,
            "Steps to run in order, each {name, input}; stops at the first failure. Name familiar.<tool> runs that browser tool in this agent's Familiar session.",
        )],
        annotations: ACT,
        milestone: 2,
    },
];

/// Names of the tools this build ships.
pub const SHIPPED: &[&str] = &[
    "mac_context",
    "mac_open",
    "mac_read",
    "mac_find",
    "mac_get_text",
    "mac_press",
    "mac_set_value",
    "mac_type",
    "mac_key",
    "mac_menu",
    "mac_menu_list",
    "mac_window",
    "mac_quit",
    "mac_wait_for",
    "mac_computer",
    "mac_batch",
];

/// The definition of a tool by name.
pub fn find(name: &str) -> Option<&'static ToolDef> {
    TOOLS.iter().find(|t| t.name == name)
}

/// Parameters `tool` accepts but does not advertise in its schema
/// (DECISIONS 19 and 20): `takeover` on the acting tools and `activate` on
/// `mac_open` until M3 builds take-over, and the deprecated `list` on
/// `mac_menu` until M3. Validation accepts them so older clients do not
/// break; `tools/list`, the expected shape and the examples leave them out.
pub fn hidden_params(tool: &str) -> &'static [Param] {
    match tool {
        "mac_open" => &[ACTIVATE],
        "mac_menu" => &[LIST_ALIAS, TAKEOVER],
        "mac_press" | "mac_set_value" | "mac_type" | "mac_key" | "mac_window" | "mac_computer" => {
            &[TAKEOVER]
        }
        _ => &[],
    }
}

/// Enum values `tool`'s parameter `param` accepts but does not advertise:
/// mac_window's `focus`, which activates the app and so needs take-over
/// (M3); until then it answers `needs_takeover`, and a value that cannot
/// work only invites a wasted call (DECISIONS 20).
pub fn hidden_values(tool: &str, param: &str) -> &'static [&'static str] {
    match (tool, param) {
        ("mac_window", "action") => &["focus"],
        _ => &[],
    }
}

/// Whether `tools/list` advertises the take-over parameters (`takeover`,
/// `activate`, mac_window's `focus`): set by the app from its settings
/// (take-over not Never), off by default, so the helper's compiled list and
/// every other process keep them hidden.
static TAKEOVER_LISTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Lists (or hides) the take-over parameters in every later `tools/list`.
/// Returns the previous value, so the caller knows whether to send
/// `notifications/tools/list_changed`.
pub fn set_takeover_listed(on: bool) -> bool {
    TAKEOVER_LISTED.swap(on, std::sync::atomic::Ordering::SeqCst)
}

/// Whether the take-over parameters are listed now.
pub fn takeover_listed() -> bool {
    TAKEOVER_LISTED.load(std::sync::atomic::Ordering::SeqCst)
}

/// The hidden parameters `tool` advertises while take-over is listed:
/// `takeover` and `activate` (never the deprecated `list`).
fn listed_takeover_params(tool: &str) -> impl Iterator<Item = &'static Param> {
    hidden_params(tool)
        .iter()
        .filter(|p| p.name == "takeover" || p.name == "activate")
}

/// Every parameter `def` accepts: the advertised ones, then the hidden ones.
pub fn accepted_params(def: &ToolDef) -> impl Iterator<Item = &'static Param> {
    def.params.iter().chain(hidden_params(def.name))
}

fn param_schema(p: &Param) -> Value {
    let mut o = Map::new();
    match p.ty {
        ParamType::String => {
            o.insert("type".into(), json!("string"));
        }
        ParamType::Integer { min, max } => {
            o.insert("type".into(), json!("integer"));
            o.insert("minimum".into(), json!(min));
            o.insert("maximum".into(), json!(max));
        }
        ParamType::Number { min, max } => {
            o.insert("type".into(), json!("number"));
            o.insert("minimum".into(), json!(min));
            o.insert("maximum".into(), json!(max));
        }
        ParamType::Boolean => {
            o.insert("type".into(), json!("boolean"));
        }
        ParamType::Enum(values) => {
            o.insert("type".into(), json!("string"));
            o.insert("enum".into(), json!(values));
        }
        ParamType::StringOrList => {
            o.insert("type".into(), json!(["string", "array"]));
            o.insert("items".into(), json!({"type": "string"}));
        }
        ParamType::Scalar => {
            o.insert("type".into(), json!(["string", "number", "boolean"]));
        }
        ParamType::Numbers(n) => {
            o.insert("type".into(), json!("array"));
            o.insert("items".into(), json!({"type": "number"}));
            o.insert("minItems".into(), json!(n));
            o.insert("maxItems".into(), json!(n));
        }
        ParamType::Actions => {
            o.insert("type".into(), json!("array"));
            o.insert("minItems".into(), json!(1));
            o.insert("maxItems".into(), json!(25));
            o.insert(
                "items".into(),
                json!({"type": "object", "properties": {"name": {"type": "string"}, "input": {"type": "object"}}, "required": ["name"]}),
            );
        }
    }
    o.insert(
        "description".into(),
        json!(crate::os::localize(p.description)),
    );
    Value::Object(o)
}

/// The tool's `inputSchema`: a flat JSON Schema object, with the
/// take-over parameters when they are listed ([`takeover_listed`]).
pub fn schema_json(def: &ToolDef) -> Value {
    schema_json_for(def, takeover_listed())
}

/// [`schema_json`] with the take-over parameters listed or not.
pub fn schema_json_for(def: &ToolDef, takeover: bool) -> Value {
    let mut props = Map::new();
    for p in def.params {
        let mut schema = param_schema(p);
        if takeover {
            let more = hidden_values(def.name, p.name);
            if let Some(Value::Array(values)) = schema.get_mut("enum") {
                values.extend(more.iter().map(|v| json!(v)));
            }
        }
        props.insert(p.name.into(), schema);
    }
    if takeover {
        for p in listed_takeover_params(def.name) {
            props.insert(p.name.into(), param_schema(p));
        }
    }
    let required: Vec<&str> = def
        .params
        .iter()
        .filter(|p| p.required)
        .map(|p| p.name)
        .collect();
    let mut o = Map::new();
    o.insert("type".into(), json!("object"));
    o.insert("properties".into(), Value::Object(props));
    if !required.is_empty() {
        o.insert("required".into(), json!(required));
    }
    o.insert("additionalProperties".into(), json!(false));
    Value::Object(o)
}

/// The description shown to the model: the sentences plus the example.
pub fn full_description(def: &ToolDef) -> String {
    format!("{} Example: {}", def.description, def.example)
}

/// The description `tools/list` shows on `os`: localized, and on Linux
/// `mac_computer` says its screenshots are not available yet.
pub fn description_on(os: crate::os::Os, def: &ToolDef) -> String {
    let d = crate::os::localize_on(os, &full_description(def)).into_owned();
    if os == crate::os::Os::Linux && def.name == "mac_computer" {
        format!(
            "{} Screenshots and zoom are not available on Linux yet (they answer invalid_args); use refs from desktop_read.",
            d
        )
    } else {
        d
    }
}

/// The tool's entry in `tools/list`, with the take-over parameters when
/// they are listed ([`takeover_listed`]).
pub fn tool_json(def: &ToolDef) -> Value {
    tool_json_for(def, takeover_listed())
}

/// [`tool_json`] with the take-over parameters listed or not.
pub fn tool_json_for(def: &ToolDef, takeover: bool) -> Value {
    let mut ann = Map::new();
    ann.insert("readOnlyHint".into(), json!(def.annotations.read_only));
    if !def.annotations.read_only {
        ann.insert("destructiveHint".into(), json!(def.annotations.destructive));
    }
    json!({
        "name": crate::os::listed_tool(def.name),
        "description": description_on(crate::os::Os::CURRENT, def),
        "inputSchema": schema_json_for(def, takeover),
        "annotations": Value::Object(ann),
    })
}

/// Every shipped tool's entry, unfiltered: `{"tools": [...]}`.
pub fn all_tools_json() -> Value {
    json!({ "tools": TOOLS.iter().map(tool_json).collect::<Vec<_>>() })
}

/// A one-line description of the expected arguments, for `invalid_args`:
/// `{ref: string, action?: press|confirm|..., ...}`.
pub fn shape(def: &ToolDef) -> String {
    let parts: Vec<String> = def
        .params
        .iter()
        .map(|p| {
            let ty = match p.ty {
                ParamType::String => "string".to_string(),
                ParamType::Integer { min, max } => format!("integer {min} to {max}"),
                ParamType::Number { min, max } => format!("number {min} to {max}"),
                ParamType::Boolean => "boolean".to_string(),
                ParamType::Enum(v) => v.join("|"),
                ParamType::StringOrList => "string or array of strings".to_string(),
                ParamType::Scalar => "string, number or boolean".to_string(),
                ParamType::Actions => "array of {name, input}".to_string(),
                ParamType::Numbers(n) => format!("array of {n} numbers"),
            };
            format!("{}{}: {}", p.name, if p.required { "" } else { "?" }, ty)
        })
        .collect();
    format!("{{{}}}", parts.join(", "))
}

/// `Expected: <shape>` and `Example: <example>` lines for an `invalid_args` error.
pub fn expected_details(def: &ToolDef) -> String {
    expected_details_on(crate::os::Os::CURRENT, def)
}

/// [`expected_details`] for `os`: tool names in the example (the batch's
/// steps) are the ones `os` lists.
pub fn expected_details_on(os: crate::os::Os, def: &ToolDef) -> String {
    format!(
        "Expected: {}\nExample: {}",
        shape(def),
        crate::os::localize_on(os, def.example)
    )
}

// ---------------------------------------------------------------------------
// Typed arguments. Field names equal the table's parameter names; refs and
// windows stay strings so the engine can answer `browser_ref` and `stale_ref`.

/// `return`: what to report after acting.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReturnMode {
    #[default]
    Changes,
    #[serde(rename = "none")]
    Nothing,
    Tree,
}

/// What `mac_read` reads (M5): the whole window, or only a browser's page.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReadScope {
    #[default]
    Window,
    Page,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReadFilter {
    #[default]
    Auto,
    Interactive,
    All,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PressAction {
    #[default]
    Press,
    Confirm,
    Cancel,
    Pick,
    Open,
    ShowMenu,
    Increment,
    Decrement,
    ScrollTo,
    Raise,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SetMode {
    #[default]
    Replace,
    Insert,
    Append,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TypeMethod {
    #[default]
    Auto,
    Insert,
    Keys,
}

/// `mac_computer` actions ([`COMPUTER_ACTIONS`]).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ComputerAction {
    Screenshot,
    Zoom,
    LeftClick,
    RightClick,
    DoubleClick,
    TripleClick,
    Hover,
    LeftClickDrag,
    Scroll,
    Type,
    Key,
    Wait,
}

/// `scroll_direction`.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

/// A string, number or boolean.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(untagged)]
pub enum ScalarValue {
    Bool(bool),
    Number(f64),
    Text(String),
}

/// A menu path: one string with `>` or `/` separators, or a list of titles.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(untagged)]
pub enum MenuPath {
    One(String),
    Many(Vec<String>),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct ContextArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub displays: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct OpenArgs {
    pub app: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activate: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct ReadArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ReadScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<ReadFilter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chars: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_values: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct FindArgs {
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct GetTextArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub element: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chars: Option<u32>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct PressArgs {
    #[serde(rename = "ref")]
    pub element: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<PressAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_summary: Option<String>,
    #[serde(default, rename = "return", skip_serializing_if = "Option::is_none")]
    pub return_mode: Option<ReturnMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SetValueArgs {
    #[serde(rename = "ref")]
    pub element: String,
    pub value: ScalarValue,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SetMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submit: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_summary: Option<String>,
    #[serde(default, rename = "return", skip_serializing_if = "Option::is_none")]
    pub return_mode: Option<ReturnMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct TypeArgs {
    pub text: String,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub element: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<TypeMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_summary: Option<String>,
    #[serde(default, rename = "return", skip_serializing_if = "Option::is_none")]
    pub return_mode: Option<ReturnMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct KeyArgs {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub ref_: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_summary: Option<String>,
    #[serde(default, rename = "return", skip_serializing_if = "Option::is_none")]
    pub return_mode: Option<ReturnMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct MenuArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<MenuPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<bool>,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub element: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_summary: Option<String>,
    #[serde(default, rename = "return", skip_serializing_if = "Option::is_none")]
    pub return_mode: Option<ReturnMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct MenuListArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<MenuPath>,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub element: Option<String>,
}

/// `mac_window` actions.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WindowAction {
    Raise,
    Minimize,
    Restore,
    Close,
    Zoom,
    Fullscreen,
    Move,
    Resize,
    Focus,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WindowArgs {
    pub window: String,
    pub action: WindowAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_summary: Option<String>,
    #[serde(default, rename = "return", skip_serializing_if = "Option::is_none")]
    pub return_mode: Option<ReturnMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct QuitArgs {
    pub app: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_summary: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct WaitForArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_gone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_gone: Option<String>,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub watch_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_is: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_window: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_contains: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<f64>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ComputerArgs {
    pub action: ComputerAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub element: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinate: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_coordinate: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<[f64; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modifiers: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_direction: Option<ScrollDirection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_amount: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marks: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_to_disk: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_summary: Option<String>,
    #[serde(default, rename = "return", skip_serializing_if = "Option::is_none")]
    pub return_mode: Option<ReturnMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover: Option<bool>,
}

impl ComputerArgs {
    /// `action` on the element `r`, every other argument left out.
    pub fn for_ref(action: ComputerAction, r: &str) -> ComputerArgs {
        ComputerArgs {
            action,
            window: None,
            display: None,
            element: Some(r.to_string()),
            coordinate: None,
            screenshot_id: None,
            start_coordinate: None,
            region: None,
            text: None,
            modifiers: None,
            scroll_direction: None,
            scroll_amount: None,
            duration: None,
            repeat: None,
            scale: None,
            marks: None,
            save_to_disk: None,
            action_summary: None,
            return_mode: None,
            takeover: None,
        }
    }
}

/// One `mac_batch` step: a tool name and its arguments.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BatchItem {
    pub name: String,
    #[serde(default)]
    pub input: Value,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BatchArgs {
    pub actions: Vec<BatchItem>,
}

/// One planned `mac_batch` step (M5): a Mac tool call, or a tool of the
/// Familiar browser extension named `familiar.<tool>`, run through the
/// browser bridge in the agent's browser session with its input as given
/// (the extension checks it).
#[derive(Debug, Clone, PartialEq)]
// A batch holds at most 25 steps for one call: boxing the Mac call buys
// nothing worth the extra indirection.
#[allow(clippy::large_enum_variant)]
pub enum BatchStep {
    Mac(ToolCall),
    Browser { tool: String, input: Value },
}

impl BatchStep {
    /// The name the step was given (`mac_press`, `familiar.navigate`).
    pub fn name(&self) -> String {
        match self {
            BatchStep::Mac(c) => c.name().to_string(),
            BatchStep::Browser { tool, .. } => format!("{}{tool}", crate::bridge::BATCH_PREFIX),
        }
    }
}

/// Checks a `familiar.<tool>` item: the tool name, and an object input.
pub fn browser_step(step: &str, tool: &str, input: &Value) -> Result<BatchStep, ToolError> {
    if !crate::bridge::is_tool_name(tool) {
        return Err(ToolError::new(
            ErrorCode::InvalidArgs,
            format!(
                "{step}: {tool:?} is not a browser tool name; use familiar.<tool> with the familiar server's tool name, for example familiar.navigate."
            ),
        ));
    }
    let input = match input {
        Value::Null => Value::Object(Map::new()),
        v @ Value::Object(_) => v.clone(),
        _ => {
            return Err(ToolError::new(
                ErrorCode::InvalidArgs,
                format!("{step}: input must be an object with the browser tool's arguments."),
            ));
        }
    };
    Ok(BatchStep::Browser {
        tool: tool.to_string(),
        input,
    })
}

impl BatchArgs {
    /// The steps as [`BatchStep`]s: like [`BatchArgs::steps`], but an item
    /// named `familiar.<tool>` becomes a browser step.
    pub fn plan(&self) -> Result<Vec<BatchStep>, ToolError> {
        let n = self.actions.len();
        if !(1..=25).contains(&n)
            || !self
                .actions
                .iter()
                .any(|i| crate::bridge::batch_tool(&i.name).is_some())
        {
            return self
                .steps()
                .map(|v| v.into_iter().map(BatchStep::Mac).collect());
        }
        self.actions
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let step = format!("step {} ({})", i + 1, item.name);
                match crate::bridge::batch_tool(&item.name) {
                    Some(tool) => browser_step(&step, tool, &item.input),
                    None => BatchArgs {
                        actions: vec![item.clone()],
                    }
                    .steps()
                    .map(|mut v| BatchStep::Mac(v.remove(0)))
                    .map_err(|e| ToolError {
                        message: e
                            .message
                            .replacen("step 1 (", &format!("step {} (", i + 1), 1),
                        ..e
                    }),
                }
            })
            .collect()
    }

    /// The steps as calls: 1 to 25 of them, no nested `mac_batch`, each
    /// parsed strictly by its own tool. Errors are `invalid_args` naming the
    /// step (`step 2 (mac_press): ...`) with that tool's shape and example.
    pub fn steps(&self) -> Result<Vec<ToolCall>, ToolError> {
        let n = self.actions.len();
        if !(1..=25).contains(&n) {
            return Err(ToolError::new(
                ErrorCode::InvalidArgs,
                format!("{TOOL_PREFIX}batch takes 1 to 25 actions, not {n}."),
            )
            .with_details(expected_details(
                find("mac_batch").expect("mac_batch is in TOOLS"),
            )));
        }
        self.actions
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let step = format!("step {} ({})", i + 1, item.name);
                if crate::os::canonical_tool(&item.name) == Some("mac_batch") {
                    return Err(ToolError::new(
                        ErrorCode::InvalidArgs,
                        format!(
                            "{step}: a batch cannot contain {TOOL_PREFIX}batch; list its steps here instead."
                        ),
                    ));
                }
                ToolCall::parse(&item.name, item.input.clone()).map_err(|e| ToolError {
                    message: format!("{step}: {}", e.message),
                    ..e
                })
            })
            .collect()
    }
}

/// A validated call of one shipped tool.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolCall {
    Context(ContextArgs),
    Open(OpenArgs),
    Read(ReadArgs),
    Find(FindArgs),
    GetText(GetTextArgs),
    Press(PressArgs),
    SetValue(SetValueArgs),
    Type(TypeArgs),
    Key(KeyArgs),
    Menu(MenuArgs),
    MenuList(MenuListArgs),
    Window(WindowArgs),
    Quit(QuitArgs),
    WaitFor(WaitForArgs),
    Computer(ComputerArgs),
    Batch(BatchArgs),
}

impl ToolCall {
    /// The tool name.
    pub fn name(&self) -> &'static str {
        match self {
            ToolCall::Context(_) => "mac_context",
            ToolCall::Open(_) => "mac_open",
            ToolCall::Read(_) => "mac_read",
            ToolCall::Find(_) => "mac_find",
            ToolCall::GetText(_) => "mac_get_text",
            ToolCall::Press(_) => "mac_press",
            ToolCall::SetValue(_) => "mac_set_value",
            ToolCall::Type(_) => "mac_type",
            ToolCall::Key(_) => "mac_key",
            ToolCall::Menu(_) => "mac_menu",
            ToolCall::MenuList(_) => "mac_menu_list",
            ToolCall::Window(_) => "mac_window",
            ToolCall::Quit(_) => "mac_quit",
            ToolCall::WaitFor(_) => "mac_wait_for",
            ToolCall::Computer(_) => "mac_computer",
            ToolCall::Batch(_) => "mac_batch",
        }
    }

    /// The tool's definition.
    pub fn def(&self) -> &'static ToolDef {
        find(self.name()).expect("every ToolCall variant is in TOOLS")
    }

    /// Strict parse of already repaired arguments: unknown tools, unknown
    /// fields and wrong types are `invalid_args` with the expected shape and
    /// the example. Argument repair (JSON strings, "true", "12") is fm-mcp's job.
    pub fn parse(name: &str, args: Value) -> Result<ToolCall, ToolError> {
        // An alias (`desktop_read` on the Mac) parses as its table name.
        let name = crate::os::canonical_tool(name).unwrap_or(name);
        let Some(def) = find(name) else {
            return Err(ToolError::new(
                ErrorCode::InvalidArgs,
                format!("there is no tool named {name:?}."),
            )
            .with_details(format!(
                "Tools: {}",
                SHIPPED
                    .iter()
                    .map(|t| crate::os::listed_tool(t))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        };
        let args = match args {
            Value::Null => Value::Object(Map::new()),
            v => v,
        };
        fn de<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, serde_json::Error> {
            serde_json::from_value(v)
        }
        let r = match name {
            "mac_context" => de(args).map(ToolCall::Context),
            "mac_open" => de(args).map(ToolCall::Open),
            "mac_read" => de(args).map(ToolCall::Read),
            "mac_find" => de(args).map(ToolCall::Find),
            "mac_get_text" => de(args).map(ToolCall::GetText),
            "mac_press" => de(args).map(ToolCall::Press),
            "mac_set_value" => de(args).map(ToolCall::SetValue),
            "mac_type" => de(args).map(ToolCall::Type),
            "mac_key" => de(args).map(ToolCall::Key),
            "mac_menu" => de(args).map(ToolCall::Menu),
            "mac_menu_list" => de(args).map(ToolCall::MenuList),
            "mac_window" => de(args).map(ToolCall::Window),
            "mac_quit" => de(args).map(ToolCall::Quit),
            "mac_wait_for" => de(args).map(ToolCall::WaitFor),
            "mac_computer" => de(args).map(ToolCall::Computer),
            "mac_batch" => de(args).map(ToolCall::Batch),
            _ => unreachable!("find() only returns shipped tools"),
        };
        r.map_err(|e| {
            ToolError::new(
                ErrorCode::InvalidArgs,
                format!("{name} arguments do not match its schema: {e}."),
            )
            .with_details(expected_details(def))
        })
    }

    /// The arguments as JSON (for the audit and the retry line of `needs_takeover`).
    pub fn args_json(&self) -> Value {
        let r = match self {
            ToolCall::Context(a) => serde_json::to_value(a),
            ToolCall::Open(a) => serde_json::to_value(a),
            ToolCall::Read(a) => serde_json::to_value(a),
            ToolCall::Find(a) => serde_json::to_value(a),
            ToolCall::GetText(a) => serde_json::to_value(a),
            ToolCall::Press(a) => serde_json::to_value(a),
            ToolCall::SetValue(a) => serde_json::to_value(a),
            ToolCall::Type(a) => serde_json::to_value(a),
            ToolCall::Key(a) => serde_json::to_value(a),
            ToolCall::Menu(a) => serde_json::to_value(a),
            ToolCall::MenuList(a) => serde_json::to_value(a),
            ToolCall::Window(a) => serde_json::to_value(a),
            ToolCall::Quit(a) => serde_json::to_value(a),
            ToolCall::WaitFor(a) => serde_json::to_value(a),
            ToolCall::Computer(a) => serde_json::to_value(a),
            ToolCall::Batch(a) => serde_json::to_value(a),
        };
        r.expect("typed args always serialize")
    }

    /// `action_summary` of an acting tool.
    pub fn action_summary(&self) -> Option<&str> {
        match self {
            ToolCall::Press(a) => a.action_summary.as_deref(),
            ToolCall::SetValue(a) => a.action_summary.as_deref(),
            ToolCall::Type(a) => a.action_summary.as_deref(),
            ToolCall::Key(a) => a.action_summary.as_deref(),
            ToolCall::Menu(a) => a.action_summary.as_deref(),
            ToolCall::Window(a) => a.action_summary.as_deref(),
            ToolCall::Quit(a) => a.action_summary.as_deref(),
            ToolCall::Computer(a) => a.action_summary.as_deref(),
            _ => None,
        }
    }

    /// `takeover` of an acting tool (false when absent).
    pub fn takeover(&self) -> bool {
        let t = match self {
            ToolCall::Press(a) => a.takeover,
            ToolCall::SetValue(a) => a.takeover,
            ToolCall::Type(a) => a.takeover,
            ToolCall::Key(a) => a.takeover,
            ToolCall::Menu(a) => a.takeover,
            ToolCall::Window(a) => a.takeover,
            ToolCall::Computer(a) => a.takeover,
            _ => None,
        };
        t.unwrap_or(false)
    }

    /// `return` of an acting tool (changes when absent).
    pub fn return_mode(&self) -> ReturnMode {
        let r = match self {
            ToolCall::Press(a) => a.return_mode,
            ToolCall::SetValue(a) => a.return_mode,
            ToolCall::Type(a) => a.return_mode,
            ToolCall::Key(a) => a.return_mode,
            ToolCall::Menu(a) => a.return_mode,
            ToolCall::Window(a) => a.return_mode,
            ToolCall::Computer(a) => a.return_mode,
            _ => None,
        };
        r.unwrap_or_default()
    }

    /// The call as one line, `mac_press {"ref":"m13","takeover":true}`.
    pub fn to_call_line(&self) -> String {
        format!("{} {}", self.name(), self.args_json())
    }

    /// The same call with `takeover: true`, for the retry line of
    /// `needs_takeover`; `None` for a tool without `takeover`.
    pub fn with_takeover(&self) -> Option<ToolCall> {
        let mut c = self.clone();
        let t = match &mut c {
            ToolCall::Press(a) => &mut a.takeover,
            ToolCall::SetValue(a) => &mut a.takeover,
            ToolCall::Type(a) => &mut a.takeover,
            ToolCall::Key(a) => &mut a.takeover,
            ToolCall::Menu(a) => &mut a.takeover,
            ToolCall::Window(a) => &mut a.takeover,
            ToolCall::Computer(a) => &mut a.takeover,
            _ => return None,
        };
        *t = Some(true);
        Some(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(p: &Param) -> Value {
        match p.ty {
            ParamType::String | ParamType::StringOrList | ParamType::Scalar => json!("x"),
            ParamType::Integer { min, .. } => json!(min),
            ParamType::Number { max, .. } => json!(max),
            ParamType::Boolean => json!(true),
            ParamType::Enum(v) => json!(v[0]),
            ParamType::Actions => json!([{"name": "mac_context", "input": {}}]),
            ParamType::Numbers(n) => json!(vec![1.0; n]),
        }
    }

    /// Whether `text` names a shipped tool by its Mac name.
    fn names_a_mac_tool(text: &str) -> bool {
        SHIPPED.iter().any(|t| {
            text.match_indices(t).any(|(i, _)| {
                let after = text[i + t.len()..].chars().next();
                !after.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            })
        })
    }

    #[test]
    fn on_linux_no_description_or_next_step_names_a_mac_tool() {
        use crate::os::{Os, localize_on};
        for def in TOOLS {
            let full = full_description(def);
            let d = localize_on(Os::Linux, &full);
            assert!(!names_a_mac_tool(&d), "{}: {d}", def.name);
            assert!(!d.contains("Familiar for Mac"), "{}: {d}", def.name);
            for p in def.params {
                let d = localize_on(Os::Linux, p.description);
                assert!(!names_a_mac_tool(&d), "{}.{}: {d}", def.name, p.name);
            }
        }
        for c in crate::errors::ErrorCode::ALL {
            let n = localize_on(Os::Linux, c.next_step());
            assert!(!names_a_mac_tool(&n), "{c}: {n}");
            assert!(!n.contains("Familiar for Mac"), "{c}: {n}");
            assert!(!n.contains("the Mac"), "{c}: {n}");
        }
        // The expected shape of an invalid_args error, the batch example
        // included, and the computer tool's description.
        for def in TOOLS {
            let d = expected_details_on(Os::Linux, def);
            assert!(!names_a_mac_tool(&d), "{}: {d}", def.name);
            let d = description_on(Os::Linux, def);
            assert!(!names_a_mac_tool(&d), "{}: {d}", def.name);
        }
        let d = description_on(Os::Linux, find("mac_computer").unwrap());
        assert!(
            d.contains("Screenshots and zoom are not available on Linux yet"),
            "{d}"
        );
        assert_eq!(
            description_on(Os::Mac, find("mac_computer").unwrap()),
            full_description(find("mac_computer").unwrap())
        );
    }

    #[test]
    fn shipped_list_matches_the_table_and_m1() {
        let names: Vec<&str> = TOOLS.iter().map(|t| t.name).collect();
        assert_eq!(names, SHIPPED);
        assert_eq!(TOOLS.len(), SHIPPED.len());
        assert!(TOOLS.iter().all(|t| t.milestone <= 3));
    }

    #[test]
    fn names_start_with_mac_and_params_are_unique() {
        for t in TOOLS {
            assert!(t.name.starts_with("mac_"), "{}", t.name);
            let mut seen = std::collections::HashSet::new();
            for p in t.params {
                assert!(seen.insert(p.name), "{} repeats {}", t.name, p.name);
            }
        }
    }

    #[test]
    fn schemas_are_flat() {
        for t in TOOLS {
            let s = schema_json(t);
            assert_eq!(s["type"], "object");
            assert_eq!(s["additionalProperties"], false);
            for (name, prop) in s["properties"].as_object().unwrap() {
                // The one exception: mac_batch.actions items are {name, input}.
                if t.name == "mac_batch" && name == "actions" {
                    assert_eq!(prop["items"]["type"], "object");
                    continue;
                }
                assert!(prop.get("properties").is_none(), "{}.{name} nests", t.name);
                let types: Vec<&str> = match &prop["type"] {
                    Value::String(s) => vec![s.as_str()],
                    Value::Array(a) => a.iter().map(|v| v.as_str().unwrap()).collect(),
                    other => panic!("{}.{name} type {other}", t.name),
                };
                assert!(!types.contains(&"object"), "{}.{name} is an object", t.name);
                if types.contains(&"array") {
                    // Strings (menu paths), or a fixed count of numbers
                    // (coordinates and regions, M3).
                    let numbers =
                        prop["items"]["type"] == "number" && prop["minItems"] == prop["maxItems"];
                    assert!(
                        prop["items"]["type"] == "string" || numbers,
                        "{}.{name}",
                        t.name
                    );
                }
            }
        }
    }

    #[test]
    fn schema_budget_under_6000_tokens() {
        let bytes: usize = TOOLS
            .iter()
            .map(|t| serde_json::to_string(&tool_json(t)).unwrap().len())
            .sum();
        let tokens = bytes / 4;
        assert!(tokens < 6000, "{tokens} tokens");
    }

    #[test]
    fn descriptions_are_short_with_one_example_and_no_em_dash() {
        for t in TOOLS {
            let sentences = t.description.matches(". ").count() + 1;
            assert!(sentences <= 2, "{} has {sentences} sentences", t.name);
            assert!(t.description.ends_with('.'), "{}", t.name);
            let full = full_description(t);
            assert_eq!(full.matches("Example: ").count(), 1);
            for text in std::iter::once(full.as_str()).chain(t.params.iter().map(|p| p.description))
            {
                assert!(!text.contains('\u{2014}'), "{} has an em dash", t.name);
            }
        }
        assert!(!INSTRUCTIONS.contains('\u{2014}'));
        assert_eq!(instructions_on(crate::os::Os::Mac), INSTRUCTIONS);
        let linux = instructions_on(crate::os::Os::Linux);
        assert!(
            linux.starts_with("Familiar for Linux operates desktop apps"),
            "{linux}"
        );
        assert!(!linux.contains("mac_"), "{linux}");
        assert!(
            linux.contains("Screenshots are not available on Linux yet"),
            "{linux}"
        );
        assert!(!linux.contains("takes a screenshot"), "{linux}");
        assert!(INSTRUCTIONS.starts_with("Familiar for Mac operates Mac apps in the background"));
    }

    #[test]
    fn every_example_parses_into_its_struct() {
        for t in TOOLS {
            let v: Value = serde_json::from_str(t.example).unwrap();
            let call = ToolCall::parse(t.name, v.clone())
                .unwrap_or_else(|e| panic!("{} example: {}", t.name, e.render()));
            assert_eq!(call.name(), t.name);
            let again = ToolCall::parse(t.name, call.args_json()).unwrap();
            assert_eq!(again, call, "{} example round trips", t.name);
        }
    }

    #[test]
    fn table_and_structs_agree_on_every_parameter() {
        for t in TOOLS {
            // All parameters set, hidden ones too: the struct must accept
            // every name the table accepts.
            let all: Map<String, Value> = accepted_params(t)
                .map(|p| (p.name.to_string(), sample(p)))
                .collect();
            ToolCall::parse(t.name, Value::Object(all.clone()))
                .unwrap_or_else(|e| panic!("{} with every param: {}", t.name, e.render()));
            // Only required parameters: optional ones really are optional.
            let required: Map<String, Value> = t
                .params
                .iter()
                .filter(|p| p.required)
                .map(|p| (p.name.to_string(), sample(p)))
                .collect();
            ToolCall::parse(t.name, Value::Object(required.clone()))
                .unwrap_or_else(|e| panic!("{} with required params: {}", t.name, e.render()));
            // Each required parameter really is required.
            for p in t.params.iter().filter(|p| p.required) {
                let mut missing = required.clone();
                missing.remove(p.name);
                assert!(
                    ToolCall::parse(t.name, Value::Object(missing)).is_err(),
                    "{} accepts a call without {}",
                    t.name,
                    p.name
                );
            }
            // Unknown fields are refused.
            let mut extra = all;
            extra.insert("bogus".into(), json!(1));
            assert!(ToolCall::parse(t.name, Value::Object(extra)).is_err());
        }
    }

    #[test]
    fn m1_parameter_limits() {
        let read = find("mac_read").unwrap();
        // M2 read-quality adds diff, offset and limit; M5 adds scope.
        for present in ["diff", "offset", "limit", "scope"] {
            assert!(
                read.params.iter().any(|p| p.name == present),
                "mac_read lacks {present}"
            );
        }
        let ctx = find("mac_context").unwrap();
        assert!(ctx.params.iter().any(|p| p.name == "displays"));
        let ty = find("mac_type").unwrap();
        let method = ty.params.iter().find(|p| p.name == "method").unwrap();
        assert_eq!(method.ty, ParamType::Enum(&["auto", "insert", "keys"]));
        let comp = find("mac_computer").unwrap();
        let action = comp.params.iter().find(|p| p.name == "action").unwrap();
        assert_eq!(action.ty, ParamType::Enum(COMPUTER_ACTIONS));
        assert!(comp.params.iter().any(|p| p.name == "ref" && !p.required));
        let coord = comp.params.iter().find(|p| p.name == "coordinate").unwrap();
        assert_eq!(coord.ty, ParamType::Numbers(2));
        for t in TOOLS
            .iter()
            // App-level tools: mac_open launches, mac_quit quits (neither
            // acts on a window, so neither has return or takeover).
            .filter(|t| {
                !t.annotations.read_only && !["mac_open", "mac_quit", "mac_batch"].contains(&t.name)
            })
        {
            for common in ["action_summary", "return"] {
                assert!(
                    t.params.iter().any(|p| p.name == common),
                    "{} lacks {common}",
                    t.name
                );
            }
            // takeover is accepted but not advertised until M3.
            assert!(
                hidden_params(t.name).iter().any(|p| p.name == "takeover"),
                "{} does not accept takeover",
                t.name
            );
        }
    }

    #[test]
    fn takeover_activate_and_list_are_accepted_but_not_advertised() {
        // DECISIONS 20: no schema offers takeover or activate until M3;
        // DECISIONS 19: mac_menu no longer offers list.
        for t in TOOLS {
            let s = schema_json_for(t, false);
            for hidden in ["takeover", "activate"] {
                assert!(s["properties"].get(hidden).is_none(), "{}.{hidden}", t.name);
                assert!(!shape(t).contains(hidden), "{} shape", t.name);
                assert!(!t.example.contains(hidden), "{} example", t.name);
            }
            // A hidden parameter is never also advertised.
            for h in hidden_params(t.name) {
                assert!(
                    t.params.iter().all(|p| p.name != h.name),
                    "{}.{} is both",
                    t.name,
                    h.name
                );
            }
        }
        let menu = schema_json(find("mac_menu").unwrap());
        assert!(menu["properties"].get("list").is_none());
        // Old clients still parse.
        for (tool, args) in [
            ("mac_press", json!({"ref": "m1", "takeover": false})),
            (
                "mac_window",
                json!({"window": "w1", "action": "raise", "takeover": true}),
            ),
            ("mac_open", json!({"app": "TextEdit", "activate": true})),
            (
                "mac_menu",
                json!({"app": "TextEdit", "list": true, "takeover": true}),
            ),
        ] {
            ToolCall::parse(tool, args.clone())
                .unwrap_or_else(|e| panic!("{tool} {args}: {}", e.render()));
        }
        // Read-only tools and mac_batch take neither.
        assert!(hidden_params("mac_menu_list").is_empty());
        assert!(hidden_params("mac_batch").is_empty());
        assert!(
            ToolCall::parse("mac_menu_list", json!({"app": "TextEdit", "list": true})).is_err()
        );
    }

    #[test]
    fn takeover_parameters_are_listed_only_when_take_over_is_on() {
        // M3: listed while take-over is on in settings, hidden otherwise
        // (DECISIONS 20). The explicit form keeps this test off the global.
        let press = find("mac_press").unwrap();
        let off = schema_json_for(press, false);
        assert!(off["properties"].get("takeover").is_none());
        let on = schema_json_for(press, true);
        assert_eq!(on["properties"]["takeover"]["type"], "boolean");
        let open = schema_json_for(find("mac_open").unwrap(), true);
        assert_eq!(open["properties"]["activate"]["type"], "boolean");
        let window = schema_json_for(find("mac_window").unwrap(), true);
        let actions = window["properties"]["action"]["enum"].as_array().unwrap();
        assert!(actions.iter().any(|v| v == "focus"), "{window}");
        let window_off = schema_json_for(find("mac_window").unwrap(), false);
        assert!(!window_off.to_string().contains("focus"));
        // The deprecated list alias never comes back.
        let menu = schema_json_for(find("mac_menu").unwrap(), true);
        assert!(menu["properties"].get("list").is_none());
        assert!(menu["properties"].get("takeover").is_some());
        // Read-only tools never get it.
        let read = schema_json_for(find("mac_read").unwrap(), true);
        assert!(read["properties"].get("takeover").is_none());
        assert!(
            !tool_json_for(press, false)
                .to_string()
                .contains("\"takeover\"")
        );
        assert!(
            tool_json_for(press, true)
                .to_string()
                .contains("\"takeover\"")
        );
        // The retry form of a call.
        let c = ToolCall::parse("mac_press", json!({"ref": "m1"})).unwrap();
        assert!(c.with_takeover().unwrap().takeover());
        let r = ToolCall::parse("mac_read", json!({})).unwrap();
        assert!(r.with_takeover().is_none());
    }

    #[test]
    fn menu_listing_is_its_own_read_only_tool() {
        // DECISIONS 19: mac_menu alone carries destructiveHint.
        let list = tool_json(find("mac_menu_list").unwrap());
        assert_eq!(list["annotations"]["readOnlyHint"], true);
        assert!(list["annotations"].get("destructiveHint").is_none());
        let menu = tool_json(find("mac_menu").unwrap());
        assert_eq!(menu["annotations"]["readOnlyHint"], false);
        assert_eq!(menu["annotations"]["destructiveHint"], true);
        assert!(
            menu["description"]
                .as_str()
                .unwrap()
                .contains("mac_menu_list")
        );
        let i = SHIPPED.iter().position(|n| *n == "mac_menu").unwrap();
        assert_eq!(SHIPPED[i + 1], "mac_menu_list");
        let c = ToolCall::parse(
            "mac_menu_list",
            json!({"app": "TextEdit", "path": ["Format", "Font"]}),
        )
        .unwrap();
        assert_eq!(c.name(), "mac_menu_list");
        assert_eq!(c.action_summary(), None);
        assert!(!c.takeover());
        let ToolCall::MenuList(a) = &c else { panic!() };
        assert_eq!(
            a.path,
            Some(MenuPath::Many(vec!["Format".into(), "Font".into()]))
        );
    }

    #[test]
    fn invalid_args_show_shape_and_example() {
        let e = ToolCall::parse("mac_press", json!({"ref": 13})).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgs);
        let d = e.details.unwrap();
        assert!(
            d.starts_with("Expected: {ref: string, action?: press|confirm|"),
            "{d}"
        );
        assert!(d.ends_with(r#"Example: {"ref":"m13","action_summary":"Saves the letter"}"#));
        let e = ToolCall::parse("mac_click", json!({})).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgs);
    }

    #[test]
    fn annotations_and_common_accessors() {
        let ctx = tool_json(find("mac_context").unwrap());
        assert_eq!(ctx["annotations"]["readOnlyHint"], true);
        assert!(ctx["annotations"].get("destructiveHint").is_none());
        let press = tool_json(find("mac_press").unwrap());
        assert_eq!(press["annotations"]["destructiveHint"], true);
        let c = ToolCall::parse(
            "mac_press",
            json!({"ref":"m1","takeover":true,"return":"none"}),
        )
        .unwrap();
        assert!(c.takeover());
        assert_eq!(c.return_mode(), ReturnMode::Nothing);
        assert_eq!(
            c.to_call_line(),
            r#"mac_press {"ref":"m1","return":"none","takeover":true}"#
        );
        let r = ToolCall::parse("mac_read", Value::Null).unwrap();
        assert_eq!(r.return_mode(), ReturnMode::Changes);
        assert!(!r.takeover());
        assert_eq!(
            all_tools_json()["tools"].as_array().unwrap().len(),
            SHIPPED.len()
        );
    }

    fn batch(items: Vec<Value>) -> BatchArgs {
        let ToolCall::Batch(b) = ToolCall::parse("mac_batch", json!({ "actions": items })).unwrap()
        else {
            panic!()
        };
        b
    }

    #[test]
    fn batch_example_parses_into_steps() {
        let def = find("mac_batch").unwrap();
        let call =
            ToolCall::parse("mac_batch", serde_json::from_str(def.example).unwrap()).unwrap();
        let ToolCall::Batch(b) = &call else { panic!() };
        let steps = b.steps().unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].name(), "mac_set_value");
        assert_eq!(steps[1].name(), "mac_press");
        assert_eq!(call.action_summary(), None);
        assert!(!call.takeover());
        assert_eq!(call.return_mode(), ReturnMode::Changes);
        assert_eq!(def.milestone, 2);
        assert_eq!(TOOLS.last().unwrap().name, "mac_batch");
        assert_eq!(*SHIPPED.last().unwrap(), "mac_batch");
    }

    #[test]
    fn batch_steps_reject_counts_nesting_and_bad_steps() {
        let one = json!({"name": "mac_context", "input": {}});
        let e = batch(vec![]).steps().unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgs);
        assert!(
            e.message.contains("1 to 25 actions, not 0"),
            "{}",
            e.message
        );
        assert!(
            e.details
                .unwrap()
                .starts_with("Expected: {actions: array of {name, input}}")
        );
        assert_eq!(batch(vec![one.clone(); 25]).steps().unwrap().len(), 25);
        let e = batch(vec![one.clone(); 26]).steps().unwrap_err();
        assert!(e.message.contains("not 26"), "{}", e.message);
        let nested = json!({"name": "mac_batch", "input": {"actions": [one.clone()]}});
        let e = batch(vec![one.clone(), nested]).steps().unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgs);
        assert!(
            e.message.starts_with("step 2 (mac_batch): "),
            "{}",
            e.message
        );
        let bad = json!({"name": "mac_press", "input": {"ref": 13}});
        let e = batch(vec![one.clone(), bad]).steps().unwrap_err();
        assert!(
            e.message.starts_with("step 2 (mac_press): "),
            "{}",
            e.message
        );
        assert!(e.details.unwrap().starts_with("Expected: {ref: string"));
        let e = batch(vec![json!({"name": "mac_click"})])
            .steps()
            .unwrap_err();
        assert!(
            e.message
                .starts_with("step 1 (mac_click): there is no tool"),
            "{}",
            e.message
        );
        // An item without input is a call with no arguments.
        assert!(matches!(
            batch(vec![json!({"name": "mac_context"})]).steps().unwrap()[0],
            ToolCall::Context(_)
        ));
        // Items are {name, input} only.
        assert!(
            ToolCall::parse(
                "mac_batch",
                json!({"actions": [{"name": "mac_press", "ref": "m3"}]})
            )
            .is_err()
        );
    }

    #[test]
    fn batch_schema_nests_only_its_items() {
        let s = schema_json(find("mac_batch").unwrap());
        assert_eq!(
            s["properties"]["actions"],
            json!({
                "type": "array",
                "minItems": 1,
                "maxItems": 25,
                "items": {
                    "type": "object",
                    "properties": {"name": {"type": "string"}, "input": {"type": "object"}},
                    "required": ["name"]
                },
                "description": "Steps to run in order, each {name, input}; stops at the first failure. Name familiar.<tool> runs that browser tool in this agent's Familiar session."
            })
        );
        assert_eq!(s["required"], json!(["actions"]));
        let bytes = serde_json::to_string(&tool_json(find("mac_batch").unwrap()))
            .unwrap()
            .len();
        assert!(bytes <= 1300, "mac_batch adds {bytes} bytes");
    }
}
