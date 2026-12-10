//! The action policy the live backend asks before every app action
//! (`fm_atspi_live::ActionPolicy`, provisional decision "Linux scaffold" 5):
//! the rules of [`crate::policy_linux`] with the allow list from settings.
//! A refused action is logged with its reason; the backend answers
//! `refused_app` with nothing sent.

use std::sync::Arc;

use fm_atspi_live::ActionPolicy;
use fm_core::applog::Logger;

use crate::policy_linux::{app_action_refusal, terminate_refused};

/// Where the allowed action names come from (read on every action, so a
/// settings change applies to the next one).
pub type AllowList = Box<dyn Fn() -> Vec<String> + Send + Sync>;

pub struct DaemonPolicy {
    allowed: AllowList,
    log: Option<Arc<Logger>>,
}

impl DaemonPolicy {
    pub fn new(allowed: AllowList, log: Option<Arc<Logger>>) -> DaemonPolicy {
        DaemonPolicy { allowed, log }
    }

    /// Nothing allowed beyond the defaults. Settings have no allow list
    /// yet (an integrator request), so this is what the daemon runs with.
    pub fn strict(log: Option<Arc<Logger>>) -> DaemonPolicy {
        DaemonPolicy::new(Box::new(Vec::new), log)
    }

    /// Whether Familiar may not end `app_id` at all (`desktop_quit` goes
    /// through `terminate`, not through the action-name rule).
    pub fn terminate_refused(&self, app_id: Option<&str>) -> bool {
        terminate_refused(app_id)
    }
}

impl ActionPolicy for DaemonPolicy {
    fn refused(&self, app_id: Option<&str>, action: &str) -> bool {
        match app_action_refusal(app_id, action, &(self.allowed)()) {
            None => false,
            Some(why) => {
                if let Some(l) = &self.log {
                    l.log(&format!(
                        "policy: {} ({})",
                        why.describe(action),
                        app_id.unwrap_or("unknown app")
                    ));
                }
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_daemon_policy_applies_the_rules_and_the_allow_list() {
        let p = DaemonPolicy::strict(Some(Arc::new(Logger::null())));
        assert!(p.refused(Some("org.gnome.Nautilus"), "row.empty-trash"));
        assert!(p.refused(Some("org.gnome.TextEditor"), "text.delete-word"));
        assert!(!p.refused(Some("org.gnome.TextEditor"), "win.new-tab"));
        assert!(p.refused(
            Some("org.gnome.Settings"),
            "launch-panel(('privacy', @av []))"
        ));
        assert!(!p.refused(
            Some("org.gnome.Settings"),
            "launch-panel(('background', @av []))"
        ));
        assert!(p.refused(Some("org.keepassxc.KeePassXC"), "win.new-tab"));
        assert!(p.terminate_refused(Some("org.gnome.Shell")));
        assert!(!p.terminate_refused(Some("org.gnome.TextEditor")));

        let allow = DaemonPolicy::new(Box::new(|| vec!["delete-word".to_string()]), None);
        assert!(!allow.refused(Some("org.gnome.TextEditor"), "text.delete-word"));
        assert!(allow.refused(Some("org.gnome.Nautilus"), "view.move-to-trash"));
    }
}
