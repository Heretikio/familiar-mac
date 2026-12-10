//! Tool results: verdicts, action reports and the byte cap (DESIGN 5.4, 6.1).

use crate::os::TOOL_PREFIX;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::errors::ToolError;

/// Every text result is cut under this many bytes of UTF-8 (pi cuts above 20 KiB).
pub const RESULT_BYTE_CAP: usize = 18 * 1024;

/// How an action's effect was judged.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    /// The effect was seen: `Verified: <evidence>`.
    Verified { evidence: String },
    /// Nothing changed within the window: `No change detected within 1.5 s.` plus a next step.
    NoChange {
        #[serde(with = "millis")]
        within: Duration,
        next_step: String,
    },
    /// The effect cannot be observed: `Unverifiable: <why>`.
    Unverifiable { why: String },
}

/// The short code of a verdict, as written in the audit.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum VerdictCode {
    Verified,
    NoChange,
    Unverifiable,
}

impl Verdict {
    pub fn code(&self) -> VerdictCode {
        match self {
            Verdict::Verified { .. } => VerdictCode::Verified,
            Verdict::NoChange { .. } => VerdictCode::NoChange,
            Verdict::Unverifiable { .. } => VerdictCode::Unverifiable,
        }
    }

    /// The verdict line.
    pub fn render(&self) -> String {
        match self {
            Verdict::Verified { evidence } => format!("Verified: {}", sentence(evidence)),
            Verdict::NoChange { within, next_step } => {
                let mut s = format!("No change detected within {}.", seconds(*within));
                if !next_step.is_empty() {
                    s.push(' ');
                    s.push_str(&sentence(next_step));
                }
                s
            }
            Verdict::Unverifiable { why } => format!("Unverifiable: {}", sentence(why)),
        }
    }
}

/// `1.5 s`, `2 s`, `0.25 s`.
pub fn seconds(d: Duration) -> String {
    let ms = d.as_millis();
    if ms.is_multiple_of(1000) {
        format!("{} s", ms / 1000)
    } else {
        let s = format!("{:.3}", d.as_secs_f64());
        format!("{} s", s.trim_end_matches('0').trim_end_matches('.'))
    }
}

fn sentence(s: &str) -> String {
    let t = s.trim();
    if t.ends_with(['.', '!', '?']) {
        t.to_string()
    } else {
        format!("{t}.")
    }
}

mod millis {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;

    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(d.as_millis() as u64)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        u64::deserialize(d).map(Duration::from_millis)
    }
}

/// The result of an acting tool (DESIGN 6.1):
///
/// ```text
/// Pressed button "Save" [m13] in TextEdit (w4821) by AX press.
/// Changes: sheet "Save As" closed; window title now "Letter.rtf"; focus moved to text area [m7].
/// Verified: the sheet is gone.
/// ```
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ActionReport {
    /// What was done, to what, by which route.
    pub done: String,
    pub changes: Vec<String>,
    pub verdict: Verdict,
    /// Extra lines (another session acted here, focus could not be restored, ...).
    #[serde(default)]
    pub notes: Vec<String>,
}

impl ActionReport {
    pub fn render(&self) -> String {
        let mut s = sentence(&self.done);
        s.push('\n');
        if self.changes.is_empty() {
            s.push_str("Changes: none detected.");
        } else {
            s.push_str("Changes: ");
            s.push_str(&sentence(&self.changes.join("; ")));
        }
        s.push('\n');
        s.push_str(&self.verdict.render());
        for n in &self.notes {
            s.push('\n');
            s.push_str(n);
        }
        s
    }
}

/// An image content block.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ImageBlock {
    /// `image/png` or `image/jpeg`.
    pub mime_type: String,
    /// Base64 data.
    pub data: String,
}

/// What a tool call returns to the MCP layer.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct ToolOutput {
    pub text: String,
    #[serde(default)]
    pub images: Vec<ImageBlock>,
    #[serde(default)]
    pub is_error: bool,
}

impl ToolOutput {
    pub fn text(text: impl Into<String>) -> Self {
        ToolOutput {
            text: text.into(),
            images: Vec::new(),
            is_error: false,
        }
    }

    pub fn error(e: &ToolError) -> Self {
        ToolOutput {
            text: e.render(),
            images: Vec::new(),
            is_error: true,
        }
    }

    /// This output with its text cut under [`RESULT_BYTE_CAP`].
    pub fn capped(mut self) -> Self {
        self.text = cap_text(&self.text);
        self
    }
}

impl From<ToolError> for ToolOutput {
    fn from(e: ToolError) -> Self {
        ToolOutput::error(&e)
    }
}

/// Cuts `text` under [`RESULT_BYTE_CAP`] bytes (see [`cap_text_to`]).
pub fn cap_text(text: &str) -> String {
    cap_text_to(text, RESULT_BYTE_CAP)
}

/// Returns `text` unchanged when it is shorter than `cap` bytes; otherwise
/// keeps whole lines from the start and adds a note saying how much was cut
/// and how to get the rest, the whole result staying under `cap` bytes. A
/// single line longer than the budget is cut at a character boundary.
pub fn cap_text_to(text: &str, cap: usize) -> String {
    if text.len() < cap {
        return text.to_string();
    }
    let note = |kept: usize| {
        format!(
            "\n[Cut at {kept} of {} bytes to fit the result limit. For the rest: lower max_chars, read one part with ref_id, or use {TOOL_PREFIX}find.]",
            text.len()
        )
    };
    // The note's length depends on `kept` only through its digits; reserve the widest.
    let reserve = note(text.len()).len();
    let budget = cap.saturating_sub(reserve + 1);
    let mut end = budget.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = match text[..end].rfind('\n') {
        Some(i) if i > 0 => i,
        _ => end,
    };
    let kept = &text[..cut];
    let mut out = String::with_capacity(cap);
    out.push_str(kept);
    out.push_str(&note(kept.len()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_renders_like_the_design_example() {
        let r = ActionReport {
            done: r#"Pressed button "Save" [m13] in TextEdit (w4821) by AX press."#.into(),
            changes: vec![
                r#"sheet "Save As" closed"#.into(),
                r#"window title now "Letter.rtf""#.into(),
                "focus moved to text area [m7]".into(),
            ],
            verdict: Verdict::Verified {
                evidence: "the sheet is gone".into(),
            },
            notes: vec![],
        };
        assert_eq!(
            r.render(),
            "Pressed button \"Save\" [m13] in TextEdit (w4821) by AX press.\nChanges: sheet \"Save As\" closed; window title now \"Letter.rtf\"; focus moved to text area [m7].\nVerified: the sheet is gone."
        );
    }

    #[test]
    fn verdict_lines() {
        let v = Verdict::NoChange {
            within: Duration::from_millis(1500),
            next_step: "Read the window again before repeating".into(),
        };
        assert_eq!(
            v.render(),
            "No change detected within 1.5 s. Read the window again before repeating."
        );
        assert_eq!(v.code(), VerdictCode::NoChange);
        let u = Verdict::Unverifiable {
            why: "the field reports no value".into(),
        };
        assert_eq!(u.render(), "Unverifiable: the field reports no value.");
        assert_eq!(seconds(Duration::from_secs(2)), "2 s");
        assert_eq!(seconds(Duration::from_millis(250)), "0.25 s");
        let back: Verdict = serde_json::from_str(&serde_json::to_string(&v).unwrap()).unwrap();
        assert_eq!(back, v);
    }

    #[test]
    fn short_text_is_unchanged() {
        assert_eq!(cap_text("hello\nworld"), "hello\nworld");
    }

    fn check_cut(text: &str) {
        let out = cap_text(text);
        assert!(out.len() < RESULT_BYTE_CAP, "{} bytes", out.len());
        let (kept, note) = out.rsplit_once("\n[Cut at ").expect("has a note");
        assert!(note.contains("bytes to fit the result limit"));
        assert!(text.starts_with(kept));
        assert_eq!(text.as_bytes()[kept.len()], b'\n', "cut at a line boundary");
        assert!(kept.len() > RESULT_BYTE_CAP / 2, "keeps most of the budget");
    }

    #[test]
    fn ascii_is_cut_at_a_line_boundary_under_the_cap() {
        let text: String = (0..2000)
            .map(|i| format!("button \"Item {i}\" [m{i}]\n"))
            .collect();
        assert!(text.len() > RESULT_BYTE_CAP);
        check_cut(&text);
    }

    #[test]
    fn multibyte_is_cut_at_a_line_boundary_under_the_cap() {
        let text: String = (0..3000)
            .map(|i| format!("静的テキスト「項目 {i}」… é\n"))
            .collect();
        assert!(text.len() > RESULT_BYTE_CAP);
        check_cut(&text);
        // Fewer characters than the cap, more bytes: still cut.
        assert!(text.chars().count() < text.len());
    }

    #[test]
    fn one_huge_line_is_cut_at_a_char_boundary() {
        let text = "é".repeat(20_000);
        let out = cap_text(&text);
        assert!(out.len() < RESULT_BYTE_CAP);
        assert!(out.starts_with("éé"));
    }

    #[test]
    fn output_helpers() {
        let e = crate::errors::ToolError::stub("fm-engine");
        let o = ToolOutput::from(e);
        assert!(o.is_error);
        assert!(o.text.starts_with("Error [internal]: stub: fm-engine"));
        let big = ToolOutput::text("x\n".repeat(20_000)).capped();
        assert!(big.text.len() < RESULT_BYTE_CAP);
    }
}
