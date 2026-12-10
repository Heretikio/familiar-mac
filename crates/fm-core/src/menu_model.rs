//! The menu bar menu as plain data (DESIGN 13, 19.2): the main thread renders
//! an `NSMenu` from a [`MenuModel`], which is built here without AppKit and
//! unit-tested for every state.

use std::time::Duration;

use fm_proto::ids::SessionId;
use fm_proto::ui::GrantsState;

use crate::sessions::SessionView;

/// The stop key as the menu shows it.
pub const STOP_KEY_LABEL: &str = "Ctrl-Opt-Cmd-.";

/// The menu line when the stop key could not be registered.
pub const STOP_KEY_UNAVAILABLE: &str =
    "Stop key unavailable: another app holds Control-Option-Command-. (run familiar-mac doctor)";

/// The status item's icon state (DESIGN 13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconState {
    Idle,
    /// An agent acted in the last moment (a short pulse).
    Acting,
    /// A missing grant, a held settings edit, or launched wrongly.
    NeedsAttention,
    Paused,
    /// A session holds the take-over lease: the real mouse and keyboard
    /// (shown orange, with the pill and the border).
    Takeover,
}

impl IconState {
    /// The SF Symbol for the state.
    pub fn symbol(self) -> &'static str {
        match self {
            IconState::Idle => "cursorarrow.rays",
            IconState::Acting => "cursorarrow.click.2",
            IconState::NeedsAttention => "exclamationmark.circle",
            IconState::Paused => "pause.circle",
            IconState::Takeover => "computermouse.fill",
        }
    }

    /// The Familiar raven for the state, when it has one: Idle and Acting
    /// show the raven; NeedsAttention, Paused and Takeover keep their SF
    /// Symbol, whose shape carries the meaning.
    pub fn raven(self) -> Option<RavenImage> {
        match self {
            IconState::Idle => Some(RavenImage {
                x1: include_bytes!("../assets/menubar/FamiliarTemplate.png"),
                x2: include_bytes!("../assets/menubar/FamiliarTemplate@2x.png"),
            }),
            IconState::Acting => Some(RavenImage {
                x1: include_bytes!("../assets/menubar/FamiliarActingTemplate.png"),
                x2: include_bytes!("../assets/menubar/FamiliarActingTemplate@2x.png"),
            }),
            IconState::NeedsAttention | IconState::Paused | IconState::Takeover => None,
        }
    }

    /// The accessibility description of the icon.
    pub fn description(self) -> &'static str {
        match self {
            IconState::Idle => "Familiar for Mac",
            IconState::Acting => "Familiar for Mac: an agent is acting",
            IconState::NeedsAttention => "Familiar for Mac needs attention",
            IconState::Paused => "Familiar for Mac: agents paused",
            IconState::Takeover => "Familiar for Mac: an agent is using your mouse and keyboard",
        }
    }

    /// Whether the icon is drawn orange (take-over).
    pub fn orange(self) -> bool {
        self == IconState::Takeover
    }
}

/// A menu bar template image (black on transparent, alpha only, so macOS
/// tints it): PNG bytes at 1x and 2x for a [`RAVEN_POINTS`] box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RavenImage {
    pub x1: &'static [u8],
    pub x2: &'static [u8],
}

/// The point size of the menu bar raven (18x18 px at 1x, 36x36 at 2x).
pub const RAVEN_POINTS: f64 = 18.0;

/// What a menu item does when chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    Disconnect(SessionId),
    TogglePause,
    FixPermissions,
    ReviewSettings,
    /// Open the Activity window (M4).
    ShowActivity,
    /// The settings window (M4).
    OpenSettings,
    Quit,
}

/// One menu line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuItem {
    /// A line that does nothing (title, info).
    Info(String),
    /// A line that does something.
    Action {
        title: String,
        action: MenuAction,
        /// A hint shown after the title (the stop key).
        hint: Option<String>,
    },
    /// A session line with a submenu holding Disconnect.
    Session {
        title: String,
        disconnect: MenuAction,
    },
    Separator,
}

/// Everything the menu shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuModel {
    pub icon: IconState,
    /// The dev badge next to the icon.
    pub dev_badge: bool,
    pub items: Vec<MenuItem>,
}

/// The state the menu is built from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MenuInput {
    pub dev: bool,
    pub sessions: Vec<SessionView>,
    pub paused: bool,
    /// The stop key could not be registered (another app holds it).
    pub stop_key_unavailable: bool,
    /// Whether an agent is acting right now (the pulse).
    pub acting: bool,
    /// The last action and how long ago it was.
    pub recent: Option<(String, Duration)>,
    /// Grants as the app sees them; `None` when it must not look (launched wrongly).
    pub grants: Option<GrantsState>,
    pub launched_wrongly: bool,
    pub settings_held: bool,
    /// The confirmed settings were missing or not sealed at start (removed
    /// or rewritten while the app was down): the defaults were the baseline.
    pub settings_unsealed: bool,
    /// Approval prompts waiting for an answer (M4): the attention dot.
    pub prompts_waiting: usize,
    /// The take-over lease: who holds it and in which app.
    pub takeover: Option<(String, String)>,
    pub version: String,
    pub commit: Option<String>,
    pub signer: Option<String>,
}

/// "2 s ago", "3 min ago", "1 h ago".
pub fn ago(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s} s ago")
    } else if s < 3600 {
        format!("{} min ago", s / 60)
    } else {
        format!("{} h ago", s / 3600)
    }
}

impl MenuModel {
    pub fn build(i: &MenuInput) -> MenuModel {
        let grants_missing = i.grants.is_some_and(|g| !g.accessibility);
        let icon = if i.paused {
            IconState::Paused
        } else if i.takeover.is_some() {
            IconState::Takeover
        } else if i.launched_wrongly
            || i.stop_key_unavailable
            || i.settings_held
            || i.settings_unsealed
            || grants_missing
            || i.prompts_waiting > 0
        {
            IconState::NeedsAttention
        } else if i.acting {
            IconState::Acting
        } else {
            IconState::Idle
        };
        let mut items = Vec::new();
        if i.launched_wrongly {
            items.push(MenuItem::Info(
                "Familiar for Mac was started the wrong way: quit it and run familiar-mac doctor"
                    .into(),
            ));
            items.push(MenuItem::Separator);
        }
        let connected: Vec<&SessionView> = i.sessions.iter().filter(|s| s.connected).collect();
        items.push(MenuItem::Info(match connected.len() {
            0 => "Familiar for Mac: no agents connected".to_string(),
            1 => "Familiar for Mac: 1 agent connected".to_string(),
            n => format!("Familiar for Mac: {n} agents connected"),
        }));
        for s in connected {
            let apps = if s.apps.is_empty() {
                "idle".to_string()
            } else {
                s.apps.join(", ")
            };
            items.push(MenuItem::Session {
                title: format!("  {}    {}", s.client, apps),
                disconnect: MenuAction::Disconnect(s.id.clone()),
            });
        }
        if let Some((client, app)) = &i.takeover {
            items.push(MenuItem::Info(format!(
                "Take-over: {client} is using your mouse and keyboard in {app} ({STOP_KEY_LABEL} stops it)"
            )));
        }
        items.push(MenuItem::Action {
            title: if i.paused {
                "Resume agents".into()
            } else {
                "Pause agents".into()
            },
            action: MenuAction::TogglePause,
            hint: (!i.stop_key_unavailable).then(|| STOP_KEY_LABEL.into()),
        });
        if i.stop_key_unavailable {
            items.push(MenuItem::Info(STOP_KEY_UNAVAILABLE.into()));
        }
        if let Some((what, d)) = &i.recent {
            items.push(MenuItem::Info(format!("Recent: {what} ({})", ago(*d))));
        }
        items.push(MenuItem::Action {
            title: "Activity...".into(),
            action: MenuAction::ShowActivity,
            hint: None,
        });
        items.push(MenuItem::Separator);
        match i.grants {
            Some(g) => {
                let ax = if g.accessibility { "ok" } else { "missing" };
                let sr = if g.screen_recording { "ok" } else { "missing" };
                let line = format!("Permissions: Accessibility {ax}, Screen Recording {sr}");
                if g.accessibility {
                    items.push(MenuItem::Info(line));
                } else {
                    items.push(MenuItem::Action {
                        title: format!("{line}    Fix..."),
                        action: MenuAction::FixPermissions,
                        hint: None,
                    });
                }
            }
            None => items.push(MenuItem::Info(
                "Permissions: not checked (started the wrong way)".into(),
            )),
        }
        if i.settings_unsealed {
            items.push(MenuItem::Info(
                "Settings: the confirmed settings were removed or changed while the app was down; check the always-refused list"
                    .into(),
            ));
        }
        if i.settings_held {
            items.push(MenuItem::Action {
                title: "Settings change waiting: Review...".into(),
                action: MenuAction::ReviewSettings,
                hint: None,
            });
        }
        if i.prompts_waiting > 0 {
            items.push(MenuItem::Info(match i.prompts_waiting {
                1 => "An agent is waiting for your answer in its prompt".to_string(),
                n => format!("{n} agent prompts are waiting for your answer"),
            }));
        }
        items.push(MenuItem::Separator);
        items.push(MenuItem::Action {
            title: "Settings...".into(),
            action: MenuAction::OpenSettings,
            hint: None,
        });
        let mut about = format!("About: version {}", i.version);
        if let Some(c) = &i.commit {
            about.push_str(&format!(", commit {c}"));
        }
        match &i.signer {
            Some(s) => about.push_str(&format!(", signed by {s}")),
            None => about.push_str(", unsigned build"),
        }
        items.push(MenuItem::Info(about));
        items.push(MenuItem::Action {
            title: "Quit".into(),
            action: MenuAction::Quit,
            hint: None,
        });
        MenuModel {
            icon,
            dev_badge: i.dev,
            items,
        }
    }

    /// Every action in item order (the AppKit side tags items by index).
    pub fn actions(&self) -> Vec<MenuAction> {
        self.items
            .iter()
            .filter_map(|it| match it {
                MenuItem::Action { action, .. } => Some(action.clone()),
                MenuItem::Session { disconnect, .. } => Some(disconnect.clone()),
                _ => None,
            })
            .collect()
    }

    /// The menu as text (tests, logs).
    pub fn text(&self) -> String {
        let mut s = String::new();
        for it in &self.items {
            match it {
                MenuItem::Info(t) => s.push_str(t),
                MenuItem::Action { title, hint, .. } => {
                    s.push_str(title);
                    if let Some(h) = hint {
                        s.push_str("    ");
                        s.push_str(h);
                    }
                }
                MenuItem::Session { title, .. } => {
                    s.push_str(title);
                    s.push_str("    [Disconnect]");
                }
                MenuItem::Separator => s.push_str("----"),
            }
            s.push('\n');
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> MenuInput {
        MenuInput {
            dev: false,
            sessions: vec![],
            paused: false,
            stop_key_unavailable: false,
            acting: false,
            recent: None,
            grants: Some(GrantsState {
                accessibility: true,
                screen_recording: false,
            }),
            launched_wrongly: false,
            settings_held: false,
            settings_unsealed: false,
            prompts_waiting: 0,
            takeover: None,
            version: "0.1.0".into(),
            commit: Some("e89b9bb".into()),
            signer: Some("Apple Development: Test Person (ABCDE12345)".into()),
        }
    }

    fn session(id: &str, client: &str, apps: &[&str], connected: bool) -> SessionView {
        SessionView {
            id: SessionId::new(id).unwrap(),
            client: client.into(),
            connected,
            apps: apps.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn idle() {
        let m = MenuModel::build(&base());
        assert_eq!(m.icon, IconState::Idle);
        assert!(!m.dev_badge);
        let t = m.text();
        assert!(
            t.starts_with("Familiar for Mac: no agents connected\n"),
            "{t}"
        );
        assert!(t.contains("Pause agents    Ctrl-Opt-Cmd-."));
        assert!(t.contains("Permissions: Accessibility ok, Screen Recording missing\n"));
        assert!(!t.contains("Fix..."));
        assert!(t.contains("About: version 0.1.0, commit e89b9bb, signed by Apple Development: Test Person (ABCDE12345)"));
        assert!(t.ends_with("Quit\n"));
        assert_eq!(
            m.actions(),
            vec![
                MenuAction::TogglePause,
                MenuAction::ShowActivity,
                MenuAction::OpenSettings,
                MenuAction::Quit
            ]
        );
    }

    #[test]
    fn a_stop_key_held_elsewhere_is_shown_and_needs_attention() {
        let mut i = base();
        i.stop_key_unavailable = true;
        let m = MenuModel::build(&i);
        assert_eq!(m.icon, IconState::NeedsAttention);
        let t = m.text();
        assert!(
            t.contains("Stop key unavailable: another app holds Control-Option-Command-."),
            "{t}"
        );
        // Pause agents no longer offers a key that does nothing.
        assert!(t.contains("Pause agents\n"), "{t}");
        assert!(!t.contains("Pause agents    Ctrl-Opt-Cmd-."), "{t}");
    }

    #[test]
    fn a_waiting_prompt_needs_attention() {
        let mut i = base();
        i.prompts_waiting = 1;
        let m = MenuModel::build(&i);
        assert_eq!(m.icon, IconState::NeedsAttention);
        assert!(
            m.text()
                .contains("An agent is waiting for your answer in its prompt")
        );
        assert!(m.text().contains("Settings..."));
    }

    #[test]
    fn sessions_with_apps_and_disconnect() {
        let mut i = base();
        i.sessions = vec![
            session(
                "s1a2b",
                "Claude Code in ~/git/foo, via Herdr",
                &["TextEdit", "Safari"],
                true,
            ),
            session("s9c8d", "pi in ~", &[], true),
            session("s0000", "gone", &[], false),
        ];
        i.recent = Some((
            "Pressed \"Save\" in TextEdit".into(),
            Duration::from_secs(2),
        ));
        let m = MenuModel::build(&i);
        let t = m.text();
        assert!(t.starts_with("Familiar for Mac: 2 agents connected\n"));
        assert!(
            t.contains("Claude Code in ~/git/foo, via Herdr    TextEdit, Safari    [Disconnect]")
        );
        assert!(t.contains("pi in ~    idle    [Disconnect]"));
        assert!(!t.contains("gone"));
        assert!(t.contains("Recent: Pressed \"Save\" in TextEdit (2 s ago)\nActivity...\n"));
        assert_eq!(
            m.actions()[0],
            MenuAction::Disconnect(SessionId::new("s1a2b").unwrap())
        );
    }

    #[test]
    fn acting_pulse() {
        let mut i = base();
        i.acting = true;
        assert_eq!(MenuModel::build(&i).icon, IconState::Acting);
    }

    #[test]
    fn paused_wins() {
        let mut i = base();
        i.paused = true;
        i.acting = true;
        i.settings_held = true;
        let m = MenuModel::build(&i);
        assert_eq!(m.icon, IconState::Paused);
        assert!(m.text().contains("Resume agents    Ctrl-Opt-Cmd-."));
    }

    #[test]
    fn needs_attention_for_a_missing_grant() {
        let mut i = base();
        i.grants = Some(GrantsState::default());
        let m = MenuModel::build(&i);
        assert_eq!(m.icon, IconState::NeedsAttention);
        assert!(
            m.text()
                .contains("Permissions: Accessibility missing, Screen Recording missing    Fix...")
        );
        assert!(m.actions().contains(&MenuAction::FixPermissions));
    }

    #[test]
    fn needs_attention_for_a_held_settings_edit() {
        let mut i = base();
        i.settings_held = true;
        let m = MenuModel::build(&i);
        assert_eq!(m.icon, IconState::NeedsAttention);
        assert!(m.text().contains("Settings change waiting: Review..."));
        assert!(m.actions().contains(&MenuAction::ReviewSettings));
    }

    #[test]
    fn needs_attention_for_removed_or_unsealed_settings() {
        let mut i = base();
        i.settings_unsealed = true;
        let m = MenuModel::build(&i);
        assert_eq!(m.icon, IconState::NeedsAttention);
        assert!(
            m.text()
                .contains("Settings: the confirmed settings were removed or changed"),
            "{}",
            m.text()
        );
    }

    #[test]
    fn launched_wrongly() {
        let mut i = base();
        i.launched_wrongly = true;
        i.grants = None;
        let m = MenuModel::build(&i);
        assert_eq!(m.icon, IconState::NeedsAttention);
        let t = m.text();
        assert!(t.starts_with("Familiar for Mac was started the wrong way"));
        assert!(t.contains("Permissions: not checked"));
    }

    #[test]
    fn dev_badge_and_unsigned() {
        let mut i = base();
        i.dev = true;
        i.signer = None;
        i.commit = None;
        let m = MenuModel::build(&i);
        assert!(m.dev_badge);
        assert!(m.text().contains("About: version 0.1.0, unsigned build"));
    }

    #[test]
    fn take_over_shows_orange_with_a_line_naming_the_agent_and_the_stop_key() {
        let mut i = base();
        i.acting = true;
        i.takeover = Some(("Claude Code in ~/git/foo".into(), "TextEdit".into()));
        let m = MenuModel::build(&i);
        assert_eq!(m.icon, IconState::Takeover);
        assert!(m.icon.orange());
        assert!(
            m.text().contains(
                "Take-over: Claude Code in ~/git/foo is using your mouse and keyboard in TextEdit (Ctrl-Opt-Cmd-. stops it)\n"
            ),
            "{}",
            m.text()
        );
        // Paused still wins (the stop key pauses).
        i.paused = true;
        assert_eq!(MenuModel::build(&i).icon, IconState::Paused);
    }

    #[test]
    fn symbols_differ_per_state() {
        let all = [
            IconState::Idle,
            IconState::Acting,
            IconState::NeedsAttention,
            IconState::Paused,
            IconState::Takeover,
        ];
        let mut syms: Vec<&str> = all.iter().map(|s| s.symbol()).collect();
        syms.sort();
        syms.dedup();
        assert_eq!(syms.len(), 5);
        assert!(all.iter().all(|s| !s.description().is_empty()));
        assert_eq!(ago(Duration::from_secs(125)), "2 min ago");
        assert_eq!(ago(Duration::from_secs(7300)), "2 h ago");
    }

    /// Width and height from a PNG's IHDR chunk.
    fn png_size(b: &[u8]) -> (u32, u32) {
        assert_eq!(&b[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&b[12..16], b"IHDR");
        let w = u32::from_be_bytes(b[16..20].try_into().unwrap());
        let h = u32::from_be_bytes(b[20..24].try_into().unwrap());
        (w, h)
    }

    #[test]
    fn raven_images_for_idle_and_acting() {
        let px = RAVEN_POINTS as u32;
        let idle = IconState::Idle.raven().expect("idle raven");
        let acting = IconState::Acting.raven().expect("acting raven");
        for r in [idle, acting] {
            assert_eq!(png_size(r.x1), (px, px));
            assert_eq!(png_size(r.x2), (px * 2, px * 2));
        }
        assert_ne!(idle, acting);
        assert!(IconState::NeedsAttention.raven().is_none());
        assert!(IconState::Paused.raven().is_none());
    }
}
