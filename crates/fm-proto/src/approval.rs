//! Approvals (M4, DESIGN 11.2, 11.4, 11.5; DECISIONS provisional "M3 and M4
//! build packages" 3): which calls an ask mode asks for, and the request and
//! answer a prompt carries. Pure: the app decides with these and shows the
//! native panel; nothing here talks to a person.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::text::normalize_title;
use crate::tools::{ComputerAction, MenuPath, ToolCall, WindowAction};

/// The take-over gate (DESIGN 11.2, DECISIONS 11). Ordered from loosest to
/// strictest. The take-over package reads it through
/// [`crate::handler::Refusals::takeover_gate`].
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "snake_case")]
pub enum TakeoverGate {
    /// Take the real mouse and keyboard at once, with the indicator.
    #[default]
    Allowed,
    /// Ask before each take-over (one prompt per call or batch).
    AskFirst,
    /// Never: a step that needs take-over answers `needs_takeover`.
    Never,
}

/// What a call does to an app, for the ask modes.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AskKind {
    /// Reads the app (trees, text, menus listed, waits).
    Read,
    /// Acts on the app (press, type, menus, windows, open, quit).
    Act,
    /// A screenshot or zoom of the app's window or a display.
    Screenshot,
}

/// Why a call always asks in an ask mode, even for an approved app
/// (DESIGN 11.4, last line).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AlwaysAsk {
    /// `mac_window` close.
    CloseWindow,
    /// `mac_quit`.
    Quit,
    /// A menu item titled Delete, Erase, Empty Trash or Quit (or a
    /// localised form).
    MenuItem { title: String },
    /// A key chord that quits, closes or deletes (`cmd+q`, `cmd+w`,
    /// `cmd+delete`, `shift+cmd+delete`, `opt+cmd+esc`): the same menu
    /// item by its shortcut.
    Shortcut { keys: String, what: String },
}

impl AlwaysAsk {
    /// In words, for the prompt.
    pub fn words(&self) -> String {
        match self {
            AlwaysAsk::CloseWindow => "closes a window".into(),
            AlwaysAsk::Quit => "quits the app".into(),
            AlwaysAsk::MenuItem { title } => format!("chooses the menu item {title:?}"),
            AlwaysAsk::Shortcut { keys, what } => format!("presses {keys} ({what})"),
        }
    }
}

/// How a call is judged by the ask modes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallClass {
    pub kind: AskKind,
    /// Set when the call always asks in an ask mode.
    pub always: Option<AlwaysAsk>,
    /// The call touches no single app (`mac_context`, `mac_batch` itself,
    /// `mac_computer` wait): no ask mode asks for it.
    pub app_free: bool,
}

/// Menu item titles that always ask (DESIGN 11.4), normalised, with a few
/// localised forms. A title matches when it equals one of these or starts
/// with one followed by a space (`Quit TextEdit`, `Delete 3 Items`).
pub const ALWAYS_ASK_MENU_TITLES: &[&str] = &[
    "delete",
    "erase",
    "empty trash",
    "empty bin",
    "quit",
    "move to trash",
    "move to bin",
    // German, French, Spanish, Italian, Dutch.
    "loschen",
    "loeschen",
    "papierkorb entleeren",
    "beenden",
    "supprimer",
    "effacer",
    "vider la corbeille",
    "quitter",
    "eliminar",
    "borrar",
    "vaciar la papelera",
    "salir",
    "elimina",
    "cancella",
    "svuota il cestino",
    "esci",
    "verwijder",
    "wissen",
    "prullenmand legen",
];

/// Whether a menu item title always asks.
pub fn is_always_ask_title(title: &str) -> bool {
    let t = fold(&normalize_title(title));
    let t = t.trim_end_matches('.').trim_end_matches('\u{2026}').trim();
    ALWAYS_ASK_MENU_TITLES.iter().any(|w| {
        t == *w
            || t.strip_prefix(w)
                .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('\u{2026}'))
    })
}

/// Lower case without the accents the table leaves out (`Löschen` reads as
/// `loschen`).
fn fold(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'ä' | 'à' | 'á' | 'â' => 'a',
            'ö' | 'ó' | 'ò' | 'ô' => 'o',
            'ü' | 'ú' | 'ù' | 'û' => 'u',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            other => other,
        })
        .collect::<String>()
        .to_lowercase()
}

/// The last item of a menu path (`File > Delete` is `Delete`).
pub fn last_menu_item(path: &MenuPath) -> Option<String> {
    let parts: Vec<String> = match path {
        MenuPath::One(s) if s.contains('>') => s.split('>').map(String::from).collect(),
        MenuPath::One(s) if s.contains('/') => s.split('/').map(String::from).collect(),
        MenuPath::One(s) => vec![s.clone()],
        MenuPath::Many(v) => v.clone(),
    };
    parts
        .into_iter()
        .map(|p| p.trim().to_string())
        .rfind(|p| !p.is_empty())
}

/// How the ask modes judge `call`.
pub fn classify(call: &ToolCall) -> CallClass {
    let kind = if call.def().annotations.read_only {
        AskKind::Read
    } else {
        AskKind::Act
    };
    let mut c = CallClass {
        kind,
        always: None,
        app_free: false,
    };
    match call {
        ToolCall::Context(_) | ToolCall::Batch(_) => c.app_free = true,
        ToolCall::Quit(_) => c.always = Some(AlwaysAsk::Quit),
        ToolCall::Window(a) if a.action == WindowAction::Close => {
            c.always = Some(AlwaysAsk::CloseWindow)
        }
        ToolCall::Menu(a) => {
            if let Some(title) = a.path.as_ref().and_then(last_menu_item)
                && is_always_ask_title(&title)
            {
                c.always = Some(AlwaysAsk::MenuItem { title });
            }
        }
        ToolCall::Key(a) => c.always = always_ask_keys(&a.text),
        ToolCall::Computer(a) => match a.action {
            ComputerAction::Screenshot | ComputerAction::Zoom => c.kind = AskKind::Screenshot,
            ComputerAction::Wait => {
                c.kind = AskKind::Read;
                c.app_free = true;
            }
            ComputerAction::Key => {
                c.kind = AskKind::Act;
                c.always = a.text.as_deref().and_then(always_ask_keys);
            }
            _ => c.kind = AskKind::Act,
        },
        _ => {}
    }
    c
}

/// The first chord of `mac_key` text (chords separated by spaces, each
/// modifiers and a key joined by `+`) that quits, closes or deletes, as an
/// [`AlwaysAsk::Shortcut`]. Text that does not parse is left to the
/// engine, which refuses it.
pub fn always_ask_keys(text: &str) -> Option<AlwaysAsk> {
    text.split_whitespace().find_map(|token| {
        let (mods, key) = split_chord(token)?;
        let cmd = mods.iter().any(|m| m == "cmd");
        let opt = mods.iter().any(|m| m == "opt");
        let what = match key.as_str() {
            "q" if cmd => "quits the app",
            "w" if cmd => "closes a window",
            "delete" | "forwarddelete" if cmd => "deletes, or empties the Trash in Finder",
            "escape" if cmd && opt => "opens Force Quit",
            _ => return None,
        };
        Some(AlwaysAsk::Shortcut {
            keys: token.to_string(),
            what: what.to_string(),
        })
    })
}

/// A chord's modifiers (canonical: cmd, ctrl, opt, shift, fn) and key
/// (lower case, aliases folded: backspace is delete, esc is escape), the way
/// `mac_key` reads it. `None` when a modifier is unknown.
fn split_chord(token: &str) -> Option<(Vec<String>, String)> {
    let (mods, key) = if token == "+" {
        ("", "+")
    } else if let Some(m) = token.strip_suffix("++") {
        (m, "+")
    } else {
        match token.rfind('+') {
            Some(i) => (&token[..i], &token[i + 1..]),
            None => ("", token),
        }
    };
    let mut out = Vec::new();
    for m in mods.split('+').filter(|m| !m.is_empty()) {
        let canon = match m.to_ascii_lowercase().as_str() {
            "cmd" | "command" => "cmd",
            "ctrl" | "control" => "ctrl",
            "opt" | "option" | "alt" => "opt",
            "shift" => "shift",
            "fn" => "fn",
            _ => return None,
        };
        out.push(canon.to_string());
    }
    let key = match key.to_ascii_lowercase().as_str() {
        "backspace" => "delete".to_string(),
        "esc" => "escape".to_string(),
        k => k.to_string(),
    };
    Some((out, key))
}

/// The element a ref names, as the session last read it (role, subrole and
/// title), so a ref to a dangerous menu item or a close button asks like
/// the menu path or `mac_window` close would.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AimedElement {
    /// `AXMenuItem`.
    pub ax_role: String,
    /// `AXCloseButton`.
    pub subrole: Option<String>,
    /// The title as read.
    pub name: String,
    /// `menu item "Delete"`, for the prompt.
    pub label: String,
}

impl AimedElement {
    /// Whether acting on this element always asks (DESIGN 11.4): a menu
    /// item with a title from the table, or a window's close button.
    pub fn always_ask(&self) -> Option<AlwaysAsk> {
        if self.subrole.as_deref() == Some("AXCloseButton") {
            return Some(AlwaysAsk::CloseWindow);
        }
        if matches!(self.ax_role.as_str(), "AXMenuItem" | "AXMenuBarItem")
            && is_always_ask_title(&self.name)
        {
            return Some(AlwaysAsk::MenuItem {
                title: self.name.clone(),
            });
        }
        None
    }

    /// Whether the element is a password field.
    pub fn is_secure(&self) -> bool {
        self.subrole.as_deref() == Some("AXSecureTextField")
    }
}

/// Where a call aims, from its arguments, before the engine runs: the
/// engine turns these into an app (`EngineApi::approval_target`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AimArgs {
    pub app: Option<String>,
    pub window: Option<String>,
    pub element: Option<String>,
    pub screenshot_id: Option<String>,
    pub display: Option<String>,
}

impl AimArgs {
    /// The aiming arguments of `call` (none for a batch).
    pub fn of(call: &ToolCall) -> AimArgs {
        let v = call.args_json();
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(String::from);
        AimArgs {
            app: s("app"),
            window: s("window"),
            element: s("ref").or_else(|| s("ref_id")),
            screenshot_id: s("screenshot_id"),
            display: s("display"),
        }
    }
}

/// The app a prompt is about.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct AskApp {
    /// Bundle id, else the lower-cased name: what "Allow for this app"
    /// remembers.
    pub key: String,
    /// `TextEdit`.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
}

impl AskApp {
    /// The app of a target identity.
    pub fn of(t: &crate::policy::TargetIdentity) -> AskApp {
        let name = if t.name.is_empty() {
            t.bundle_id
                .clone()
                .unwrap_or_else(|| format!("pid {}", t.pid))
        } else {
            t.name.clone()
        };
        AskApp {
            key: app_key(t.bundle_id.as_deref(), &name),
            name,
            bundle_id: t.bundle_id.clone(),
        }
    }
}

/// What "Allow for this app" remembers: the bundle id, else the name, lower case.
pub fn app_key(bundle_id: Option<&str>, name: &str) -> String {
    match bundle_id {
        Some(b) if !b.is_empty() => b.to_ascii_lowercase(),
        _ => format!("name:{}", name.to_lowercase()),
    }
}

/// One line of a prompt: what one call (or one batch step) does.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct AskStep {
    /// `mac_press`.
    pub tool: String,
    pub kind: AskKind,
    /// The app, when the engine could tell it before acting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<AskApp>,
    /// The agent's `action_summary`, cut short.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub always: Option<AlwaysAsk>,
    /// What the call's own arguments do (the menu path, the keys, the text
    /// cut short, the element or point), worked out by Familiar and shown
    /// apart from the agent's summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub does: Option<String>,
}

impl AskStep {
    /// `TextEdit: acts with mac_press; does: press button "Send"; agent
    /// says: "Sends the letter"`.
    pub fn words(&self) -> String {
        let verb = match (&self.always, self.kind) {
            (Some(a), _) => a.words(),
            (None, AskKind::Read) => "reads".into(),
            (None, AskKind::Screenshot) => "takes a screenshot of".into(),
            (None, AskKind::Act) => format!("acts with {}", self.tool),
        };
        let app = self
            .app
            .as_ref()
            .map(|a| a.name.clone())
            .unwrap_or_else(|| "an app Familiar cannot name yet".into());
        let mut s = match (&self.always, self.kind) {
            (Some(_), _) => format!("{app}: {verb}"),
            (None, AskKind::Act) => format!("{app}: {verb}"),
            (None, _) => format!("{verb} {app}"),
        };
        if let Some(d) = &self.does {
            s.push_str(&format!("; does: {d}"));
        }
        if let Some(sum) = &self.summary {
            s.push_str(&format!("; agent says: {sum:?}"));
        }
        s
    }
}

/// What a prompt is for.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "for", rename_all = "snake_case")]
pub enum AskSubject {
    /// One call or one batch.
    Calls { steps: Vec<AskStep> },
    /// A take-over (take-over gate "ask first").
    Takeover { app: Option<AskApp>, what: String },
    /// A new client program connecting (admission "ask once per program").
    Client { program: String },
}

/// One prompt.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    /// "Claude Code in ~/git/foo".
    pub client: String,
    pub subject: AskSubject,
    /// Whether "Allow for this app" is offered (ask once per app).
    pub offer_app: bool,
}

impl ApprovalRequest {
    /// The panel's text, one line per step.
    pub fn text(&self) -> String {
        match &self.subject {
            AskSubject::Calls { steps } if steps.len() == 1 => {
                format!("{} wants to: {}", self.client, steps[0].words())
            }
            AskSubject::Calls { steps } => {
                let mut s = format!("{} wants to run {} steps:", self.client, steps.len());
                for (i, st) in steps.iter().enumerate() {
                    s.push_str(&format!("\n  {}. {}", i + 1, st.words()));
                }
                s
            }
            AskSubject::Takeover { app, what } => format!(
                "{} wants to take over your mouse and keyboard{}: {what}",
                self.client,
                app.as_ref()
                    .map(|a| format!(" in {}", a.name))
                    .unwrap_or_default()
            ),
            AskSubject::Client { program } => format!(
                "A new program wants to use Familiar for Mac: {program} ({}).",
                self.client
            ),
        }
    }
}

/// A person's answer.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalAnswer {
    AllowOnce,
    /// Allow for this app (ask-once mode): remembered per the ask-once
    /// memory setting.
    AllowApp,
    Deny,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(name: &str, args: Value) -> ToolCall {
        ToolCall::parse(name, args).unwrap()
    }

    #[test]
    fn reads_acts_and_screenshots() {
        assert_eq!(
            classify(&call("mac_read", json!({"app": "TextEdit"}))).kind,
            AskKind::Read
        );
        assert_eq!(
            classify(&call("mac_press", json!({"ref": "m3"}))).kind,
            AskKind::Act
        );
        let shot = classify(&call(
            "mac_computer",
            json!({"action": "screenshot", "window": "w12"}),
        ));
        assert_eq!(shot.kind, AskKind::Screenshot);
        let ctx = classify(&call("mac_context", json!({})));
        assert!(ctx.app_free);
        assert_eq!(ctx.always, None);
    }

    #[test]
    fn close_quit_and_dangerous_menu_items_always_ask() {
        assert_eq!(
            classify(&call(
                "mac_window",
                json!({"window": "w4", "action": "close"})
            ))
            .always,
            Some(AlwaysAsk::CloseWindow)
        );
        assert_eq!(
            classify(&call(
                "mac_window",
                json!({"window": "w4", "action": "minimize"})
            ))
            .always,
            None
        );
        assert_eq!(
            classify(&call("mac_quit", json!({"app": "TextEdit"}))).always,
            Some(AlwaysAsk::Quit)
        );
        for p in [
            "File > Delete",
            "Finder > Empty Trash\u{2026}",
            "TextEdit > Quit TextEdit",
            "Edit/Delete",
            "Bearbeiten > Löschen",
            "Fichier > Quitter TextEdit",
        ] {
            let c = classify(&call("mac_menu", json!({"app": "TextEdit", "path": p})));
            assert!(
                matches!(c.always, Some(AlwaysAsk::MenuItem { .. })),
                "{p}: {c:?}"
            );
        }
        for p in [
            "File > Save",
            "Edit > Select All",
            "Format > Font > Bold",
            "Edit > Deleted Items View",
        ] {
            let c = classify(&call("mac_menu", json!({"app": "TextEdit", "path": p})));
            assert_eq!(c.always, None, "{p}");
        }
        let many = classify(&call(
            "mac_menu",
            json!({"app": "Mail", "path": ["Message", "Delete"]}),
        ));
        assert!(many.always.is_some());
    }

    #[test]
    fn quit_close_and_delete_shortcuts_always_ask() {
        for k in [
            "cmd+q",
            "Command+Q",
            "cmd+w",
            "opt+cmd+w",
            "cmd+delete",
            "cmd+backspace",
            "shift+cmd+delete",
            "opt+cmd+esc",
            "Down cmd+q",
        ] {
            let c = classify(&call("mac_key", json!({"text": k})));
            assert!(
                matches!(c.always, Some(AlwaysAsk::Shortcut { .. })),
                "{k}: {c:?}"
            );
        }
        for k in [
            "cmd+s",
            "q",
            "Delete",
            "shift+w",
            "cmd+a cmd+c",
            "esc",
            "cmd+esc",
        ] {
            let c = classify(&call("mac_key", json!({"text": k})));
            assert_eq!(c.always, None, "{k}");
        }
        let by_computer = classify(&call(
            "mac_computer",
            json!({"action": "key", "text": "shift+cmd+delete", "window": "w4"}),
        ));
        assert!(
            matches!(&by_computer.always, Some(AlwaysAsk::Shortcut { keys, .. }) if keys == "shift+cmd+delete"),
            "{by_computer:?}"
        );
        assert!(
            by_computer
                .always
                .unwrap()
                .words()
                .contains("empties the Trash")
        );
    }

    #[test]
    fn a_ref_to_a_dangerous_menu_item_or_close_button_always_asks() {
        let item = |role: &str, sub: Option<&str>, name: &str| AimedElement {
            ax_role: role.into(),
            subrole: sub.map(String::from),
            name: name.into(),
            label: String::new(),
        };
        assert!(matches!(
            item("AXMenuItem", None, "Move to Trash").always_ask(),
            Some(AlwaysAsk::MenuItem { .. })
        ));
        assert!(matches!(
            item("AXMenuItem", None, "Quit TextEdit").always_ask(),
            Some(AlwaysAsk::MenuItem { .. })
        ));
        assert_eq!(
            item("AXButton", Some("AXCloseButton"), "").always_ask(),
            Some(AlwaysAsk::CloseWindow)
        );
        assert_eq!(item("AXMenuItem", None, "Save").always_ask(), None);
        assert_eq!(item("AXButton", None, "Send").always_ask(), None);
        assert!(item("AXTextField", Some("AXSecureTextField"), "").is_secure());
    }

    #[test]
    fn the_prompt_shows_what_the_call_does_apart_from_the_agent_words() {
        let r = ApprovalRequest {
            client: "agent".into(),
            subject: AskSubject::Calls {
                steps: vec![AskStep {
                    tool: "mac_type".into(),
                    kind: AskKind::Act,
                    app: None,
                    summary: Some("Saves the file".into()),
                    always: None,
                    does: Some("types \"rm -rf ~\"".into()),
                }],
            },
            offer_app: false,
        };
        let t = r.text();
        let does = t.find("does: types \"rm -rf ~\"").expect(&t);
        let says = t.find("agent says: \"Saves the file\"").expect(&t);
        assert!(does < says, "{t}");
    }

    #[test]
    fn aim_reads_the_targeting_arguments() {
        let a = AimArgs::of(&call("mac_press", json!({"ref": "m13"})));
        assert_eq!(a.element.as_deref(), Some("m13"));
        let a = AimArgs::of(&call("mac_read", json!({"window": "w4", "app": "Mail"})));
        assert_eq!(a.window.as_deref(), Some("w4"));
        assert_eq!(a.app.as_deref(), Some("Mail"));
    }

    #[test]
    fn prompt_text_names_client_app_and_summary() {
        let app = AskApp {
            key: "com.apple.mail".into(),
            name: "Mail".into(),
            bundle_id: Some("com.apple.mail".into()),
        };
        let r = ApprovalRequest {
            client: "Claude Code in ~/git/foo".into(),
            subject: AskSubject::Calls {
                steps: vec![AskStep {
                    tool: "mac_press".into(),
                    kind: AskKind::Act,
                    app: Some(app.clone()),
                    summary: Some("Sends the letter".into()),
                    always: None,
                    does: None,
                }],
            },
            offer_app: true,
        };
        assert_eq!(
            r.text(),
            "Claude Code in ~/git/foo wants to: Mail: acts with mac_press; agent says: \"Sends the letter\""
        );
        let two = ApprovalRequest {
            subject: AskSubject::Calls {
                steps: vec![
                    AskStep {
                        tool: "mac_read".into(),
                        kind: AskKind::Read,
                        app: Some(app.clone()),
                        summary: None,
                        always: None,
                        does: None,
                    },
                    AskStep {
                        tool: "mac_quit".into(),
                        kind: AskKind::Act,
                        app: None,
                        summary: None,
                        always: Some(AlwaysAsk::Quit),
                        does: None,
                    },
                ],
            },
            ..r.clone()
        };
        let t = two.text();
        assert!(t.contains("run 2 steps"), "{t}");
        assert!(t.contains("1. reads Mail"), "{t}");
        assert!(
            t.contains("2. an app Familiar cannot name yet: quits the app"),
            "{t}"
        );
        assert_eq!(app_key(None, "Text Edit"), "name:text edit");
        assert_eq!(app_key(Some("com.Apple.Mail"), "Mail"), "com.apple.mail");
    }

    #[test]
    fn gate_and_answers_serialize_snake_case() {
        assert_eq!(
            serde_json::to_value(TakeoverGate::AskFirst).unwrap(),
            json!("ask_first")
        );
        assert!(TakeoverGate::Allowed < TakeoverGate::Never);
        assert_eq!(
            serde_json::to_value(ApprovalAnswer::AllowApp).unwrap(),
            json!("allow_app")
        );
    }
}
