//! The settings page's logic (M4, DESIGN 13, 11.5, 19.6), without AppKit.
//!
//! The page (`web/settings.html` in a WKWebView, no server, no port) posts
//! [`PageToApp`] messages and the app answers with [`AppToPage`]. The page
//! only proposes: a click inside a web view cannot be told from an
//! accessibility press, so a tightening change applies at once and every
//! loosening change waits for the native confirmation panel, whose buttons
//! act only on hardware input. The fixed refused entries are not in the
//! stored list, so the page cannot even express removing them.

use serde::{Deserialize, Serialize};

use fm_proto::policy::{DEFAULT_REFUSED_APPS, DEFAULT_REFUSED_PANES, FIXED_BUNDLE_IDS};

use crate::approvals::{KnownClient, RememberedApp};
use crate::settings::{Proposed, Settings, SettingsStore};

/// Page to app.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PageToApp {
    /// The page loaded and wants the state.
    Ready,
    /// The whole form as the person edited it.
    Propose { settings: Box<Settings> },
    /// Puts every default entry back on the refused list (entries the
    /// person added stay).
    RestoreRefusedDefaults,
    /// Revokes an "Allow for this app" answer.
    RevokeApp { key: String },
    /// Forgets an admitted client program.
    ForgetClient { key: String },
    /// Shows the native confirmation panel for the change that waits.
    ReviewHeld,
}

/// A running app the page offers for "add to the refused list".
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct RunningEntry {
    pub name: String,
    pub bundle_id: String,
}

/// App to page.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AppToPage {
    State {
        /// The settings in force.
        settings: Box<Settings>,
        /// What waits for the native panel, in words.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        held: Option<Vec<String>>,
        /// The fixed entries, by label (shown, never editable).
        fixed: Vec<String>,
        /// Default refused bundle ids and panes (the rest are the person's).
        default_apps: Vec<String>,
        default_panes: Vec<String>,
        remembered: Vec<RememberedApp>,
        clients: Vec<KnownClient>,
        running: Vec<RunningEntry>,
        /// One line about the last change ("Saved.").
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notice: Option<String>,
    },
}

/// What the native side does after a page message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageEffect {
    /// Push the state, with this notice.
    Push(Option<String>),
    /// A loosening change waits: open the native panel, then push.
    Confirm,
}

/// Parses one page message.
pub fn parse_message(body: &str) -> Result<PageToApp, String> {
    serde_json::from_str(body).map_err(|e| format!("not a settings page message: {e}"))
}

/// `familiarReceive(<json>)` for the page.
pub fn receive_script(msg: &AppToPage) -> String {
    let json = serde_json::to_string(msg).unwrap_or_else(|_| "null".into());
    format!("familiarReceive({json});")
}

/// The page's state from the store.
pub fn state_message(
    store: &SettingsStore,
    running: Vec<RunningEntry>,
    notice: Option<String>,
) -> AppToPage {
    let mut fixed: Vec<String> = FIXED_BUNDLE_IDS
        .iter()
        .map(|(_, label)| label.to_string())
        .collect();
    fixed.dedup();
    AppToPage::State {
        settings: Box::new(store.effective()),
        held: store.held().map(|h| h.reasons),
        fixed,
        default_apps: DEFAULT_REFUSED_APPS
            .iter()
            .map(|(id, _)| id.to_string())
            .collect(),
        default_panes: DEFAULT_REFUSED_PANES
            .iter()
            .map(|p| p.to_string())
            .collect(),
        remembered: store.approvals.remembered_apps(),
        clients: store.approvals.known_clients(),
        running,
        notice,
    }
}

/// Cleans a proposal: trimmed entries, no empty ones, a label for every
/// bundle id, no fixed entry (they are always refused anyway).
fn clean(mut s: Settings) -> Settings {
    let mut apps = Vec::new();
    for mut a in std::mem::take(&mut s.refused.apps) {
        a.bundle_id = a.bundle_id.trim().to_string();
        a.label = a.label.trim().to_string();
        if a.bundle_id.is_empty()
            || fm_proto::policy::RefusedRules::is_fixed(&a.bundle_id)
            || apps.iter().any(|x: &fm_proto::policy::RefusedApp| {
                x.bundle_id.eq_ignore_ascii_case(&a.bundle_id)
            })
        {
            continue;
        }
        if a.label.is_empty() {
            a.label = a.bundle_id.clone();
        }
        apps.push(a);
    }
    s.refused.apps = apps;
    let mut panes: Vec<String> = Vec::new();
    for p in std::mem::take(&mut s.refused.settings_panes) {
        let p = p.trim().to_string();
        let n = fm_proto::text::normalize_title(&p);
        if !p.is_empty()
            && !panes
                .iter()
                .any(|x| fm_proto::text::normalize_title(x) == n)
        {
            panes.push(p);
        }
    }
    s.refused.settings_panes = panes;
    s
}

fn proposed(store: &SettingsStore, s: Settings) -> PageEffect {
    match store.propose(clean(s)) {
        Ok(Proposed::Unchanged) => PageEffect::Push(None),
        Ok(Proposed::Applied) => PageEffect::Push(Some("Saved.".into())),
        Ok(Proposed::Held(_)) => PageEffect::Confirm,
        Err(e) => PageEffect::Push(Some(format!("Could not save the settings file: {e}"))),
    }
}

/// Handles one page message.
pub fn handle(store: &SettingsStore, msg: PageToApp) -> PageEffect {
    match msg {
        PageToApp::Ready => PageEffect::Push(None),
        PageToApp::Propose { settings } => proposed(store, *settings),
        PageToApp::RestoreRefusedDefaults => {
            let mut s = store.effective();
            let defaults = fm_proto::policy::RefusedRules::defaults();
            for a in defaults.apps {
                s.refused.add_app(&a.bundle_id, &a.label);
            }
            for p in defaults.settings_panes {
                let n = fm_proto::text::normalize_title(&p);
                if !s
                    .refused
                    .settings_panes
                    .iter()
                    .any(|x| fm_proto::text::normalize_title(x) == n)
                {
                    s.refused.settings_panes.push(p);
                }
            }
            proposed(store, s)
        }
        PageToApp::RevokeApp { key } => match store.approvals.revoke_app(&key) {
            Ok(_) => PageEffect::Push(Some("Revoked: that app asks again.".into())),
            Err(e) => PageEffect::Push(Some(format!("Could not save: {e}"))),
        },
        PageToApp::ForgetClient { key } => match store.approvals.forget_client(&key) {
            Ok(_) => PageEffect::Push(Some(
                "Forgotten: that program's next session asks again.".into(),
            )),
            Err(e) => PageEffect::Push(Some(format!("Could not save: {e}"))),
        },
        PageToApp::ReviewHeld => {
            if store.held().is_some() {
                PageEffect::Confirm
            } else {
                PageEffect::Push(None)
            }
        }
    }
}

/// The notice the page shows while a change waits for the panel.
pub const HELD_NOTICE: &str = "This change makes Familiar for Mac less strict, so it waits for you in the confirmation panel. The stricter parts are already saved.";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{Approval, PasswordFields, Takeover};
    use crate::testutil::scratch_dir;

    fn store(name: &str) -> SettingsStore {
        SettingsStore::open(scratch_dir(name).join("mac-dev").join("settings.json")).0
    }

    #[test]
    fn page_messages_parse_and_unknown_ones_are_refused() {
        assert_eq!(
            parse_message(r#"{"type":"ready"}"#).unwrap(),
            PageToApp::Ready
        );
        let s = Settings::default();
        let json = serde_json::json!({"type": "propose", "settings": s}).to_string();
        assert_eq!(
            parse_message(&json).unwrap(),
            PageToApp::Propose {
                settings: Box::new(s)
            }
        );
        assert!(
            parse_message(r#"{"type":"confirm_held"}"#).is_err(),
            "the page cannot confirm"
        );
        assert!(
            parse_message(r#"{"type":"answer","id":1}"#).is_err(),
            "nor answer a prompt"
        );
        assert!(parse_message(r#"{"type":"revoke_app","key":"com.apple.mail"}"#).is_ok());
    }

    #[test]
    fn tightening_from_the_page_applies_and_loosening_waits_for_the_panel() {
        let st = store("page-propose");
        let mut s = st.effective();
        s.approval = Approval::AskEveryTime;
        s.takeover = Takeover::Never;
        s.refused.apps.push(fm_proto::policy::RefusedApp {
            bundle_id: " com.example.vault ".into(),
            label: "".into(),
        });
        let eff = handle(
            &st,
            PageToApp::Propose {
                settings: Box::new(s),
            },
        );
        assert_eq!(eff, PageEffect::Push(Some("Saved.".into())));
        let now = st.effective();
        assert_eq!(now.approval, Approval::AskEveryTime);
        let added = now.refused.apps.last().unwrap();
        assert_eq!(added.bundle_id, "com.example.vault");
        assert_eq!(added.label, "com.example.vault");
        // Loosening: waits.
        let mut loose = now.clone();
        loose.password_fields = PasswordFields::AllowTyping;
        loose
            .refused
            .apps
            .retain(|a| a.bundle_id != "com.apple.keychainaccess");
        assert_eq!(
            handle(
                &st,
                PageToApp::Propose {
                    settings: Box::new(loose)
                }
            ),
            PageEffect::Confirm
        );
        assert_eq!(st.effective().password_fields, PasswordFields::Never);
        assert_eq!(handle(&st, PageToApp::ReviewHeld), PageEffect::Confirm);
        let AppToPage::State { held, .. } = state_message(&st, vec![], None);
        assert_eq!(held.unwrap().len(), 2);
    }

    #[test]
    fn fixed_entries_cannot_be_added_or_removed_from_the_page() {
        let st = store("page-fixed");
        let mut s = st.effective();
        s.refused.apps.push(fm_proto::policy::RefusedApp {
            bundle_id: "io.heretik.familiar-mac".into(),
            label: "Familiar".into(),
        });
        handle(
            &st,
            PageToApp::Propose {
                settings: Box::new(s),
            },
        );
        assert!(
            !st.effective()
                .refused
                .apps
                .iter()
                .any(|a| a.bundle_id == "io.heretik.familiar-mac"),
            "never stored: it is fixed"
        );
        let AppToPage::State { fixed, .. } = state_message(&st, vec![], None);
        assert!(fixed.contains(&"Familiar for Mac".to_string()));
        assert!(fixed.contains(&"The login window".to_string()));
    }

    #[test]
    fn restore_defaults_keeps_what_the_person_added() {
        let st = store("page-restore");
        let mut s = st.effective();
        s.refused.clear();
        s.refused.add_app("com.example.vault", "Vault");
        handle(
            &st,
            PageToApp::Propose {
                settings: Box::new(s),
            },
        );
        // Clearing is loosening: confirmed in the panel.
        assert!(st.held().is_some_and(|h| st.confirm_held(h.generation)));
        assert_eq!(st.effective().refused.apps.len(), 1);
        assert_eq!(
            handle(&st, PageToApp::RestoreRefusedDefaults),
            PageEffect::Push(Some("Saved.".into()))
        );
        let r = st.effective().refused;
        assert_eq!(r.apps.len(), DEFAULT_REFUSED_APPS.len() + 1);
        assert_eq!(r.settings_panes.len(), DEFAULT_REFUSED_PANES.len());
        assert!(r.apps.iter().any(|a| a.bundle_id == "com.example.vault"));
    }

    #[test]
    fn the_state_script_is_one_call() {
        let st = store("page-state");
        let msg = state_message(
            &st,
            vec![RunningEntry {
                name: "Mail".into(),
                bundle_id: "com.apple.mail".into(),
            }],
            Some("Saved.".into()),
        );
        let js = receive_script(&msg);
        assert!(
            js.starts_with("familiarReceive({\"type\":\"state\""),
            "{js}"
        );
        assert!(js.ends_with(");"));
        assert!(js.contains("\"approval\":\"automatic\""), "{js}");
        assert!(js.contains("\"running\":[{\"name\":\"Mail\""), "{js}");
    }
}
