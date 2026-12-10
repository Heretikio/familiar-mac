//! The Linux refused list (LINUX-VIABILITY 4.7, LINUX-SPIKES spikes 2 and 4).
//!
//! Four layers, checked in this order:
//!
//! 1. [`FIXED`]: never removable. GNOME Shell itself (it draws the polkit
//!    dialog, keyring prompts, the lock screen and the sharing indicator),
//!    the desktop portals (they draw the consent dialogs for input and
//!    capture), the keyring and pinentry prompters, ssh askpass helpers,
//!    polkit agents, and Familiar itself.
//! 2. The settings store's own list (user additions; its Mac defaults never
//!    match a Linux app).
//! 3. [`DEFAULT_REFUSED`]: password managers by desktop app id (or the
//!    executable's name for a non-Flatpak install).
//! 4. [`REFUSED_PANELS`]: GNOME Settings windows whose panel is Privacy and
//!    Security (and its sub-pages), Users, Online Accounts, Sharing, Remote
//!    Desktop or Accessibility, judged from the selected panel or the
//!    window title, re-checked on every call as the Mac does for System
//!    Settings panes.
//!
//! On top of that, the app-action rules (LINUX-SPIKES spike 2): GTK 4.22
//! exports actions such as `view.delete-permanently-shortcut`,
//! `view.move-to-trash`, `row.empty-trash` and `row.format` as one-call
//! actions, so an AT-SPI or `org.gtk.Actions` action whose name contains
//! one of [`DESTRUCTIVE_WORDS`] is refused unless a setting allows that
//! name. The rules read names, not intent: `delete-word` in a text view is
//! refused, `new-tab` is not. `launch-panel` to a refused Settings panel is
//! refused whatever the allow list says, and every action of a refused app
//! too. A password field (`password text`) is never read or typed into
//! under any setting; [`is_password_role`] names it for the backend.
//!
//! Layers 3 and 4 are not removable through settings yet (the stored list
//! holds Mac bundle ids); that is the stricter choice until settings get a
//! per-system list.
//!
//! Pure: no system call, so fm-linux compiles this file into its tests on
//! the Mac as well.

use std::sync::Arc;

use fm_proto::handler::Refusals;
use fm_proto::policy::{ActivationRules, RefusalReason, TargetIdentity};
use fm_proto::text::normalize_title;

/// Default refused entries by desktop app id or executable name, with the
/// name shown in the refusal (password managers, LINUX-VIABILITY 4.7).
pub const DEFAULT_REFUSED: &[(&str, &str)] = &[
    ("org.keepassxc.KeePassXC", "KeePassXC"),
    ("keepassxc", "KeePassXC"),
    ("com.onepassword.OnePassword", "1Password"),
    ("1password", "1Password"),
    ("com.bitwarden.desktop", "Bitwarden"),
    ("bitwarden", "Bitwarden"),
    ("me.proton.Pass", "Proton Pass"),
    ("proton-pass", "Proton Pass"),
    ("enpass", "Enpass"),
    ("org.gnome.World.Secrets", "Secrets"),
    ("secrets", "Secrets"),
    ("org.gnome.seahorse.Application", "Passwords and Keys"),
    ("seahorse", "Passwords and Keys"),
    ("org.kde.kwalletmanager5", "KWalletManager"),
    ("org.kde.kwalletmanager", "KWalletManager"),
    ("kwalletmanager5", "KWalletManager"),
    ("kwalletmanager", "KWalletManager"),
];

/// Always refused, never removable: patterns over the app id, the app name
/// and the executable's name. A `*` at either end matches anything there.
pub const FIXED: &[(&str, &str)] = &[
    (
        "org.gnome.Shell",
        "GNOME Shell (the top bar, the lock screen and the system's password dialogs)",
    ),
    (
        "gnome-shell",
        "GNOME Shell (the top bar, the lock screen and the system's password dialogs)",
    ),
    (
        "xdg-desktop-portal*",
        "The desktop portal (its dialogs grant screen and input access)",
    ),
    (
        "org.freedesktop.impl.portal.*",
        "The desktop portal (its dialogs grant screen and input access)",
    ),
    ("gcr-prompter", "The keyring password prompt"),
    ("gcr4-prompter", "The keyring password prompt"),
    (
        "org.gnome.keyring.SystemPrompter",
        "The keyring password prompt",
    ),
    (
        "org.gnome.keyring.PrivatePrompter",
        "The keyring password prompt",
    ),
    ("pinentry*", "The pinentry password prompt"),
    ("*askpass*", "An ssh password prompt"),
    ("*polkit*", "A polkit password dialog"),
    ("familiar-desktop", "Familiar for Linux"),
    ("familiar-desktop-app", "Familiar for Linux"),
    ("io.heretik.familiar-mac", "Familiar for Linux"),
    ("io.heretik.familiar-mac.dev", "Familiar for Linux (dev)"),
];

/// GNOME Settings, by app id and by executable.
pub const SETTINGS_APP_IDS: &[&str] = &["org.gnome.Settings", "gnome-control-center"];

/// Refused GNOME Settings panels: the panel id (`launch-panel`'s argument)
/// and the title the window shows. Privacy and Security's sub-pages are
/// listed because each becomes the visible page.
pub const REFUSED_PANELS: &[(&str, &str)] = &[
    ("privacy", "Privacy & Security"),
    ("location", "Location"),
    ("camera", "Camera"),
    ("microphone", "Microphone"),
    ("screen", "Screen Lock"),
    ("lock", "Screen Lock"),
    ("usage", "File History & Trash"),
    ("diagnostics", "Diagnostics"),
    ("thunderbolt", "Thunderbolt"),
    ("firmware-security", "Device Security"),
    ("users", "Users"),
    ("online-accounts", "Online Accounts"),
    ("sharing", "Sharing"),
    ("remote-desktop", "Remote Desktop"),
    ("universal-access", "Accessibility"),
    ("accessibility", "Accessibility"),
];

/// Words that refuse an app action by name unless a setting allows it.
pub const DESTRUCTIVE_WORDS: &[&str] = &[
    "delete", "trash", "format", "empty", "quit", "kill", "unmount", "eject",
];

/// Whether `pattern` (with an optional `*` at either end) matches `value`,
/// ignoring case.
fn pattern_matches(pattern: &str, value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    let p = pattern.to_ascii_lowercase();
    let v = value.to_ascii_lowercase();
    match (p.strip_prefix('*'), p.strip_suffix('*')) {
        (Some(_), Some(_)) if p.len() >= 2 => v.contains(&p[1..p.len() - 1]),
        (Some(tail), _) => v.ends_with(tail),
        (_, Some(head)) => v.starts_with(head),
        _ => v == p,
    }
}

/// The names a target is known by: app id, app name, executable name.
fn names(t: &TargetIdentity) -> impl Iterator<Item = &str> {
    let exe = t
        .path
        .as_deref()
        .map(|p| p.trim_end_matches('/').rsplit('/').next().unwrap_or(p));
    t.bundle_id
        .as_deref()
        .into_iter()
        .chain(std::iter::once(t.name.as_str()))
        .chain(exe)
}

/// A fixed entry, if the target is one.
pub fn fixed_refusal(t: &TargetIdentity) -> Option<RefusalReason> {
    names(t).find_map(|n| {
        FIXED
            .iter()
            .find(|(p, _)| pattern_matches(p, n))
            .map(|(_, label)| RefusalReason::Fixed {
                label: label.to_string(),
            })
    })
}

/// A default entry (password managers), if the target is one.
pub fn default_refusal(t: &TargetIdentity) -> Option<RefusalReason> {
    names(t).find_map(|n| {
        DEFAULT_REFUSED
            .iter()
            .find(|(id, _)| id.eq_ignore_ascii_case(n))
            .map(|(id, label)| RefusalReason::App {
                bundle_id: id.to_string(),
                label: label.to_string(),
            })
    })
}

/// Whether the target is GNOME Settings.
pub fn is_settings_app(t: &TargetIdentity) -> bool {
    let mut n = t.bundle_id.as_deref().into_iter().chain(
        t.path
            .as_deref()
            .map(|p| p.trim_end_matches('/').rsplit('/').next().unwrap_or(p)),
    );
    n.any(|n| SETTINGS_APP_IDS.iter().any(|s| s.eq_ignore_ascii_case(n)))
}

/// `privacy & security` and `privacy and security` compare equal.
fn panel_key(s: &str) -> String {
    normalize_title(s).replace(" & ", " and ").replace('_', "-")
}

/// The refused panel `panel` names (by id or by title), as its title.
pub fn panel_refused(panel: &str) -> Option<&'static str> {
    let k = panel_key(panel);
    if k.is_empty() {
        return None;
    }
    REFUSED_PANELS
        .iter()
        .find(|(id, title)| panel_key(id) == k || panel_key(title) == k)
        .map(|(_, title)| *title)
}

/// A refused Settings panel shown by the target's window, if any.
pub fn settings_refusal(t: &TargetIdentity) -> Option<RefusalReason> {
    if !is_settings_app(t) {
        return None;
    }
    [&t.settings_pane, &t.window_title]
        .into_iter()
        .flatten()
        .find_map(|c| panel_refused(c))
        .map(|title| RefusalReason::SettingsPane {
            pane: title.to_string(),
        })
}

/// The Linux layers without the settings store: fixed, defaults, panels.
pub fn check(t: &TargetIdentity) -> Option<RefusalReason> {
    fixed_refusal(t)
        .or_else(|| default_refusal(t))
        .or_else(|| settings_refusal(t))
}

/// The daemon's [`Refusals`]: the fixed Linux entries first, then the
/// settings store (user additions, activation rules), then the Linux
/// defaults and the Settings panels.
pub struct LinuxRefusals {
    pub settings: Arc<dyn Refusals>,
}

impl LinuxRefusals {
    pub fn new(settings: Arc<dyn Refusals>) -> LinuxRefusals {
        LinuxRefusals { settings }
    }
}

impl Refusals for LinuxRefusals {
    fn check(&self, t: &TargetIdentity) -> Option<RefusalReason> {
        fixed_refusal(t)
            .or_else(|| self.settings.check(t))
            .or_else(|| default_refusal(t))
            .or_else(|| settings_refusal(t))
    }

    fn activation(&self) -> ActivationRules {
        self.settings.activation()
    }

    // The settings the store answers pass through unchanged.

    fn takeover_gate(&self) -> fm_proto::approval::TakeoverGate {
        self.settings.takeover_gate()
    }

    fn ask_takeover(
        &self,
        ctx: &fm_proto::handler::CallContext,
        app: Option<&TargetIdentity>,
        what: &str,
    ) -> Result<(), fm_proto::errors::ToolError> {
        self.settings.ask_takeover(ctx, app, what)
    }

    fn password_typing_allowed(&self) -> bool {
        self.settings.password_typing_allowed()
    }

    fn restore_after_takeover(&self) -> bool {
        self.settings.restore_after_takeover()
    }

    fn approval_words(&self) -> &'static str {
        self.settings.approval_words()
    }

    /// The default table and the fixed entries without a pattern, so that
    /// opening KeePassXC by name is refused before it starts.
    fn refused_names(&self) -> Vec<(String, String)> {
        DEFAULT_REFUSED
            .iter()
            .chain(FIXED.iter())
            .filter(|(id, _)| !id.contains('*'))
            .map(|(id, label)| (id.to_string(), label.to_string()))
            .collect()
    }
}

// --- app actions --------------------------------------------------------------

/// Splits a GAction detailed name into its name and target: `name::target`
/// (a string target) or `name(variant)`. `app.launch-panel(('privacy', @av
/// []))` gives `app.launch-panel` and `('privacy', @av [])`.
pub fn split_detailed(action: &str) -> (&str, Option<&str>) {
    if let Some((n, t)) = action.split_once("::") {
        return (n, Some(t));
    }
    // An unclosed `(` still starts a target, so a cut-off one stays
    // unreadable instead of becoming part of the name.
    if let Some(i) = action.find('(') {
        let t = &action[i + 1..];
        return (&action[..i], Some(t.strip_suffix(')').unwrap_or(t)));
    }
    (action, None)
}

/// The panel a `launch-panel` target names: the first quoted string, or the
/// whole target when it is a bare word (`launch-panel::privacy`).
pub fn panel_of_target(target: &str) -> Option<String> {
    let t = target.trim();
    if let Some(i) = t.find(['\'', '"']) {
        let quote = t[i..].chars().next()?;
        let mut out = String::new();
        let mut chars = t[i + 1..].chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => out.push(chars.next()?),
                c if c == quote => return Some(out),
                c => out.push(c),
            }
        }
        return None;
    }
    let word: String = t
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    (!word.is_empty() && word.len() == t.len()).then_some(word)
}

/// The destructive word an action name contains, if any. Only the name is
/// read, never its target (a file name in a target is app content).
pub fn destructive_word(action: &str) -> Option<&'static str> {
    let (name, _) = split_detailed(action);
    let n = name.to_ascii_lowercase();
    DESTRUCTIVE_WORDS.iter().copied().find(|w| n.contains(w))
}

/// Whether `action` is on the allow list: by its exact name, with or
/// without the group prefix (`view.delete-word` or `delete-word`).
fn allowed_by(action: &str, allowed: &[String]) -> bool {
    let (name, _) = split_detailed(action);
    let bare = name.split_once('.').map_or(name, |(_, b)| b);
    allowed
        .iter()
        .any(|a| a.eq_ignore_ascii_case(name) || a.eq_ignore_ascii_case(bare))
}

/// The default action-name rule, with nothing allowed.
pub fn action_refused(action: &str) -> bool {
    action_refused_unless(action, &[])
}

/// The action-name rule with an allow list from settings.
pub fn action_refused_unless(action: &str, allowed: &[String]) -> bool {
    destructive_word(action).is_some() && !allowed_by(action, allowed)
}

/// Why an app action is not sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionRefusal {
    /// The app itself is refused (fixed or default entry).
    App(RefusalReason),
    /// `launch-panel` to a refused Settings panel (its title).
    Panel(&'static str),
    /// The name contains a destructive word and no setting allows it.
    Name { word: &'static str },
}

impl ActionRefusal {
    /// One line for the log and the audit.
    pub fn describe(&self, action: &str) -> String {
        match self {
            ActionRefusal::App(r) => format!("{action:?} refused: {}", r.message()),
            ActionRefusal::Panel(p) => {
                format!("{action:?} refused: it opens the refused Settings panel {p:?}")
            }
            ActionRefusal::Name { word } => format!(
                "{action:?} refused: its name contains {word:?}, and no setting allows that action"
            ),
        }
    }
}

/// Whether the app action `action` (a GAction detailed name, or an AT-SPI
/// action name) of the app `app_id` must not be sent, and why. The app and
/// panel rules hold whatever `allowed` says.
pub fn app_action_refusal(
    app_id: Option<&str>,
    action: &str,
    allowed: &[String],
) -> Option<ActionRefusal> {
    if let Some(id) = app_id {
        let t = TargetIdentity {
            bundle_id: Some(id.to_string()),
            name: id.to_string(),
            ..Default::default()
        };
        if let Some(r) = fixed_refusal(&t).or_else(|| default_refusal(&t)) {
            return Some(ActionRefusal::App(r));
        }
    }
    let (name, target) = split_detailed(action);
    let settings =
        app_id.is_none_or(|id| SETTINGS_APP_IDS.iter().any(|s| s.eq_ignore_ascii_case(id)));
    if settings && name.rsplit('.').next() == Some("launch-panel") {
        match target.map(panel_of_target) {
            // A target that cannot be read could name any panel.
            Some(None) => return Some(ActionRefusal::Panel("an unreadable panel")),
            Some(Some(p)) => {
                if let Some(title) = panel_refused(&p) {
                    return Some(ActionRefusal::Panel(title));
                }
            }
            None => {}
        }
    }
    if allowed_by(action, allowed) {
        return None;
    }
    destructive_word(action).map(|word| ActionRefusal::Name { word })
}

/// Whether Familiar may not end the app `app_id` at all (its own
/// `desktop_quit`, which goes through `terminate` and not through the
/// action-name rule): only fixed entries, as on the Mac (DECISIONS 28).
pub fn terminate_refused(app_id: Option<&str>) -> bool {
    app_id.is_some_and(|id| {
        fixed_refusal(&TargetIdentity {
            bundle_id: Some(id.to_string()),
            name: id.to_string(),
            ..Default::default()
        })
        .is_some()
    })
}

/// Whether an AT-SPI role (or the AX subrole it maps to) is a password
/// field, which is never read or typed into under any setting.
pub fn is_password_role(role: &str) -> bool {
    let r = role.trim().to_ascii_lowercase().replace(['_', '-'], " ");
    matches!(
        r.as_str(),
        "password text" | "role password text" | "axsecuretextfield"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_proto::errors::ErrorCode;
    use fm_proto::policy::RefusedRules;

    fn app(id: &str) -> TargetIdentity {
        TargetIdentity {
            pid: 100,
            bundle_id: Some(id.to_string()),
            name: id.rsplit('.').next().unwrap().to_string(),
            ..Default::default()
        }
    }

    fn process(name: &str, path: &str) -> TargetIdentity {
        TargetIdentity {
            pid: 101,
            name: name.to_string(),
            path: Some(path.to_string()),
            ..Default::default()
        }
    }

    fn settings(pane: Option<&str>, title: Option<&str>) -> TargetIdentity {
        TargetIdentity {
            pid: 200,
            bundle_id: Some("org.gnome.Settings".into()),
            name: "Settings".into(),
            settings_pane: pane.map(String::from),
            window_title: title.map(String::from),
            ..Default::default()
        }
    }

    #[test]
    fn every_default_password_manager_is_refused_as_an_app() {
        for (id, label) in DEFAULT_REFUSED {
            let why = check(&app(id)).unwrap_or_else(|| panic!("{id} allowed"));
            assert_eq!(
                why,
                RefusalReason::App {
                    bundle_id: id.to_string(),
                    label: label.to_string()
                }
            );
            assert_eq!(why.to_error().code, ErrorCode::RefusedApp);
            assert!(why.allows_close_and_quit());
        }
        // By executable, for a package install without an app id.
        assert!(matches!(
            check(&process("KeePassXC", "/usr/bin/keepassxc")),
            Some(RefusalReason::App { .. })
        ));
        // Case does not matter; a lookalike is not refused.
        assert!(check(&app("ORG.KEEPASSXC.KEEPASSXC")).is_some());
        assert!(check(&app("org.gnome.TextEditor")).is_none());
        assert!(check(&app("org.keepassxc.KeePassXC.Viewer")).is_none());
    }

    #[test]
    fn every_fixed_entry_kind_is_refused_and_says_so() {
        let cases = [
            app("org.gnome.Shell"),
            process("gnome-shell", "/usr/bin/gnome-shell"),
            process(
                "xdg-desktop-portal-gnome",
                "/usr/libexec/xdg-desktop-portal-gnome",
            ),
            process(
                "xdg-desktop-portal-gtk",
                "/usr/libexec/xdg-desktop-portal-gtk",
            ),
            process("gcr-prompter", "/usr/libexec/gcr-prompter"),
            process("pinentry-gnome3", "/usr/bin/pinentry-gnome3"),
            process("pinentry", "/usr/bin/pinentry-qt"),
            process("ssh-askpass", "/usr/libexec/openssh/gnome-ssh-askpass"),
            process("ksshaskpass", "/usr/bin/ksshaskpass"),
            process(
                "polkit-kde-authentication-agent-1",
                "/usr/libexec/polkit-kde-authentication-agent-1",
            ),
            process(
                "familiar-desktop-app",
                "/home/u/.local/lib/familiar/familiar-desktop-app",
            ),
            app("io.heretik.familiar-mac.dev"),
        ];
        for t in cases {
            let why = check(&t).unwrap_or_else(|| panic!("{t:?} allowed"));
            assert!(matches!(why, RefusalReason::Fixed { .. }), "{t:?}: {why:?}");
            // A fixed entry offers nothing, not even closing or quitting.
            assert!(!why.allows_close_and_quit());
            assert!(why.to_error().details.is_none());
        }
        // The shell's own apps are not the shell.
        assert!(check(&app("org.gnome.Extensions")).is_none());
        assert!(check(&process("gnome-text-editor", "/usr/bin/gnome-text-editor")).is_none());
    }

    #[test]
    fn fixed_entries_hold_against_a_cleared_settings_list() {
        let r = LinuxRefusals::new(Arc::new(RefusedRules::cleared()));
        assert!(matches!(
            r.check(&process("gnome-shell", "/usr/bin/gnome-shell")),
            Some(RefusalReason::Fixed { .. })
        ));
        assert!(r.check(&app("org.keepassxc.KeePassXC")).is_some());
        assert!(
            r.check(&settings(None, Some("Privacy & Security")))
                .is_some()
        );
        // A user addition in settings applies too.
        let mut rules = RefusedRules::cleared();
        rules.add_app("org.gnome.Calculator", "Calculator");
        let r = LinuxRefusals::new(Arc::new(rules));
        assert!(matches!(
            r.check(&app("org.gnome.Calculator")),
            Some(RefusalReason::App { .. })
        ));
        assert!(r.check(&app("org.gnome.TextEditor")).is_none());
        assert_eq!(r.activation(), ActivationRules::default());
    }

    #[test]
    fn refused_settings_panels_by_window_title_or_selected_panel() {
        for (id, title) in REFUSED_PANELS {
            assert_eq!(
                check(&settings(None, Some(title))),
                Some(RefusalReason::SettingsPane {
                    pane: title.to_string()
                }),
                "{title}"
            );
            assert!(check(&settings(Some(id), None)).is_some(), "{id}");
        }
        assert!(check(&settings(Some("privacy  and  security"), None)).is_some());
        // Appearance and the other panels read.
        for ok in [
            "Appearance",
            "Wi-Fi",
            "Displays",
            "Sound",
            "System",
            "About",
        ] {
            assert!(check(&settings(Some(ok), Some(ok))).is_none(), "{ok}");
        }
        // The panel rule is for Settings only; a window titled "Users" elsewhere reads.
        let mut other = app("org.gnome.TextEditor");
        other.window_title = Some("Users".into());
        assert!(check(&other).is_none());
        // By executable when there is no app id.
        let mut gcc = process("gnome-control-center", "/usr/bin/gnome-control-center");
        gcc.window_title = Some("Sharing".into());
        assert!(check(&gcc).is_some());
    }

    #[test]
    fn every_destructive_word_refuses_and_an_allowed_lookalike_does_not() {
        // One per pattern, as GTK and Nautilus name them.
        for a in [
            "view.delete-permanently-shortcut",
            "view.move-to-trash",
            "row.format",
            "row.empty-trash",
            "app.quit",
            "app.kill",
            "view.unmount-volume",
            "view.eject",
        ] {
            assert!(action_refused(a), "{a}");
            assert!(matches!(
                app_action_refusal(Some("org.gnome.Nautilus"), a, &[]),
                Some(ActionRefusal::Name { .. })
            ));
        }
        // Names, not intent: deleting a word in a text view is refused too.
        assert!(action_refused("text.delete-word"));
        assert!(action_refused("DELETE"));
        // Lookalikes without the words are sent.
        for a in [
            "win.new-tab",
            "win.show-preferences",
            "view.rename",
            "app.about",
            "click",
        ] {
            assert!(!action_refused(a), "{a}");
            assert_eq!(
                app_action_refusal(Some("org.gnome.TextEditor"), a, &[]),
                None
            );
        }
        // The target is app content and never counts.
        assert!(!action_refused("win.open-file::/home/u/delete-me.txt"));
        assert!(!action_refused("win.open-location('trash:///')"));
    }

    #[test]
    fn a_setting_allows_one_name_and_nothing_else() {
        let allow = vec!["delete-word".to_string()];
        assert!(!action_refused_unless("text.delete-word", &allow));
        assert!(!action_refused_unless("delete-word", &allow));
        assert!(action_refused_unless(
            "view.delete-permanently-shortcut",
            &allow
        ));
        let allow = vec!["view.move-to-trash".to_string()];
        assert!(!action_refused_unless("view.move-to-trash", &allow));
        assert!(action_refused_unless("row.empty-trash", &allow));
        assert_eq!(
            app_action_refusal(Some("org.gnome.Nautilus"), "view.move-to-trash", &allow),
            None
        );
    }

    #[test]
    fn launch_panel_to_a_refused_panel_is_refused_even_when_allowed() {
        let s = Some("org.gnome.Settings");
        let allow = vec!["launch-panel".to_string()];
        for a in [
            "launch-panel(('privacy', @av []))",
            "app.launch-panel(('users', [<''>]))",
            "launch-panel::sharing",
            "launch-panel((\"remote-desktop\", @av []))",
        ] {
            assert!(
                matches!(
                    app_action_refusal(s, a, &allow),
                    Some(ActionRefusal::Panel(_))
                ),
                "{a}"
            );
        }
        // The spike's own call (Appearance) goes through.
        assert_eq!(
            app_action_refusal(s, "launch-panel(('background', [<''>]))", &[]),
            None
        );
        assert_eq!(app_action_refusal(s, "launch-panel::wifi", &[]), None);
        // A target that cannot be read is refused; no target is left to the call.
        assert!(app_action_refusal(s, "launch-panel(('privacy", &[]).is_some());
        assert!(app_action_refusal(s, "launch-panel(42 + x)", &[]).is_some());
        assert_eq!(app_action_refusal(s, "launch-panel", &[]), None);
        let why = app_action_refusal(s, "launch-panel::privacy", &[]).unwrap();
        assert!(
            why.describe("launch-panel::privacy")
                .contains("Privacy & Security")
        );
    }

    #[test]
    fn any_action_of_a_refused_app_is_refused_and_terminate_only_for_fixed() {
        assert!(matches!(
            app_action_refusal(Some("org.keepassxc.KeePassXC"), "win.new-tab", &[]),
            Some(ActionRefusal::App(RefusalReason::App { .. }))
        ));
        assert!(matches!(
            app_action_refusal(Some("org.gnome.Shell"), "app.about", &[]),
            Some(ActionRefusal::App(RefusalReason::Fixed { .. }))
        ));
        assert!(terminate_refused(Some("org.gnome.Shell")));
        assert!(terminate_refused(Some("xdg-desktop-portal-gnome")));
        // The removable list may still be quit (DECISIONS 28), and any other app.
        assert!(!terminate_refused(Some("org.keepassxc.KeePassXC")));
        assert!(!terminate_refused(Some("org.gnome.TextEditor")));
        assert!(!terminate_refused(None));
    }

    #[test]
    fn detailed_names_and_panel_targets_parse() {
        assert_eq!(split_detailed("app.quit"), ("app.quit", None));
        assert_eq!(split_detailed("a::b::c"), ("a", Some("b::c")));
        assert_eq!(split_detailed("x(42)"), ("x", Some("42")));
        assert_eq!(
            panel_of_target("('privacy', @av [])").as_deref(),
            Some("privacy")
        );
        assert_eq!(panel_of_target("(\"a\\\"b\", [])").as_deref(), Some("a\"b"));
        assert_eq!(panel_of_target("sharing").as_deref(), Some("sharing"));
        assert_eq!(panel_of_target("'open").as_deref(), None);
        assert_eq!(panel_of_target("42 + x"), None);
    }

    #[test]
    fn the_password_role_is_named_in_every_spelling() {
        for r in [
            "password text",
            "Password Text",
            "password_text",
            "ROLE_PASSWORD_TEXT",
            "AXSecureTextField",
        ] {
            assert!(is_password_role(r), "{r}");
        }
        for r in ["text", "entry", "AXTextField", "label"] {
            assert!(!is_password_role(r), "{r}");
        }
    }
}
