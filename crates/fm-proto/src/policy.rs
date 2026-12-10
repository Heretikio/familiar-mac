//! The always-refused list (DESIGN 11.3). Refused means: listed as refused in
//! `mac_context` without windows, excluded from display screenshots, and every
//! read or action returns `refused_app`.
//!
//! Three layers: bundle ids (password managers and Keychain Access, removable,
//! on by default); System Settings panes (privacy and security panes, removable,
//! on by default); and fixed entries that no setting can remove
//! (authentication dialogs, the login window, Familiar for Mac itself).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::errors::{ErrorCode, ToolError};
use crate::text::normalize_title;

/// Bundle id of System Settings.
pub const SYSTEM_SETTINGS_ID: &str = "com.apple.systempreferences";

/// GNOME Settings on Linux (desktop app id and executable): its panels are
/// judged like System Settings panes, by the sidebar selection.
pub const GNOME_SETTINGS_IDS: &[&str] = &["org.gnome.Settings", "gnome-control-center"];

/// What a refusal check looks at: the target app and, for System Settings,
/// its selected pane. Built by the engine for every target, hit-test results included.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct TargetIdentity {
    pub pid: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    /// The app's localized name or process name.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
    /// System Settings only: the sidebar selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_pane: Option<String>,
    /// The bundle ids of the app bundles `path` lies inside (a login item
    /// or helper inside `Passwords.app`), innermost first. A process inside
    /// a refused app's bundle is refused with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub containers: Vec<String>,
    /// System Settings only: the language it shows (the first of its
    /// `AppleLanguages`), when known. Pane names are matched in English,
    /// so another language refuses System Settings as a whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_language: Option<String>,
}

/// One removable bundle-id entry.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct RefusedApp {
    pub bundle_id: String,
    pub label: String,
}

/// Why a target is refused.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RefusalReason {
    /// On the always-refused list by bundle id.
    App { bundle_id: String, label: String },
    /// A refused System Settings pane.
    SettingsPane { pane: String },
    /// A fixed entry (authentication dialogs, login window, Familiar for Mac).
    Fixed { label: String },
    /// System Settings shows another language than English, so its refused
    /// panes cannot be recognized by name: it is refused as a whole.
    SettingsLanguage { language: String },
    /// One fixed window of an app that is otherwise usable: the Familiar
    /// browser extension's own prompts, which are for the user (M5).
    Window { label: String },
}

impl RefusalReason {
    pub fn message(&self) -> String {
        match self {
            RefusalReason::App { label, .. } => {
                format!("{label} is on the always-refused list.")
            }
            RefusalReason::SettingsPane { pane } => {
                let os = crate::os::Os::CURRENT;
                format!(
                    "the {} {} {pane:?} is on the always-refused list.",
                    os.settings_app(),
                    os.settings_page().0
                )
            }
            RefusalReason::Fixed { label } => {
                format!("{label} is always refused to agents.")
            }
            RefusalReason::SettingsLanguage { language } => format!(
                "System Settings is shown in {language:?}, and the refused System Settings panes are recognized only by their English names."
            ),
            RefusalReason::Window { label } => {
                format!("{label} is always refused to agents: it is for the user to answer.")
            }
        }
    }

    /// Whether an agent may still close this target's windows (through
    /// their own close button) or quit the app (DECISIONS 28): yes for the
    /// removable list (apps and System Settings panes), never for a fixed
    /// entry (quitting the login window would log the user out).
    pub fn allows_close_and_quit(&self) -> bool {
        !matches!(
            self,
            RefusalReason::Fixed { .. } | RefusalReason::Window { .. }
        )
    }

    /// The `refused_app` error for this reason. It says whether the whole
    /// app is refused or only the pane System Settings shows, and for a
    /// pane, that the user (not the agent) can switch to another one. For
    /// an entry of the removable list it adds that closing a window or
    /// quitting the app is still allowed (DECISIONS 28).
    pub fn to_error(&self) -> ToolError {
        match self {
            RefusalReason::SettingsPane { .. } => {
                let os = crate::os::Os::CURRENT;
                let app = os.settings_app();
                let (page, example) = os.settings_page();
                ToolError::new(
                    ErrorCode::RefusedApp,
                    format!(
                        "{} Only that {page} is refused, not {app} as a whole: its other {page}s can be used.",
                        self.message()
                    ),
                )
                .with_details(format!(
                    "If the task needs {app}, ask the user to switch it to another {page} (for example {example}), then call again. Do not switch it yourself. {}",
                    crate::os::localize(CLOSE_AND_QUIT)
                ))
            }
            RefusalReason::App { .. } | RefusalReason::SettingsLanguage { .. } => ToolError::new(
                ErrorCode::RefusedApp,
                format!("{} The whole app is refused, every window.", self.message()),
            )
            .with_details(crate::os::localize(CLOSE_AND_QUIT)),
            RefusalReason::Fixed { .. } => ToolError::new(
                ErrorCode::RefusedApp,
                format!("{} The whole app is refused, every window.", self.message()),
            ),
            RefusalReason::Window { .. } => ToolError::new(
                ErrorCode::RefusedApp,
                format!(
                    "{} Only this window is refused; the app's other windows can be used.",
                    self.message()
                ),
            ),
        }
    }
}

impl fmt::Display for RefusalReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

/// What is still allowed on an app of the removable list (DECISIONS 28).
pub const CLOSE_AND_QUIT: &str = "Only closing one of its windows (mac_window with action close, which presses only that window's close button and reads nothing in it) or quitting it (mac_quit) is allowed; nothing else.";

/// Default refused apps (DESIGN 11.3).
pub const DEFAULT_REFUSED_APPS: &[(&str, &str)] = &[
    ("com.apple.Passwords", "Passwords"),
    ("com.1password.1password", "1Password"),
    ("com.agilebits.onepassword7", "1Password 7"),
    ("com.bitwarden.desktop", "Bitwarden"),
    ("com.dashlane.dashlanephonefinal", "Dashlane"),
    ("org.keepassxc.keepassxc", "KeePassXC"),
    ("in.sinew.Enpass-Desktop", "Enpass"),
    ("me.proton.pass.electron", "Proton Pass"),
    ("com.apple.keychainaccess", "Keychain Access"),
];

/// Processes that belong to a refused app but carry their own bundle id
/// (no common prefix, not inside its bundle on disk): refused whenever the
/// app is, whatever the stored list says about them.
pub const KNOWN_HELPERS: &[(&str, &str)] = &[
    ("com.apple.Passwords", "com.apple.Passwords.MenuBarExtra"),
    (
        "com.agilebits.onepassword7",
        "2BUA8C4S2C.com.agilebits.onepassword7-helper",
    ),
    ("me.proton.pass.electron", "me.proton.pass.catalyst"),
];

/// True when `id` is the listed bundle id `listed`, a bundle id under it
/// (`listed.` followed by more), or a known helper of it.
pub fn bundle_id_covered(listed: &str, id: &str) -> bool {
    if id.eq_ignore_ascii_case(listed) {
        return true;
    }
    let (l, i) = (listed.to_ascii_lowercase(), id.to_ascii_lowercase());
    if i.len() > l.len() + 1 && i.starts_with(&l) && i.as_bytes()[l.len()] == b'.' {
        return true;
    }
    KNOWN_HELPERS
        .iter()
        .any(|(app, helper)| app.eq_ignore_ascii_case(listed) && helper.eq_ignore_ascii_case(id))
}

/// True when `language` (a BCP 47 tag such as `en-GB` or `de`) is English.
pub fn is_english(language: &str) -> bool {
    let l = language.trim().to_ascii_lowercase();
    l == "en" || l.starts_with("en-") || l.starts_with("en_")
}

/// Default refused System Settings panes: the sidebar names, plus the titles
/// of Privacy & Security sub-panes, which become the window title.
pub const DEFAULT_REFUSED_PANES: &[&str] = &[
    "Privacy & Security",
    "Passwords",
    "Users & Groups",
    "Login Items & Extensions",
    "Lock Screen",
    "Screen & System Audio Recording",
    "Full Disk Access",
    "Input Monitoring",
    "Automation",
    "Location Services",
    "Developer Tools",
    "App Management",
    "Files & Folders",
    "FileVault",
];

/// Fixed entries by bundle id: never removable.
pub const FIXED_BUNDLE_IDS: &[(&str, &str)] = &[
    ("io.heretik.familiar-mac", "Familiar for Mac"),
    ("io.heretik.familiar-mac.dev", "Familiar for Mac (dev)"),
    ("com.apple.SecurityAgent", "The authentication dialog"),
    ("com.apple.loginwindow", "The login window"),
    ("com.apple.coreautha", "The authentication dialog"),
    (
        "com.apple.LocalAuthentication.UIAgent",
        "The authentication dialog",
    ),
];

/// Fixed entries by process name (for processes without a bundle id).
pub const FIXED_PROCESS_NAMES: &[(&str, &str)] = &[
    ("SecurityAgent", "The authentication dialog"),
    ("loginwindow", "The login window"),
    ("coreautha", "The authentication dialog"),
    ("coreauthd", "The authentication dialog"),
];

/// Why a list change was not made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyError {
    /// The entry is fixed and cannot be removed.
    Fixed(String),
}

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PolicyError::Fixed(id) => write!(f, "{id} is a fixed entry and cannot be removed"),
        }
    }
}

impl std::error::Error for PolicyError {}

/// The removable part of the list, as stored in settings, plus the fixed checks.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct RefusedRules {
    pub apps: Vec<RefusedApp>,
    pub settings_panes: Vec<String>,
}

impl Default for RefusedRules {
    fn default() -> Self {
        RefusedRules::defaults()
    }
}

impl RefusedRules {
    /// The list as it starts: on and pre-filled.
    pub fn defaults() -> RefusedRules {
        RefusedRules {
            apps: DEFAULT_REFUSED_APPS
                .iter()
                .map(|(id, label)| RefusedApp {
                    bundle_id: id.to_string(),
                    label: label.to_string(),
                })
                .collect(),
            settings_panes: DEFAULT_REFUSED_PANES
                .iter()
                .map(|s| s.to_string())
                .collect(),
        }
    }

    /// An empty removable list (the fixed entries still apply).
    pub fn cleared() -> RefusedRules {
        RefusedRules {
            apps: Vec::new(),
            settings_panes: Vec::new(),
        }
    }

    /// True when `bundle_id` is a fixed entry.
    pub fn is_fixed(bundle_id: &str) -> bool {
        FIXED_BUNDLE_IDS
            .iter()
            .any(|(id, _)| id.eq_ignore_ascii_case(bundle_id))
    }

    /// Adds a bundle id (no duplicate).
    pub fn add_app(&mut self, bundle_id: &str, label: &str) {
        if !self
            .apps
            .iter()
            .any(|a| a.bundle_id.eq_ignore_ascii_case(bundle_id))
        {
            self.apps.push(RefusedApp {
                bundle_id: bundle_id.to_string(),
                label: label.to_string(),
            });
        }
    }

    /// Removes a bundle id; fixed entries cannot be removed. Returns whether it was listed.
    pub fn remove_app(&mut self, bundle_id: &str) -> Result<bool, PolicyError> {
        if Self::is_fixed(bundle_id) {
            return Err(PolicyError::Fixed(bundle_id.to_string()));
        }
        let before = self.apps.len();
        self.apps
            .retain(|a| !a.bundle_id.eq_ignore_ascii_case(bundle_id));
        Ok(self.apps.len() != before)
    }

    /// Removes a System Settings pane. Returns whether it was listed.
    pub fn remove_pane(&mut self, pane: &str) -> bool {
        let n = normalize_title(pane);
        let before = self.settings_panes.len();
        self.settings_panes.retain(|p| normalize_title(p) != n);
        self.settings_panes.len() != before
    }

    /// Clears every removable entry; the fixed entries stay.
    pub fn clear(&mut self) {
        *self = RefusedRules::cleared();
    }

    /// Whether the target is refused, and why. Fixed entries are checked first
    /// and cannot be turned off.
    pub fn check(&self, t: &TargetIdentity) -> Option<RefusalReason> {
        // The process's own bundle id, then the bundles it lies inside.
        let ids: Vec<&str> = t
            .bundle_id
            .iter()
            .chain(t.containers.iter())
            .map(String::as_str)
            .collect();
        // Fixed entries match exactly: Familiar's own test fixture
        // (`io.heretik.familiar-mac.fixture`) is not part of the app.
        for id in &ids {
            if let Some((_, label)) = FIXED_BUNDLE_IDS
                .iter()
                .find(|(f, _)| f.eq_ignore_ascii_case(id))
            {
                return Some(RefusalReason::Fixed {
                    label: label.to_string(),
                });
            }
        }
        if t.bundle_id.is_none()
            && let Some((_, label)) = FIXED_PROCESS_NAMES.iter().find(|(n, _)| *n == t.name)
        {
            return Some(RefusalReason::Fixed {
                label: label.to_string(),
            });
        }
        for id in &ids {
            if let Some(a) = self
                .apps
                .iter()
                .find(|a| a.bundle_id.eq_ignore_ascii_case(id))
                .or_else(|| {
                    self.apps
                        .iter()
                        .find(|a| bundle_id_covered(&a.bundle_id, id))
                })
            {
                return Some(RefusalReason::App {
                    bundle_id: a.bundle_id.clone(),
                    label: a.label.clone(),
                });
            }
        }
        if t.bundle_id
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(SYSTEM_SETTINGS_ID))
            && !self.settings_panes.is_empty()
        {
            if let Some(lang) = &t.settings_language
                && !is_english(lang)
            {
                return Some(RefusalReason::SettingsLanguage {
                    language: lang.clone(),
                });
            }
            for candidate in [&t.settings_pane, &t.window_title].into_iter().flatten() {
                let c = normalize_title(candidate);
                if let Some(p) = self.settings_panes.iter().find(|p| normalize_title(p) == c) {
                    return Some(RefusalReason::SettingsPane { pane: p.clone() });
                }
            }
        }
        None
    }
}

/// Whether a step the background cannot do may bring its app forward for
/// that step alone (DECISIONS 25, DESIGN 8.1). Ordered from loosest to
/// strictest.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "snake_case")]
pub enum Activation {
    /// Bring the app forward for the step, then give focus back, but only
    /// while the user is idle.
    #[default]
    Allow,
    /// Never: the step fails with `needs_foreground`.
    Never,
}

/// The default idle time before a step may bring an app forward.
pub const DEFAULT_USER_IDLE_MS: u64 = 2_000;

/// The settings the engine needs to bring an app forward for one step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivationRules {
    pub activation: Activation,
    /// The user counts as active when the last real input (keyboard, mouse
    /// or trackpad) came less than this many milliseconds ago.
    pub user_idle_ms: u64,
}

impl Default for ActivationRules {
    fn default() -> Self {
        ActivationRules {
            activation: Activation::Allow,
            user_idle_ms: DEFAULT_USER_IDLE_MS,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str) -> TargetIdentity {
        TargetIdentity {
            pid: 100,
            bundle_id: Some(id.to_string()),
            name: id.rsplit('.').next().unwrap().to_string(),
            ..Default::default()
        }
    }

    fn settings(pane: Option<&str>, title: Option<&str>) -> TargetIdentity {
        TargetIdentity {
            pid: 200,
            bundle_id: Some(SYSTEM_SETTINGS_ID.into()),
            name: "System Settings".into(),
            settings_pane: pane.map(String::from),
            window_title: title.map(String::from),
            ..Default::default()
        }
    }

    #[test]
    fn refuses_every_default_bundle_id() {
        let r = RefusedRules::defaults();
        for (id, label) in DEFAULT_REFUSED_APPS {
            let why = r.check(&app(id)).unwrap_or_else(|| panic!("{id} allowed"));
            assert_eq!(
                why,
                RefusalReason::App {
                    bundle_id: id.to_string(),
                    label: label.to_string()
                }
            );
            let e = why.to_error();
            assert_eq!(e.code, ErrorCode::RefusedApp);
            // App-wide, and said so; no pane advice, only what is still
            // allowed (DECISIONS 28).
            assert!(e.message.contains("The whole app is refused"), "{e}");
            assert_eq!(e.details.as_deref(), Some(CLOSE_AND_QUIT), "{e}");
            assert!(why.allows_close_and_quit());
        }
        let fixed = RefusalReason::Fixed {
            label: "Familiar for Mac".into(),
        };
        assert!(!fixed.allows_close_and_quit());
        let fixed = fixed.to_error();
        assert!(
            fixed.message.contains("The whole app is refused"),
            "{fixed}"
        );
        // A fixed entry offers nothing, not even closing or quitting.
        assert!(fixed.details.is_none(), "{fixed}");
        // Case does not matter.
        assert!(r.check(&app("COM.APPLE.KEYCHAINACCESS")).is_some());
        assert!(r.check(&app("com.apple.TextEdit")).is_none());
    }

    #[test]
    fn matches_privacy_panes_by_name() {
        let r = RefusedRules::defaults();
        let why = r.check(&settings(Some("Privacy & Security"), Some("Accessibility")));
        assert_eq!(
            why,
            Some(RefusalReason::SettingsPane {
                pane: "Privacy & Security".into()
            })
        );
        assert!(
            r.check(&settings(Some("privacy  &  security"), None))
                .is_some()
        );
        assert!(
            r.check(&settings(None, Some("Screen & System Audio Recording")))
                .is_some()
        );
        assert!(r.check(&settings(Some("Users & Groups"), None)).is_some());
        assert!(r.check(&settings(Some("Lock Screen"), None)).is_some());
        assert!(
            r.check(&settings(Some("Login Items & Extensions"), None))
                .is_some()
        );
        // General panes stay usable, including the general Accessibility pane.
        assert!(r.check(&settings(Some("General"), Some("About"))).is_none());
        assert!(
            r.check(&settings(Some("Accessibility"), Some("Accessibility")))
                .is_none()
        );
        // The error says only the pane is refused, and that the user can
        // switch panes; the agent is told not to.
        let e = why.unwrap().to_error();
        assert_eq!(e.code, ErrorCode::RefusedApp);
        assert!(
            e.message
                .contains("Only that pane is refused, not System Settings as a whole"),
            "{e}"
        );
        assert!(!e.message.contains("whole app is refused"), "{e}");
        let d = e.details.unwrap();
        assert!(
            d.contains("ask the user to switch it to another pane"),
            "{d}"
        );
        assert!(d.contains("Do not switch it yourself"), "{d}");
        assert!(d.ends_with(CLOSE_AND_QUIT), "{d}");
        // The pane rule only applies to System Settings.
        let mut other = app("com.apple.TextEdit");
        other.window_title = Some("Privacy & Security".into());
        assert!(r.check(&other).is_none());
    }

    #[test]
    fn fixed_entries_cannot_be_removed_or_cleared() {
        let mut r = RefusedRules::defaults();
        assert_eq!(
            r.remove_app("io.heretik.familiar-mac"),
            Err(PolicyError::Fixed("io.heretik.familiar-mac".into()))
        );
        assert!(r.remove_app("IO.HERETIK.FAMILIAR-MAC.DEV").is_err());
        r.clear();
        assert!(r.apps.is_empty() && r.settings_panes.is_empty());
        for (id, _) in FIXED_BUNDLE_IDS {
            assert!(
                matches!(r.check(&app(id)), Some(RefusalReason::Fixed { .. })),
                "{id} not refused after clear"
            );
        }
        for (name, _) in FIXED_PROCESS_NAMES {
            let t = TargetIdentity {
                pid: 1,
                name: name.to_string(),
                ..Default::default()
            };
            assert!(r.check(&t).is_some(), "{name}");
        }
        // Even a stored list that omits them changes nothing.
        let stored: RefusedRules =
            serde_json::from_str(r#"{"apps":[],"settings_panes":[]}"#).unwrap();
        assert!(stored.check(&app("io.heretik.familiar-mac")).is_some());
    }

    #[test]
    fn removable_entries_can_be_removed_and_restored() {
        let mut r = RefusedRules::defaults();
        assert_eq!(r.remove_app("com.apple.keychainaccess"), Ok(true));
        assert!(r.check(&app("com.apple.keychainaccess")).is_none());
        assert_eq!(r.remove_app("com.apple.keychainaccess"), Ok(false));
        r.add_app("com.example.vault", "Vault");
        r.add_app("com.example.vault", "Vault");
        assert_eq!(
            r.apps
                .iter()
                .filter(|a| a.bundle_id == "com.example.vault")
                .count(),
            1
        );
        assert!(r.check(&app("com.example.vault")).is_some());
        assert!(r.remove_pane("privacy & security"));
        assert!(
            r.check(&settings(Some("Privacy & Security"), None))
                .is_none()
        );
        assert_eq!(RefusedRules::default(), RefusedRules::defaults());
        let json = serde_json::to_string(&RefusedRules::defaults()).unwrap();
        assert_eq!(
            serde_json::from_str::<RefusedRules>(&json).unwrap(),
            RefusedRules::defaults()
        );
    }

    #[test]
    fn helpers_and_bundles_inside_a_refused_app_are_refused() {
        let r = RefusedRules::defaults();
        // A bundle id under a listed one, and a known helper with its own id.
        for id in [
            "com.apple.Passwords.MenuBarExtra",
            "COM.APPLE.PASSWORDS.menubarextra",
            "me.proton.pass.catalyst",
            "2BUA8C4S2C.com.agilebits.onepassword7-helper",
        ] {
            assert!(
                matches!(r.check(&app(id)), Some(RefusalReason::App { .. })),
                "{id} allowed"
            );
        }
        // Only a whole dotted component counts as "under".
        assert!(r.check(&app("com.apple.PasswordsHelperish")).is_none());
        assert!(r.check(&app("com.apple.Password")).is_none());
        // A process inside a refused app's bundle, whatever its own id.
        let mut t = app("com.example.loginitem");
        t.path =
            Some("/System/Applications/Passwords.app/Contents/Library/LoginItems/X.app".into());
        assert!(r.check(&t).is_none());
        t.containers = vec!["com.apple.Passwords".into()];
        assert_eq!(
            r.check(&t),
            Some(RefusalReason::App {
                bundle_id: "com.apple.Passwords".into(),
                label: "Passwords".into()
            })
        );
        // The helper goes with its app: allowed once the app is removed.
        let mut r2 = RefusedRules::defaults();
        r2.remove_app("me.proton.pass.electron").unwrap();
        assert!(r2.check(&app("me.proton.pass.catalyst")).is_none());
        // Fixed entries match exactly, so the test fixture stays usable;
        // inside Familiar's own bundle is still Familiar.
        assert!(r.check(&app("io.heretik.familiar-mac.fixture")).is_none());
        let mut inside = app("com.example.inside");
        inside.containers = vec!["io.heretik.familiar-mac".into()];
        assert!(matches!(
            r.check(&inside),
            Some(RefusalReason::Fixed { .. })
        ));
    }

    #[test]
    fn system_settings_in_another_language_is_refused_as_a_whole() {
        let r = RefusedRules::defaults();
        let mut t = settings(
            Some("Datenschutz & Sicherheit"),
            Some("Datenschutz & Sicherheit"),
        );
        // Unknown language: matched by name only (here: no match).
        assert!(r.check(&t).is_none());
        t.settings_language = Some("de-DE".into());
        let why = r.check(&t).expect("refused");
        assert_eq!(
            why,
            RefusalReason::SettingsLanguage {
                language: "de-DE".into()
            }
        );
        let e = why.to_error();
        assert_eq!(e.code, ErrorCode::RefusedApp);
        assert!(e.message.contains("English names"), "{e}");
        assert!(e.message.contains("The whole app is refused"), "{e}");
        assert!(why.allows_close_and_quit());
        // Even on General: no pane can be told apart in German.
        let mut g = settings(Some("Allgemein"), Some("Allgemein"));
        g.settings_language = Some("de".into());
        assert!(r.check(&g).is_some());
        // English in any region keeps the per-pane rule.
        for l in ["en", "en-GB", "en_US", "EN-au"] {
            let mut e = settings(Some("General"), Some("General"));
            e.settings_language = Some(l.into());
            assert!(r.check(&e).is_none(), "{l}");
            e.settings_pane = Some("Privacy & Security".into());
            assert!(
                matches!(r.check(&e), Some(RefusalReason::SettingsPane { .. })),
                "{l}"
            );
        }
        assert!(!is_english("eng") && !is_english("fr-CA"));
        // With no pane on the list there is nothing to recognize.
        let mut cleared = RefusedRules::defaults();
        cleared.settings_panes.clear();
        assert!(cleared.check(&g).is_none());
        // The rule only applies to System Settings.
        let mut other = app("com.apple.TextEdit");
        other.settings_language = Some("de".into());
        assert!(r.check(&other).is_none());
    }
}
