//! The onboarding page's logic (DESIGN 3.3, 11.5, 19.6), without AppKit.
//!
//! The page posts [`UiToApp`] messages; the native side decides everything.
//! Only Grant and OpenPane do anything sensitive, and both are honoured only
//! when the onboarding window is key and the HID system state saw a real
//! mouse-down or key-down in the last second (the person check). The worst an
//! agent could cause by getting past that is the system's own prompt, which
//! still needs a person in System Settings.
//!
//! The one other way to the prompting call is [`Onboarding::first_launch`],
//! at the first start from setup; it needs the [`FirstLaunch`] that only
//! `take` in [`crate::first_grant`] gives out.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fm_proto::ui::{AppToUi, Grant, GrantsState, ResponsibilityState, TestResult, UiToApp};

use crate::first_grant::FirstLaunch;
use crate::prompter::Prompter;

/// How recent real input must be for the person check, in seconds.
pub const PERSON_WINDOW_S: f64 = 1.0;

/// Whether a person just used the mouse or keyboard.
pub trait PersonCheck: Send + Sync {
    fn recent_person_input(&self) -> bool;
}

/// The live check: seconds since the last HID mouse-down or key-down.
pub struct HidPersonCheck;

impl PersonCheck for HidPersonCheck {
    fn recent_person_input(&self) -> bool {
        use objc2_core_graphics::{CGEventSource, CGEventSourceStateID, CGEventType};
        let since = |t: CGEventType| {
            CGEventSource::seconds_since_last_event_type(CGEventSourceStateID::HIDSystemState, t)
        };
        let s = since(CGEventType::LeftMouseDown)
            .min(since(CGEventType::LeftMouseUp))
            .min(since(CGEventType::KeyDown));
        s < PERSON_WINDOW_S
    }
}

/// What the native side does after a page message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Push the current state to the page.
    PushState,
    /// The prompting call ran and the pane was opened.
    Prompted(Grant),
    /// The pane was opened (no prompt).
    OpenedPane(Grant),
    /// Run the Test row off the main thread.
    RunTest,
    /// Relaunch as a new instance (after a Screen Recording grant).
    Relaunch,
    /// The message was not honoured; the reason is logged and shown.
    Ignored(String),
}

pub struct Onboarding {
    prompter: Arc<dyn Prompter>,
    person: Arc<dyn PersonCheck>,
    /// The Screen Recording prompt ran in this instance: the grant shows
    /// only in a new one, so the page offers Restart Familiar.
    screen_prompted: AtomicBool,
}

impl Onboarding {
    pub fn new(prompter: Arc<dyn Prompter>, person: Arc<dyn PersonCheck>) -> Onboarding {
        Onboarding {
            prompter,
            person,
            screen_prompted: AtomicBool::new(false),
        }
    }

    /// Whether the page should offer Restart Familiar: Screen Recording was
    /// asked for in this instance and still reads false (macOS applies the
    /// switch to a new process).
    pub fn restart_needed(&self, grants: &GrantsState) -> bool {
        self.screen_prompted.load(Ordering::SeqCst) && !grants.screen_recording
    }

    fn person_ok(&self, window_is_key: bool) -> Result<(), String> {
        if !window_is_key {
            return Err("the onboarding window is not the key window".into());
        }
        if !self.person.recent_person_input() {
            return Err("no mouse or key press in the last second".into());
        }
        Ok(())
    }

    /// The first start from setup: the same prompting call and pane as the
    /// Grant button, without a click (DESIGN 14.2 step 6). The token is
    /// consumed, so one start asks at most once.
    pub fn first_launch(&self, _token: FirstLaunch) -> Effect {
        self.prompter.prompt_accessibility();
        self.prompter.open_pane(Grant::Accessibility);
        Effect::Prompted(Grant::Accessibility)
    }

    /// Handles one page message.
    pub fn handle(&self, msg: UiToApp, window_is_key: bool) -> Effect {
        match msg {
            UiToApp::Ready => Effect::PushState,
            UiToApp::RunTest => Effect::RunTest,
            UiToApp::Grant { grant } => {
                if let Err(why) = self.person_ok(window_is_key) {
                    return Effect::Ignored(format!("Grant ignored: {why}"));
                }
                match grant {
                    Grant::Accessibility => {
                        self.prompter.prompt_accessibility();
                        self.prompter.open_pane(grant);
                        Effect::Prompted(grant)
                    }
                    Grant::ScreenRecording => {
                        self.prompter.prompt_screen_recording();
                        self.screen_prompted.store(true, Ordering::SeqCst);
                        self.prompter.open_pane(grant);
                        Effect::Prompted(grant)
                    }
                }
            }
            UiToApp::OpenPane { grant } => {
                if let Err(why) = self.person_ok(window_is_key) {
                    return Effect::Ignored(format!("Open ignored: {why}"));
                }
                if self.prompter.open_pane(grant) {
                    Effect::OpenedPane(grant)
                } else {
                    Effect::Ignored("System Settings could not be opened".into())
                }
            }
            UiToApp::Restart => match self.person_ok(window_is_key) {
                Ok(()) => Effect::Relaunch,
                Err(why) => Effect::Ignored(format!("Restart ignored: {why}")),
            },
        }
    }
}

/// Parses the body the page posted (a JSON string).
pub fn parse_message(body: &str) -> Result<UiToApp, String> {
    serde_json::from_str(body).map_err(|e| format!("not a page message: {e}"))
}

/// The State message for the page.
pub fn state_message(
    grants: GrantsState,
    responsibility: ResponsibilityState,
    test: Option<TestResult>,
    restart_needed: bool,
) -> AppToUi {
    AppToUi::State {
        grants,
        responsibility,
        test,
        restart_needed,
    }
}

/// The JavaScript that hands a message to the page: `familiarReceive(<json>)`.
/// JSON is valid JavaScript except for two line separators, escaped here.
pub fn receive_script(msg: &AppToUi) -> String {
    let json = serde_json::to_string(msg).expect("UI messages serialize");
    let json = json
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    format!("familiarReceive({json})")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    struct RecordingPrompter {
        calls: Mutex<Vec<String>>,
    }

    impl Prompter for RecordingPrompter {
        fn prompt_accessibility(&self) {
            self.calls.lock().unwrap().push("prompt".into());
        }
        fn prompt_screen_recording(&self) {
            self.calls.lock().unwrap().push("prompt screen".into());
        }
        fn open_pane(&self, grant: Grant) -> bool {
            self.calls.lock().unwrap().push(format!("pane {grant:?}"));
            true
        }
    }

    struct Person(AtomicBool);

    impl PersonCheck for Person {
        fn recent_person_input(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    fn setup(person: bool) -> (Onboarding, Arc<RecordingPrompter>) {
        let p = Arc::new(RecordingPrompter::default());
        let o = Onboarding::new(p.clone(), Arc::new(Person(AtomicBool::new(person))));
        (o, p)
    }

    fn all_messages() -> Vec<UiToApp> {
        vec![
            UiToApp::Ready,
            UiToApp::RunTest,
            UiToApp::Restart,
            UiToApp::OpenPane {
                grant: Grant::Accessibility,
            },
            UiToApp::OpenPane {
                grant: Grant::ScreenRecording,
            },
            UiToApp::Grant {
                grant: Grant::ScreenRecording,
            },
            UiToApp::Grant {
                grant: Grant::Accessibility,
            },
        ]
    }

    #[test]
    fn grant_is_the_only_path_to_the_prompting_call() {
        let (o, p) = setup(true);
        for m in all_messages() {
            let before = p
                .calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| *c == "prompt")
                .count();
            let is_grant_ax = m
                == UiToApp::Grant {
                    grant: Grant::Accessibility,
                };
            o.handle(m.clone(), true);
            let after = p
                .calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| *c == "prompt")
                .count();
            assert_eq!(after - before, usize::from(is_grant_ax), "{m:?}");
        }
        // The prompt is followed by the allowlisted pane.
        let calls = p.calls.lock().unwrap().clone();
        let i = calls.iter().position(|c| c == "prompt").unwrap();
        assert_eq!(calls[i + 1], "pane Accessibility");
        // Screen Recording the same way, through its own Grant only.
        let n = calls.iter().filter(|c| *c == "prompt screen").count();
        assert_eq!(n, 1, "{calls:?}");
        let i = calls.iter().position(|c| c == "prompt screen").unwrap();
        assert_eq!(calls[i + 1], "pane ScreenRecording");
    }

    #[test]
    fn a_screen_recording_grant_offers_restart_until_it_reads_granted() {
        let (o, _) = setup(true);
        let off = GrantsState {
            accessibility: true,
            screen_recording: false,
        };
        assert!(!o.restart_needed(&off), "nothing asked yet");
        let e = o.handle(
            UiToApp::Grant {
                grant: Grant::ScreenRecording,
            },
            true,
        );
        assert_eq!(e, Effect::Prompted(Grant::ScreenRecording));
        assert!(o.restart_needed(&off));
        let on = GrantsState {
            accessibility: true,
            screen_recording: true,
        };
        assert!(!o.restart_needed(&on));
    }

    #[test]
    fn first_launch_prompts_like_grant_without_a_person() {
        let (o, p) = setup(false);
        assert_eq!(
            o.first_launch(FirstLaunch::for_tests()),
            Effect::Prompted(Grant::Accessibility)
        );
        assert_eq!(
            *p.calls.lock().unwrap(),
            vec!["prompt".to_string(), "pane Accessibility".to_string()]
        );
    }

    #[test]
    fn without_a_person_nothing_sensitive_happens() {
        let (o, p) = setup(false);
        for m in all_messages() {
            let e = o.handle(m.clone(), true);
            if matches!(
                m,
                UiToApp::Grant { .. } | UiToApp::OpenPane { .. } | UiToApp::Restart
            ) {
                assert!(matches!(e, Effect::Ignored(_)), "{m:?}: {e:?}");
            }
        }
        assert!(p.calls.lock().unwrap().is_empty());
        // A person, but the window is not key: still nothing.
        let (o, p) = setup(true);
        let e = o.handle(
            UiToApp::Grant {
                grant: Grant::Accessibility,
            },
            false,
        );
        assert!(matches!(e, Effect::Ignored(ref s) if s.contains("key window")));
        assert!(p.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn harmless_messages() {
        let (o, _) = setup(false);
        assert_eq!(o.handle(UiToApp::Ready, false), Effect::PushState);
        assert_eq!(o.handle(UiToApp::RunTest, false), Effect::RunTest);
        let (o, _) = setup(true);
        assert_eq!(o.handle(UiToApp::Restart, true), Effect::Relaunch);
        assert_eq!(
            o.handle(
                UiToApp::OpenPane {
                    grant: Grant::Accessibility
                },
                true
            ),
            Effect::OpenedPane(Grant::Accessibility)
        );
    }

    #[test]
    fn page_messages_round_trip() {
        for m in all_messages() {
            let json = serde_json::to_string(&m).unwrap();
            assert_eq!(parse_message(&json).unwrap(), m);
        }
        assert!(parse_message(r#"{"type":"approve_everything"}"#).is_err());
        assert!(parse_message("not json").is_err());
    }

    #[test]
    fn state_round_trips_and_becomes_a_script() {
        let s = state_message(
            GrantsState {
                accessibility: false,
                screen_recording: false,
            },
            ResponsibilityState {
                ok: true,
                method: "responsibility".into(),
                pid: 812,
                responsible_pid: Some(812),
            },
            Some(TestResult {
                ok: true,
                detail: "Finder, File, Edit\u{2028}View".into(),
            }),
            false,
        );
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<AppToUi>(&json).unwrap(), s);
        let js = receive_script(&s);
        assert!(js.starts_with("familiarReceive({\"type\":\"state\""));
        assert!(js.ends_with("})"));
        assert!(!js.contains('\u{2028}'));
        assert!(js.contains("\\u2028"));
    }

    #[test]
    fn the_page_has_the_policy_and_posts_only_known_messages() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
        let html = std::fs::read_to_string(dir.join("onboarding.html")).unwrap();
        assert!(html.contains(
            "content=\"default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:\""
        ));
        // Every script is a file (the policy forbids inline scripts) and nothing is remote.
        assert_eq!(
            html.matches("<script").count(),
            html.matches("<script src=").count()
        );
        assert!(!html.contains("http://") && !html.contains("https://"));
        let js = std::fs::read_to_string(dir.join("onboarding.js")).unwrap();
        for t in ["ready", "grant", "open_pane", "run_test", "restart"] {
            assert!(js.contains(&format!("type: \"{t}\"")), "{t}");
        }
        // Grant and Open for each permission, Test, Restart and Ready.
        let posted = js.matches("post({ type:").count();
        assert_eq!(posted, 7, "the page posts only the messages above");
        for m in js
            .split("post(")
            .skip(1)
            .filter(|m| m.starts_with("{ type:"))
        {
            let json = m.split(')').next().unwrap();
            let json = json
                .replace("type:", "\"type\":")
                .replace("grant:", "\"grant\":");
            assert!(parse_message(&json).is_ok(), "{json}");
        }
        assert!(js.contains("window.familiarReceive"));
        assert!(!js.contains("fetch(") && !js.contains("XMLHttpRequest") && !js.contains("eval("));
    }
}
