//! Cooperative activation (DECISIONS 25, DESIGN 8.1): a step the background
//! cannot do, because the app enables it only while it is in front (TextEdit
//! validates Edit > Select All and Format > Font > Bold against its key
//! window, which an inactive app does not have), brings the app forward for
//! that step alone and then gives focus back to the app the user had in
//! front. The result says so plainly, and the audit line records it.
//!
//! Never while the user is active: the last real input (keyboard, mouse,
//! trackpad) must be at least the setting's idle time ago (default 2 s),
//! else the step fails with `needs_foreground`. The setting `activation:
//! never` turns this off (`needs_foreground` too). A platform that cannot
//! tell when the user last gave input never brings an app forward, and the
//! step keeps its original error.
//!
//! Bringing forward is asked of the system first (`NSRunningApplication`),
//! then, when the app is still not frontmost, set through accessibility
//! (AXFrontmost on the app element). Giving focus back works the same way,
//! except that a refused app (the user's password manager, say) is only
//! asked through the system, never written to through accessibility.

use fm_proto::os::{Os, PRODUCT};
use std::time::Duration;

use fm_ax_api::names::attr;
use fm_ax_api::{AxBackend, AxValue, Clock, Platform};
use fm_proto::audit::{ActivationOutcome, AuditActivation, AuditTarget};
use fm_proto::errors::ErrorCode;
use fm_proto::handler::AuditFacts;
use fm_proto::policy::Activation;

use crate::target::App;
use crate::{Engine, Fail};

/// An app brought forward for one step, and the app to give focus back to.
pub(crate) struct Forward {
    pub app: App,
    pub prev: Option<App>,
    pub idle_ms: Option<u64>,
    /// The app was hidden (Cmd+H) before it was brought forward: coming
    /// forward showed it, so giving focus back hides it again.
    pub was_hidden: bool,
    /// The app came to the front by itself during an action (DESIGN 8.1),
    /// rather than being brought forward for the step.
    pub by_itself: bool,
}

/// How focus was given back: the sentence for the result and the audit part.
pub(crate) struct Back {
    /// `brought TextEdit forward for this step, then returned to Safari`.
    pub sentence: String,
    pub audit: AuditActivation,
}

impl Back {
    /// The note line of an action report.
    pub fn note(&self) -> String {
        format!("Note: {}.", self.sentence)
    }
}

fn millis(d: Duration) -> u64 {
    d.as_millis().min(u128::from(u64::MAX)) as u64
}

/// What became of a request to bring an app to the front.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Front {
    /// It reads frontmost.
    Yes,
    /// The system or accessibility took the request, but the app was not
    /// frontmost within the wait: it may still come forward late.
    Asked,
    /// Nothing took the request.
    No,
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    /// Brings `app` forward for a step that `blocked` describes (`the menu
    /// item "Edit > Select All" is disabled in TextEdit`), when the setting
    /// and the user-active guard allow it. `Ok(None)`: the platform cannot
    /// tell whether the user is active, so the caller keeps its own error.
    /// `Err`: `needs_foreground`, with the audit part saying why.
    ///
    /// Never while the app in front is refused (a password manager, an
    /// authentication dialog) or secure input is on: the user may be typing
    /// a password, and the rest of it would go to `app`.
    pub(crate) fn bring_forward(
        &self,
        app: &App,
        blocked: &str,
        target: &AuditTarget,
    ) -> Result<Option<Forward>, Fail> {
        let Some(idle) = self.platform.since_user_input() else {
            return Ok(None);
        };
        let rules = self.refusals.activation();
        let prev = self
            .platform
            .frontmost_pid()
            .filter(|p| *p != app.key.pid)
            .and_then(|p| self.app_by_pid(p));
        let mut audit = AuditActivation {
            outcome: ActivationOutcome::Off,
            app: app.name.clone(),
            previous: prev.as_ref().map(|a| a.name.clone()),
            returned: false,
            idle_ms: Some(millis(idle)),
        };
        let fail = |audit: AuditActivation, msg: String| -> Fail {
            Fail::new(
                fm_proto::errors::ToolError::new(ErrorCode::NeedsForeground, msg),
                AuditFacts {
                    target: Some(target.clone()),
                    activation: Some(audit),
                    ..AuditFacts::default()
                },
            )
        };
        let name = &app.name;
        let head =
            format!("{blocked}, and {name} is in the background, where it may not allow this.");
        if rules.activation == Activation::Never {
            return Err(fail(
                audit,
                format!(
                    "{head} Bringing an app forward for one step is turned off in {PRODUCT}'s settings (activation: never)."
                ),
            ));
        }
        let need = Duration::from_millis(rules.user_idle_ms);
        if idle < need {
            audit.outcome = ActivationOutcome::UserActive;
            return Err(fail(
                audit,
                format!(
                    "{head} The user is using the mouse or keyboard (last input {} ago), so {PRODUCT} did not bring {name} forward; it does that only after {} without input.",
                    fm_proto::results::seconds(Duration::from_millis(millis(idle) / 100 * 100)),
                    fm_proto::results::seconds(need)
                ),
            ));
        }
        let guarded = if let Some(p) = prev.as_ref().filter(|p| self.app_refusal(p).is_some()) {
            Some(format!(
                "{} is in front, and {PRODUCT} never acts in it (it may be asking for a password)",
                p.name
            ))
        } else if self.platform.secure_input() != fm_ax_api::SecureInput::Off {
            Some(
                "secure input is on (a password prompt or the lock screen holds the keyboard)"
                    .to_string(),
            )
        } else {
            None
        };
        if let Some(why) = guarded {
            audit.outcome = ActivationOutcome::Guarded;
            return Err(fail(
                audit,
                format!(
                    "{head} {}, so {PRODUCT} did not bring {name} forward: what the user types next would go to {name}.",
                    upper_first(&why)
                ),
            ));
        }
        let fwd = Forward {
            app: app.clone(),
            prev,
            idle_ms: Some(millis(idle)),
            was_hidden: self.is_hidden(app),
            by_itself: false,
        };
        let asked = match self.make_front(app, true) {
            Front::Yes => return Ok(Some(fwd)),
            f => f == Front::Asked,
        };
        // One more look: a request the system took may land just late.
        self.clock.sleep(self.cfg.activate_poll);
        if self.platform.frontmost_pid() == Some(app.key.pid) {
            return Ok(Some(fwd));
        }
        audit.outcome = ActivationOutcome::Refused;
        let mut msg = format!(
            "{head} {PRODUCT} asked to bring {name} forward for this step, but {} did not.",
            Os::CURRENT.system()
        );
        if asked {
            // The request may still land after this answer: ask for the
            // app the user had in front, which comes after it in the queue,
            // and put a hidden app back out of sight.
            if let Some(p) = &fwd.prev {
                let _ = self.platform.activate(p.key.pid);
                msg.push_str(&format!(
                    " In case the request lands late, {PRODUCT} asked {} to keep {} in front.",
                    Os::CURRENT.system(),
                    p.name
                ));
            }
            if fwd.was_hidden {
                let _ = self.platform.hide(app.key.pid);
            }
        }
        Err(fail(audit, msg))
    }

    /// True when the app is hidden (Cmd+H) now.
    fn is_hidden(&self, app: &App) -> bool {
        self.platform
            .running_apps()
            .iter()
            .any(|a| a.pid == app.key.pid && a.hidden)
    }

    /// `Some(time since the last input)` when the user gave input within
    /// the setting's idle time: after an app was brought forward, the step
    /// then neither presses nor switches apps (it would act or move focus
    /// under the user's hands).
    pub(crate) fn user_became_active(&self) -> Option<Duration> {
        let need = Duration::from_millis(self.refusals.activation().user_idle_ms);
        self.platform.since_user_input().filter(|d| *d < need)
    }

    /// `needs_foreground` for a step that was not done because the user
    /// became active after its app was brought forward.
    pub(crate) fn user_active_fail(&self, app: &App, target: &AuditTarget) -> Fail {
        Fail::new(
            fm_proto::errors::ToolError::new(
                ErrorCode::NeedsForeground,
                format!(
                    "the user started using the mouse or keyboard after {} was brought forward, so {PRODUCT} did not do the step.",
                    app.name
                ),
            ),
            AuditFacts {
                target: Some(target.clone()),
                ..AuditFacts::default()
            },
        )
    }

    /// Waits, on the Clock and at most the activation wait, until `ready`
    /// holds (a menu item validates once its app is in front). True when it
    /// did.
    pub(crate) fn until_ready(&self, mut ready: impl FnMut() -> bool) -> bool {
        let start = self.clock.now();
        loop {
            if ready() {
                return true;
            }
            if self.clock.now().saturating_duration_since(start) >= self.cfg.activate_wait {
                return false;
            }
            self.clock.sleep(self.cfg.activate_poll);
        }
    }

    /// Gives focus back after the step: to the app that was in front, unless
    /// another app came forward meanwhile (the user switched; focus stays
    /// where they put it), that app has quit, or the user is giving input
    /// now (Familiar for Mac never switches apps under the user's hands).
    /// An app that was hidden before is hidden again.
    pub(crate) fn give_back(&self, fwd: Forward) -> Back {
        let name = &fwd.app.name;
        let mut audit = AuditActivation {
            outcome: if fwd.by_itself {
                ActivationOutcome::SelfActivated
            } else {
                ActivationOutcome::BroughtForward
            },
            app: name.clone(),
            previous: fwd.prev.as_ref().map(|a| a.name.clone()),
            returned: false,
            idle_ms: fwd.idle_ms,
        };
        let head = if fwd.by_itself {
            format!("{name} came to the front by itself during the action")
        } else {
            format!("brought {name} forward for this step")
        };
        let Some(prev) = fwd.prev else {
            return Back {
                sentence: format!("{head}; no other app was in front before, so it stays in front"),
                audit,
            };
        };
        let now = self.platform.frontmost_pid();
        if now != Some(fwd.app.key.pid) {
            let other = now
                .and_then(|p| self.app_by_pid(p))
                .map(|a| a.name)
                .unwrap_or_else(|| "another app".into());
            return Back {
                sentence: format!(
                    "{head}; {other} came to the front meanwhile, so focus was left there"
                ),
                audit,
            };
        }
        if !self.alive(&prev.key) {
            return Back {
                sentence: format!(
                    "{head}; {} has quit since, so {name} stays in front",
                    prev.name
                ),
                audit,
            };
        }
        if let Some(d) = self.user_became_active() {
            return Back {
                sentence: format!(
                    "{head}; the user gave input {} ago, so focus was left on {name} rather than switched back to {} under their hands",
                    fm_proto::results::seconds(Duration::from_millis(millis(d) / 100 * 100)),
                    prev.name
                ),
                audit,
            };
        }
        let allowed_ax = self.app_refusal(&prev).is_none();
        if self.make_front(&prev, allowed_ax) == Front::Yes {
            audit.returned = true;
            let hidden = if fwd.was_hidden && self.platform.hide(fwd.app.key.pid).is_ok() {
                format!(", and {name} was hidden again as it was before")
            } else {
                String::new()
            };
            let back = if fwd.by_itself {
                format!("{head}, so focus was given back to {}{hidden}", prev.name)
            } else {
                format!("{head}, then returned to {}{hidden}", prev.name)
            };
            Back {
                sentence: back,
                audit,
            }
        } else {
            Back {
                sentence: format!(
                    "{head}, but could not return to {}: {} did not bring it back, so {name} is still in front",
                    prev.name,
                    Os::CURRENT.system()
                ),
                audit,
            }
        }
    }

    /// After an action that did not bring its app forward on purpose: when
    /// the app came to the front by itself (deminiaturizing, full screen, a
    /// button that activates its app), gives focus back to the app that was
    /// in front (DESIGN 8.1), by the same rules as [`Engine::give_back`].
    /// `None` when the frontmost app is not `app` or was `app` already.
    pub(crate) fn give_back_if_activated(
        &self,
        app: &App,
        front_before: Option<i32>,
    ) -> Option<Back> {
        let pid = app.key.pid;
        let before = front_before.filter(|p| *p != pid)?;
        if self.platform.frontmost_pid() != Some(pid) {
            return None;
        }
        let prev = self.app_by_pid(before)?;
        Some(self.give_back(Forward {
            app: app.clone(),
            prev: Some(prev),
            idle_ms: self.platform.since_user_input().map(millis),
            was_hidden: false,
            by_itself: true,
        }))
    }

    /// Asks the system to bring `app` to the front, then, with `ax` and when
    /// it is still not frontmost, sets AXFrontmost on its app element.
    pub(crate) fn make_front(&self, app: &App, ax: bool) -> Front {
        let pid = app.key.pid;
        let asked = self.platform.activate(pid).is_ok();
        if asked && self.front_is(pid) {
            return Front::Yes;
        }
        if !ax {
            return if asked { Front::Asked } else { Front::No };
        }
        let set = self.ax(&app.key, &app.name, move |b, _| {
            b.set_attr(&b.app_element(pid), attr::AXFrontmost, AxValue::Bool(true))
        });
        let set = matches!(set, Ok(Ok(())));
        if set && self.front_is(pid) {
            Front::Yes
        } else if asked || set {
            Front::Asked
        } else {
            Front::No
        }
    }

    /// Waits, at most the activation wait, until `pid` is frontmost.
    fn front_is(&self, pid: i32) -> bool {
        self.until_ready(|| self.platform.frontmost_pid() == Some(pid))
    }
}

fn upper_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// A failure that came after the app was brought forward: the note on focus
/// goes first in its details, and the audit part is kept.
pub(crate) fn with_back(mut f: Fail, back: Back) -> Fail {
    let note = back.note();
    f.err.details = Some(match f.err.details.take() {
        Some(d) => format!("{note}\n{d}"),
        None => note,
    });
    f.audit.activation = Some(back.audit);
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn millis_saturate() {
        assert_eq!(millis(Duration::from_millis(1500)), 1500);
        assert_eq!(millis(Duration::MAX), u64::MAX);
    }

    #[test]
    fn a_back_note_is_one_sentence() {
        let b = Back {
            sentence: "brought TextEdit forward for this step, then returned to Safari".into(),
            audit: AuditActivation {
                outcome: ActivationOutcome::BroughtForward,
                app: "TextEdit".into(),
                previous: Some("Safari".into()),
                returned: true,
                idle_ms: Some(5000),
            },
        };
        assert_eq!(
            b.note(),
            "Note: brought TextEdit forward for this step, then returned to Safari."
        );
    }
}
