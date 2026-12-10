//! The first start from setup asks for Accessibility (DESIGN 3.2 rule 5,
//! 14.2 step 6; SETUP-SIMPLIFICATION 6.1).
//!
//! Setup, run by a person at a terminal, writes the one-shot marker
//! [`MARKER_FILE`] in the settings folder right before it starts the app.
//! At start the app calls [`take`] once: it removes the marker whatever it
//! holds and answers [`Outcome::Prompt`] only when all of these hold:
//!
//! - the marker is a regular file of this user, readable by nobody else
//!   (mode 0600 or tighter), that parses and is at most 120 s old;
//! - the variant is prod (dev, test and fixture builds never prompt), the
//!   backend is live (not `--fake-backend`) and the responsibility check
//!   passed (a wrongly launched app touches no AX at all);
//! - the silent check says Accessibility is off;
//! - the app never prompted at start before: the stamp [`DONE_FILE`] is
//!   written (create-new, 0600) before the prompt, and its presence, or
//!   failing to write it, means no prompt.
//!
//! The answer carries a [`FirstLaunch`], the only way into
//! `Onboarding::first_launch`, which makes the same prompting call as the
//! Grant button. Nothing a tool call reaches can make one: [`take`] is
//! called from startup only (scripts/lint.sh keeps it so) and needs the
//! file. The worst an agent writing the marker can cause is the system's own
//! prompt plus the pane, the same bound as the Grant button (DESIGN 11.5).
//!
//! "Once" holds only while nobody tampers with the settings folder: the
//! stamp is a file there, so any process of this user can move it away,
//! write a fresh marker and start the app (with `open`, or by a tool call
//! that makes the helper start it), and get the prompt and the pane again
//! while Accessibility is off. No file the user can write could stop that;
//! a person still has to flip the switch (DESIGN 3.2 rule 5, DECISIONS
//! first-grant 7).

use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use fm_proto::first_grant::{DONE_FILE, MARKER_FILE, Marker};
use fm_proto::paths::Variant;

/// Proof that this start may ask for Accessibility once. Only [`take`]
/// makes one (and the tests of this crate).
#[derive(Debug)]
pub struct FirstLaunch {
    nonce: String,
}

impl FirstLaunch {
    /// The marker's nonce, for the log.
    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    #[cfg(test)]
    pub(crate) fn for_tests() -> FirstLaunch {
        FirstLaunch {
            nonce: "0000000000000000".into(),
        }
    }
}

/// What the app knows at start, apart from the marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartFacts {
    pub variant: Variant,
    pub launched_wrongly: bool,
    pub fake_backend: bool,
    /// The silent check (`AXIsProcessTrusted`); `None` when the app did not look.
    pub accessibility: Option<bool>,
}

/// What [`take`] found.
#[derive(Debug)]
pub enum Outcome {
    /// No marker: an ordinary start (nothing to log).
    NoMarker,
    /// A marker was there and is gone; no prompt, for this reason.
    Skipped(String),
    /// Ask macOS for the Accessibility prompt now, once.
    Prompt(FirstLaunch),
}

/// Whether everything but the marker file itself allows the prompt.
/// `done_before`: the stamp of an earlier start-time prompt exists.
pub fn decide(
    facts: &StartFacts,
    marker: &Marker,
    done_before: bool,
    now: u64,
) -> Result<(), String> {
    if let Some(why) = marker.stale_reason(now) {
        return Err(why);
    }
    if facts.variant != Variant::Prod {
        return Err("only the installed app asks at start".into());
    }
    if facts.fake_backend {
        return Err("the fake backend never asks".into());
    }
    if facts.launched_wrongly {
        return Err("launched wrongly: no accessibility call at all".into());
    }
    match facts.accessibility {
        Some(false) => {}
        Some(true) => return Err("Accessibility is already on".into()),
        None => return Err("the grant was not checked".into()),
    }
    if done_before {
        return Err(format!(
            "it asked at start once before ({DONE_FILE} exists); the Grant button stays"
        ));
    }
    Ok(())
}

/// Reads and removes the marker in `dir` (the settings folder), decides,
/// and writes the stamp before answering [`Outcome::Prompt`]. Called once,
/// from startup.
pub(crate) fn take(dir: &Path, facts: &StartFacts, now: u64) -> Outcome {
    let path = dir.join(MARKER_FILE);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Outcome::NoMarker,
        Err(e) => return Outcome::Skipped(format!("cannot look at the marker: {e}")),
    };
    // Read only a regular file (never through a link), then remove it
    // whatever it holds: the marker counts for one start only.
    let text = if meta.file_type().is_file() {
        std::fs::read_to_string(&path).map_err(|e| format!("cannot read the marker: {e}"))
    } else {
        Err("the marker is not a regular file".into())
    };
    if let Err(e) = std::fs::remove_file(&path) {
        return Outcome::Skipped(format!(
            "cannot remove the marker ({e}), so it could count twice"
        ));
    }
    let text = match text {
        Ok(t) => t,
        Err(why) => return Outcome::Skipped(why),
    };
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    if meta.uid() != uid {
        return Outcome::Skipped("the marker belongs to another user".into());
    }
    if meta.mode() & 0o077 != 0 {
        return Outcome::Skipped(format!(
            "the marker's mode is {:o}, not 600",
            meta.mode() & 0o777
        ));
    }
    let marker = match Marker::parse(&text) {
        Ok(m) => m,
        Err(why) => return Outcome::Skipped(why),
    };
    let done = dir.join(DONE_FILE);
    let done_before = std::fs::symlink_metadata(&done).is_ok();
    if let Err(why) = decide(facts, &marker, done_before, now) {
        return Outcome::Skipped(format!("{why} (marker {})", marker.nonce));
    }
    // The stamp first: if it cannot be written, no prompt (it could repeat).
    let stamp = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&done)
        .and_then(|mut f| {
            f.write_all(
                Marker {
                    nonce: marker.nonce.clone(),
                    written_at: now,
                }
                .to_text()
                .as_bytes(),
            )
        });
    if let Err(e) = stamp {
        return Outcome::Skipped(format!("cannot write {DONE_FILE} ({e}), so no prompt"));
    }
    Outcome::Prompt(FirstLaunch {
        nonce: marker.nonce,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    const NOW: u64 = 1_796_731_200;
    const NONCE: &str = "00112233445566778899aabbccddeeff";

    static N: AtomicU32 = AtomicU32::new(0);

    fn scratch() -> PathBuf {
        let base = std::env::var_os("FM_TEST_SCRATCH")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let d = base.join("fm-app-first-grant").join(format!(
            "{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn facts() -> StartFacts {
        StartFacts {
            variant: Variant::Prod,
            launched_wrongly: false,
            fake_backend: false,
            accessibility: Some(false),
        }
    }

    fn marker(at: u64) -> Marker {
        Marker {
            nonce: NONCE.into(),
            written_at: at,
        }
    }

    fn write_marker(dir: &Path, text: &str, mode: u32) {
        let p = dir.join(MARKER_FILE);
        std::fs::write(&p, text).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn skipped(o: Outcome) -> String {
        match o {
            Outcome::Skipped(s) => s,
            other => panic!("wanted Skipped, got {other:?}"),
        }
    }

    #[test]
    fn decide_needs_every_condition() {
        assert_eq!(decide(&facts(), &marker(NOW), false, NOW), Ok(()));
        let cases: Vec<(StartFacts, &str)> = vec![
            (
                StartFacts {
                    variant: Variant::Dev,
                    ..facts()
                },
                "installed app",
            ),
            (
                StartFacts {
                    fake_backend: true,
                    ..facts()
                },
                "fake backend",
            ),
            (
                StartFacts {
                    launched_wrongly: true,
                    ..facts()
                },
                "launched wrongly",
            ),
            (
                StartFacts {
                    accessibility: Some(true),
                    ..facts()
                },
                "already on",
            ),
            (
                StartFacts {
                    accessibility: None,
                    ..facts()
                },
                "not checked",
            ),
        ];
        for (f, why) in cases {
            let e = decide(&f, &marker(NOW), false, NOW).unwrap_err();
            assert!(e.contains(why), "{f:?}: {e}");
        }
        assert!(
            decide(&facts(), &marker(NOW), true, NOW)
                .unwrap_err()
                .contains("once before")
        );
        assert!(
            decide(&facts(), &marker(NOW - 121), false, NOW)
                .unwrap_err()
                .contains("old")
        );
    }

    #[test]
    fn no_marker_is_an_ordinary_start() {
        let d = scratch();
        assert!(matches!(take(&d, &facts(), NOW), Outcome::NoMarker));
        assert!(!d.join(DONE_FILE).exists());
    }

    #[test]
    fn a_fresh_marker_prompts_once_and_only_once() {
        let d = scratch();
        write_marker(&d, &marker(NOW - 3).to_text(), 0o600);
        match take(&d, &facts(), NOW) {
            Outcome::Prompt(t) => assert_eq!(t.nonce(), NONCE),
            other => panic!("{other:?}"),
        }
        assert!(!d.join(MARKER_FILE).exists(), "one-shot");
        let stamp = d.join(DONE_FILE);
        assert_eq!(
            std::fs::metadata(&stamp).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(std::fs::read_to_string(&stamp).unwrap().contains(NONCE));

        // The same start again (setup run a second time): the stamp stops it.
        write_marker(&d, &marker(NOW).to_text(), 0o600);
        assert!(skipped(take(&d, &facts(), NOW)).contains("once before"));
        assert!(!d.join(MARKER_FILE).exists());
        // And the start after that has no marker at all.
        assert!(matches!(take(&d, &facts(), NOW), Outcome::NoMarker));
    }

    #[test]
    fn every_refused_marker_is_removed_and_leaves_no_stamp() {
        let cases: Vec<(String, u32, StartFacts, &str)> = vec![
            (marker(NOW - 500).to_text(), 0o600, facts(), "old"),
            (marker(NOW).to_text(), 0o644, facts(), "mode is 644"),
            ("please prompt".into(), 0o600, facts(), "not a marker"),
            (
                marker(NOW).to_text(),
                0o600,
                StartFacts {
                    accessibility: Some(true),
                    ..facts()
                },
                "already on",
            ),
            (
                marker(NOW).to_text(),
                0o600,
                StartFacts {
                    variant: Variant::Dev,
                    ..facts()
                },
                "installed app",
            ),
        ];
        for (text, mode, f, why) in cases {
            let d = scratch();
            write_marker(&d, &text, mode);
            let s = skipped(take(&d, &f, NOW));
            assert!(s.contains(why), "{why}: {s}");
            assert!(!d.join(MARKER_FILE).exists(), "{why}: removed");
            assert!(!d.join(DONE_FILE).exists(), "{why}: no stamp");
        }
    }

    #[test]
    fn a_link_is_removed_never_followed() {
        let d = scratch();
        let target = d.join("elsewhere");
        std::fs::write(&target, marker(NOW).to_text()).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&target, d.join(MARKER_FILE)).unwrap();
        assert!(skipped(take(&d, &facts(), NOW)).contains("not a regular file"));
        assert!(std::fs::symlink_metadata(d.join(MARKER_FILE)).is_err());
        assert!(target.exists(), "the link's target is left alone");
        assert!(!d.join(DONE_FILE).exists());
    }

    #[test]
    fn anything_at_the_stamp_path_counts_as_asked_before() {
        let d = scratch();
        // Something already at the stamp's path that is not readable as a
        // stamp still counts as asked before.
        std::fs::create_dir(d.join(DONE_FILE)).unwrap();
        write_marker(&d, &marker(NOW).to_text(), 0o600);
        assert!(skipped(take(&d, &facts(), NOW)).contains("once before"));
    }

    /// DESIGN 3.2 rule 5 and 11.5 say the once is only as strong as the
    /// folder: a process of this user that moves the stamp away and writes a
    /// fresh marker gets the prompt again. This pins that documented limit,
    /// so a change that makes the gate stronger (or weaker) shows up here
    /// and the design text is revisited with it.
    #[test]
    fn the_stamp_stops_repeats_only_while_nobody_moves_it() {
        let d = scratch();
        write_marker(&d, &marker(NOW).to_text(), 0o600);
        assert!(matches!(take(&d, &facts(), NOW), Outcome::Prompt(_)));
        // Untouched folder: a second marker is refused.
        write_marker(&d, &marker(NOW).to_text(), 0o600);
        assert!(skipped(take(&d, &facts(), NOW)).contains("once before"));
        // Tampered folder: stamp moved away, fresh marker, prompt again.
        std::fs::rename(d.join(DONE_FILE), d.join("moved-away")).unwrap();
        write_marker(&d, &marker(NOW + 10).to_text(), 0o600);
        assert!(matches!(take(&d, &facts(), NOW + 10), Outcome::Prompt(_)));
        // What still bounds it: once the switch is on, no marker prompts.
        std::fs::remove_file(d.join(DONE_FILE)).unwrap();
        write_marker(&d, &marker(NOW + 20).to_text(), 0o600);
        let on = StartFacts {
            accessibility: Some(true),
            ..facts()
        };
        assert!(skipped(take(&d, &on, NOW + 20)).contains("already on"));
    }
}
