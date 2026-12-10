//! The first-launch Accessibility prompt (DESIGN 3.2 rule 5, 14.2 step 6;
//! SETUP-SIMPLIFICATION 6.1): the marker setup writes and the app reads.
//!
//! Right before `open -g -j -a`, setup (run by a person at a terminal)
//! writes a one-shot marker in the settings folder. The app, at that start,
//! removes it and, when everything else agrees (prod variant, responsibility
//! check passed, Accessibility missing, marker fresh, never asked this way
//! before), asks macOS for the Accessibility prompt itself and opens the
//! Accessibility list, as the Grant button would. The person only flips the
//! switch. The decision and the prompt live in the app (`fm-app`
//! `first_grant.rs`); this module is only the file format both sides share.

use serde::{Deserialize, Serialize};

/// The marker setup writes in the settings folder (`~/.config/familiar/mac`).
pub const MARKER_FILE: &str = "first-launch-prompt";
/// The stamp the app writes in the same folder before it prompts: with it
/// there, the app does not prompt at start again (the Grant button stays).
/// It guards against repeats in normal use only: a process of the same user
/// can move it away (DESIGN 3.2 rule 5, 11.5).
pub const DONE_FILE: &str = "first-launch-prompted";
/// A marker older than this, in seconds, is ignored (and removed).
pub const MAX_AGE_S: u64 = 120;
/// A marker written up to this many seconds in the future still counts
/// (clock steps between setup and the app).
pub const FUTURE_SLACK_S: u64 = 5;

/// The marker's content: a nonce (logged by both sides, so one setup run
/// and one app start can be matched) and the time setup wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Marker {
    pub nonce: String,
    /// Seconds since 1970.
    pub written_at: u64,
}

impl Marker {
    /// The file's text: one JSON line.
    pub fn to_text(&self) -> String {
        let mut s = serde_json::to_string(self).expect("a marker serializes");
        s.push('\n');
        s
    }

    /// Parses the file's text. The nonce is 16 to 64 lowercase hex digits.
    pub fn parse(text: &str) -> Result<Marker, String> {
        let m: Marker =
            serde_json::from_str(text.trim()).map_err(|e| format!("not a marker: {e}"))?;
        let n = m.nonce.len();
        if !(16..=64).contains(&n)
            || !m
                .nonce
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err("the marker's nonce is not 16 to 64 hex digits".into());
        }
        Ok(m)
    }

    /// Why a marker read at `now` does not count, or `None` when it is fresh.
    pub fn stale_reason(&self, now: u64) -> Option<String> {
        if self.written_at > now.saturating_add(FUTURE_SLACK_S) {
            return Some(format!(
                "the marker is dated {} s in the future",
                self.written_at - now
            ));
        }
        let age = now.saturating_sub(self.written_at);
        (age > MAX_AGE_S).then(|| format!("the marker is {age} s old (limit {MAX_AGE_S} s)"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(at: u64) -> Marker {
        Marker {
            nonce: "0123456789abcdef".into(),
            written_at: at,
        }
    }

    #[test]
    fn round_trips_as_one_json_line() {
        let t = m(1_796_731_200).to_text();
        assert!(t.ends_with('\n') && t.matches('\n').count() == 1);
        assert_eq!(Marker::parse(&t).unwrap(), m(1_796_731_200));
    }

    #[test]
    fn refuses_what_is_not_a_marker() {
        assert!(Marker::parse("").is_err());
        assert!(Marker::parse("yes").is_err());
        assert!(Marker::parse(r#"{"nonce":"0123456789abcdef"}"#).is_err());
        assert!(
            Marker::parse(r#"{"nonce":"0123456789abcdef","written_at":1,"prompt":"all"}"#).is_err(),
            "unknown fields"
        );
        assert!(Marker::parse(r#"{"nonce":"short","written_at":1}"#).is_err());
        assert!(Marker::parse(r#"{"nonce":"0123456789ABCDEF","written_at":1}"#).is_err());
        assert!(
            Marker::parse(&format!(
                r#"{{"nonce":"{}","written_at":1}}"#,
                "a".repeat(65)
            ))
            .is_err()
        );
    }

    #[test]
    fn freshness() {
        let now = 1_000_000;
        assert_eq!(m(now).stale_reason(now), None);
        assert_eq!(m(now - MAX_AGE_S).stale_reason(now), None);
        assert!(
            m(now - MAX_AGE_S - 1)
                .stale_reason(now)
                .unwrap()
                .contains("121 s old")
        );
        assert_eq!(m(now + FUTURE_SLACK_S).stale_reason(now), None);
        assert!(m(now + 60).stale_reason(now).unwrap().contains("future"));
    }
}
