//! What stands in for the menu bar on Linux (LINUX-VIABILITY 4.2, DECISIONS
//! 26): there is no icon, so the events that would change it and need the
//! person become desktop notifications ("needs attention"): a loosening
//! settings edit held for confirmation, pause switched on or off, and the
//! accessibility bus not answering. Everything else (sessions, pulses,
//! ticks) has nowhere to go and is dropped. Status is `familiar-desktop
//! status`.

use std::sync::{Arc, OnceLock, Weak};

use fm_core::state::{AppState, GrantsProbe, UiEvent, UiSink};
use fm_proto::handler::EngineApi;
use fm_proto::ui::GrantsState;

/// Shows one notification.
pub trait Notifier: Send + Sync {
    fn notify(&self, summary: &str, body: &str);
}

/// The desktop's notification server, through `gdbus`, on a thread of its
/// own so a slow server never holds up a call.
pub struct DesktopNotifier {
    pub app_name: &'static str,
}

impl Notifier for DesktopNotifier {
    fn notify(&self, summary: &str, body: &str) {
        let (app, s, b) = (self.app_name, summary.to_string(), body.to_string());
        std::thread::spawn(move || crate::notify_linux::notify_as(app, &s, &b));
    }
}

/// The text of each notification.
pub fn paused_text(paused: bool, pid: u32) -> (String, String) {
    if paused {
        (
            "Agents are paused".to_string(),
            format!(
                "Every agent call answers \"paused\" until you resume: run {} resume in a terminal (or kill -USR1 {pid}).",
                fm_proto::os::Os::Linux.helper()
            ),
        )
    } else {
        (
            "Agents are resumed".to_string(),
            "Agents can act again.".to_string(),
        )
    }
}

pub fn held_text(reasons: &[String], path: &str) -> (String, String) {
    (
        "Familiar needs attention: a settings change is held".to_string(),
        format!(
            "{path} was edited to loosen the rules ({}). The change is held and the stricter settings stay in force.",
            reasons.join("; ")
        ),
    )
}

pub fn no_bus_text() -> (String, String) {
    (
        "Familiar needs attention: the accessibility bus does not answer".to_string(),
        "Agents cannot read or act on apps until the session's accessibility bus (org.a11y.Bus) answers. Familiar keeps trying.".to_string(),
    )
}

/// The daemon's [`UiSink`]: the events that need the person become
/// notifications. It reads the state it reports on, so it is attached once
/// the state exists.
pub struct NotifySink {
    state: OnceLock<Weak<AppState>>,
    notifier: Arc<dyn Notifier>,
}

impl NotifySink {
    pub fn new(notifier: Arc<dyn Notifier>) -> Arc<NotifySink> {
        Arc::new(NotifySink {
            state: OnceLock::new(),
            notifier,
        })
    }

    pub fn attach(&self, state: &Arc<AppState>) {
        let _ = self.state.set(Arc::downgrade(state));
    }

    /// Tells the person the bus does not answer.
    pub fn no_bus(&self) {
        let (s, b) = no_bus_text();
        self.notifier.notify(&s, &b);
    }
}

impl UiSink for NotifySink {
    /// No menu on Linux: `familiar-desktop resume` is the person's way.
    fn has_menu(&self) -> bool {
        false
    }

    fn send(&self, ev: UiEvent) {
        let Some(st) = self.state.get().and_then(Weak::upgrade) else {
            return;
        };
        match ev {
            UiEvent::PauseChanged => {
                let (s, b) = paused_text(st.is_paused(), std::process::id());
                self.notifier.notify(&s, &b);
            }
            UiEvent::SettingsChanged => {
                if let Some(h) = st.settings.held() {
                    let (s, b) = held_text(&h.reasons, &st.settings.path().to_string_lossy());
                    self.notifier.notify(&s, &b);
                }
            }
            UiEvent::SessionsChanged
            | UiEvent::Acting { .. }
            | UiEvent::PulseEnd(_)
            | UiEvent::Tick
            | UiEvent::TestResult(_)
            | UiEvent::Takeover(_) => {}
        }
    }
}

/// The grants as Linux has them: no grant, only "the accessibility bus
/// answers" (and no screen recording yet).
pub struct BusGrants(pub Arc<dyn EngineApi>);

impl GrantsProbe for BusGrants {
    fn grants(&self) -> Option<GrantsState> {
        Some(GrantsState {
            accessibility: self.0.ax_trusted(),
            screen_recording: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_texts_never_speak_of_a_menu_bar_or_a_grant() {
        let all = [
            paused_text(true, 42),
            paused_text(false, 42),
            held_text(&["approval is looser".to_string()], "/h/settings.json"),
            no_bus_text(),
        ];
        for (s, b) in &all {
            for t in [s, b] {
                assert!(!t.contains("menu bar"), "{t}");
                assert!(!t.contains("Accessibility grant"), "{t}");
                assert!(!t.contains('\u{2014}'), "{t}");
            }
        }
        assert!(all[0].1.contains("familiar-desktop resume"), "{}", all[0].1);
        assert!(all[0].1.contains("kill -USR1 42"));
        assert!(all[2].1.contains("approval is looser"));
    }
}
