//! `mac_quit` (DESIGN 6.2, DECISIONS 28): asks an app to quit the way its
//! own Quit menu item does (`Platform::terminate`, `NSRunningApplication
//! terminate` on the Mac), never through accessibility, then watches the
//! process go away.
//!
//! It is also the one way to quit an app of the always-refused list (a
//! password manager, Keychain Access, System Settings on a refused pane).
//! Such an app is never read, before or after: if it stays running, it may
//! be asking the user something (whether to save changes, say), and the
//! result says so without looking. A fixed entry (the login window, the
//! authentication dialog, Familiar for Mac itself) is refused as always.
//!
//! An app that is not refused is read only after a quit that did not
//! finish: a sheet it opened (a save sheet) is reported with the call that
//! shows its buttons.

use fm_ax_api::{AxBackend, Clock, Platform};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{AuditFacts, CallContext};
use fm_proto::os::{Os, PRODUCT, TOOL_PREFIX};
use fm_proto::results::{ActionReport, Verdict};
use fm_proto::tools::QuitArgs;

use crate::roles::quoted;
use crate::target::{App, app_audit};
use crate::{Done, Engine, Fail, Res};

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    pub(crate) fn mac_quit(&self, ctx: &CallContext, a: &QuitArgs) -> Res<Done> {
        self.need_unlocked()?;
        let app = match self.resolve_app(&a.app) {
            Ok(app) => app,
            // The quit's goal is met: never point the agent at starting it.
            Err(e) if e.code == ErrorCode::AppNotFound => return Ok(not_running(&a.app, e)),
            Err(e) => return Err(e.into()),
        };
        let audit_t = app_audit(&app);
        let why = self.app_refusal(&app);
        if let Some(w) = &why
            && !w.allows_close_and_quit()
        {
            return Err(self.refused(w.clone(), Some(audit_t)));
        }
        // A refused app is never read; nor is System Settings, whose pane
        // may be a refused one.
        let narrow = why.is_some() || app.is_system_settings();
        let sheets_before = if narrow || !self.backend.trusted() {
            Vec::new()
        } else {
            self.sheets(&app)
        };
        let name = app.name.clone();
        let route = if why.is_some() {
            "terminate-refused-app"
        } else {
            "terminate"
        };
        self.platform.terminate(app.key.pid).map_err(|m| {
            Fail::new(
                ToolError::new(
                    ErrorCode::NotSettable,
                    quit_not_taken(Os::CURRENT, &name, &m, narrow),
                ),
                AuditFacts {
                    target: Some(audit_t.clone()),
                    route: Some(route.into()),
                    ..AuditFacts::default()
                },
            )
        })?;

        // Watch the process (pid plus start time) go away, on the Clock.
        let start = self.clock.now();
        let gone = loop {
            if !self.alive(&app.key) {
                break true;
            }
            if ctx.cancel.is_cancelled()
                || self.clock.now().saturating_duration_since(start) >= self.cfg.quit_wait
            {
                break false;
            }
            self.clock.sleep(self.cfg.poll);
        };

        let done = format!(
            "Asked {} to quit by NSRunningApplication terminate, as its Quit menu item does",
            app.label()
        );
        let mut changes = Vec::new();
        let mut notes = Vec::new();
        if let Some(w) = &why {
            notes.push(format!(
                "Note: {} Only the quit request was sent; nothing in {name} was read or pressed.",
                upper_first(&w.message())
            ));
        }
        let verdict = if gone {
            changes.push(format!("{name} quit"));
            Verdict::Verified {
                evidence: format!("{name} is no longer running"),
            }
        } else if narrow {
            let unread = if why.is_some() {
                format!(
                    "{name} is on the always-refused list, so {PRODUCT} does not read its windows"
                )
            } else {
                format!(
                    "{PRODUCT} does not read {name} after a quit request, since the pane it shows may be refused"
                )
            };
            notes.push(format!(
                "Note: if {name} is asking the user something, ask the user to answer it in {name}; {PRODUCT} never touches it."
            ));
            Verdict::Unverifiable {
                why: format!(
                    "{name} is still running after {}. {unread}, so it cannot tell whether {name} is asking the user something (for example whether to save changes)",
                    fm_proto::results::seconds(self.cfg.quit_wait)
                ),
            }
        } else {
            match self.new_sheet(&app, &sheets_before) {
                Some((sheet, win, wref)) => {
                    changes.push(format!("sheet {} opened on {win}", quoted(&sheet, 60)));
                    let read = match wref {
                        Some(w) => format!("{TOOL_PREFIX}read with window {w} shows its buttons"),
                        None => {
                            format!(
                                "{TOOL_PREFIX}read with app {} shows its buttons",
                                quoted(&name, 60)
                            )
                        }
                    };
                    notes.push(format!(
                        "Note: {name} is asking before it quits: answer the sheet ({read}). It quits once the sheet is answered, unless the answer cancels."
                    ));
                    Verdict::Verified {
                        evidence: "a sheet opened".into(),
                    }
                }
                None => Verdict::NoChange {
                    within: self.cfg.quit_wait,
                    next_step: format!(
                        "{name} is still running. Call {TOOL_PREFIX}context to see its windows: it may still be finishing, or asking in a window of its own"
                    ),
                },
            }
        };
        let rep = ActionReport {
            done,
            changes: changes.clone(),
            verdict: verdict.clone(),
            notes,
        };
        Ok(Done {
            text: rep.render(),
            audit: AuditFacts {
                target: Some(audit_t),
                route: Some(route.into()),
                verdict: Some(verdict.code()),
                changes,
                ..AuditFacts::default()
            },
        })
    }

    /// The sheets open on the app's windows (window element and sheet name).
    fn sheets(&self, app: &App) -> Vec<(B::El, String)> {
        self.windows_plain(app)
            .map(|ws| {
                ws.into_iter()
                    .filter_map(|w| w.sheet.clone().map(|s| (w.el, s)))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A sheet open now that was not open before the quit request: its
    /// name, its window's label and the window's `w<id>`.
    fn new_sheet(
        &self,
        app: &App,
        before: &[(B::El, String)],
    ) -> Option<(String, String, Option<String>)> {
        let ws = self.windows_plain(app).ok()?;
        ws.into_iter().find_map(|w| {
            let s = w.sheet.clone()?;
            if before.iter().any(|(el, b)| *el == w.el && *b == s) {
                return None;
            }
            Some((s, w.label(), w.wref()))
        })
    }
}

/// `mac_quit` for an app that is not running: nothing to quit. The running
/// apps are listed in case the name was meant for one of them.
fn not_running(spec: &str, e: ToolError) -> Done {
    let found = e.message.trim_end_matches('.');
    let mut notes = vec![format!(
        "Note: do not open it to quit it. If you meant an app that is running, call {TOOL_PREFIX}quit with its exact name."
    )];
    if let Some(d) = e.details {
        notes.push(d);
    }
    let verdict = Verdict::Verified {
        evidence: format!("{found}, so it is not running"),
    };
    let rep = ActionReport {
        done: format!(
            "Nothing to quit: {} is not running",
            quoted(spec.trim(), 60)
        ),
        changes: Vec::new(),
        verdict: verdict.clone(),
        notes,
    };
    Done {
        text: rep.render(),
        audit: AuditFacts {
            route: Some("not-running".into()),
            verdict: Some(verdict.code()),
            ..AuditFacts::default()
        },
    }
}

/// The message with its first letter in upper case.
/// The error when the system did not take the request to quit `name`
/// (`why` is the platform's reason). On the Mac the other way is the app's
/// own Quit menu item; on Linux there is none to offer (the action policy
/// refuses an app's `quit` action by name), so the user is asked, as for a
/// refused app (`narrow`).
fn quit_not_taken(os: Os, name: &str, why: &str, narrow: bool) -> String {
    let why = why.trim_end_matches('.');
    match os {
        Os::Mac => {
            let other = if narrow {
                "ask the user to quit it".to_string()
            } else {
                format!(
                    "the other way is {}menu with path {}",
                    os.listed_prefix(),
                    quoted(&format!("{name} > Quit {name}"), 80)
                )
            };
            format!("macOS did not take the request to quit {name}: {why}; {other}.")
        }
        Os::Linux => {
            format!("{name} did not take the request to quit: {why}; ask the user to quit it.")
        }
    }
}

fn upper_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quit_that_was_not_taken_offers_a_way_that_works_on_each_system() {
        assert_eq!(
            quit_not_taken(Os::Mac, "TextEdit", "it refused.", false),
            "macOS did not take the request to quit TextEdit: it refused; the other way is mac_menu with path \"TextEdit > Quit TextEdit\"."
        );
        assert_eq!(
            quit_not_taken(Os::Mac, "TextEdit", "it refused", true),
            "macOS did not take the request to quit TextEdit: it refused; ask the user to quit it."
        );
        for narrow in [false, true] {
            let l = quit_not_taken(Os::Linux, "Text Editor", "SIGTERM failed", narrow);
            assert_eq!(
                l,
                "Text Editor did not take the request to quit: SIGTERM failed; ask the user to quit it."
            );
        }
    }
}
