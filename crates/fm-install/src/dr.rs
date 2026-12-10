//! The signing-requirement guard (DESIGN 3.2 rule 8, 14.3 step 3). macOS ties
//! the Accessibility and Screen Recording grants to the app's designated
//! requirement (DR). A build whose DR differs from the one recorded in
//! build.json would silently lose both grants, so update refuses it unless
//! the person passes `--accept-regrant`, and then says which rows to switch back on.

/// The System Settings rows a changed DR turns off.
pub fn regrant_rows() -> Vec<String> {
    vec![
        "System Settings > Privacy & Security > Accessibility: Familiar for Mac".into(),
        "System Settings > Privacy & Security > Screen & System Audio Recording: Familiar for Mac (only if it was on)".into(),
    ]
}

/// The requirement itself from `codesign -d -r-` output (the `designated =>`
/// line), whitespace collapsed, so formatting differences do not count.
pub fn normalize(text: &str) -> String {
    let body = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("designated =>"))
        .unwrap_or(text);
    body.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What the guard decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guard {
    /// Nothing recorded yet (first install).
    First,
    /// Same requirement: the grants carry over.
    Same,
    /// Changed, and `--accept-regrant` was given: go on, then name the rows.
    Regrant { rows: Vec<String> },
    /// Changed without `--accept-regrant`: stop.
    Refused { message: String },
}

impl Guard {
    pub fn proceeds(&self) -> bool {
        !matches!(self, Guard::Refused { .. })
    }
}

/// Compares the new DR with the recorded one. The DR texts are never put in
/// a message (they can carry certificate fields).
pub fn guard(recorded: Option<&str>, new: &str, accept_regrant: bool) -> Guard {
    let Some(old) = recorded.map(normalize).filter(|s| !s.is_empty()) else {
        return Guard::First;
    };
    if old == normalize(new) {
        return Guard::Same;
    }
    if accept_regrant {
        return Guard::Regrant {
            rows: regrant_rows(),
        };
    }
    let rows = regrant_rows()
        .iter()
        .map(|r| format!("  {r}"))
        .collect::<Vec<_>>()
        .join("\n");
    Guard::Refused {
        message: format!(
            "the new build's signing requirement differs from the one recorded in build.json \
(another certificate or identity signed it), so macOS would treat it as a different app and \
the grants would stop working. Nothing was installed. To install it anyway, run it again at a \
terminal (it asks) or with --accept-regrant, then switch these rows back on (remove and add the app again if a \
switch does not hold):\n{rows}"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "designated => identifier \"io.heretik.familiar-mac\" and anchor apple generic and certificate leaf[subject.CN] = \"Apple Development: Sam Example (AAAA111111)\" and certificate 1[field.1.2.840.113635.100.6.2.1] /* exists */\n";
    const B: &str = "designated => identifier \"io.heretik.familiar-mac\" and anchor apple generic and certificate leaf[subject.CN] = \"Apple Development: Sam Example (ZZZZ999999)\" and certificate 1[field.1.2.840.113635.100.6.2.1] /* exists */\n";

    #[test]
    fn equal_dr_passes() {
        let a2 = format!("Executable=/x\n{}", A.replace(" and ", "  and "));
        assert_eq!(guard(Some(A), &a2, false), Guard::Same);
        assert_eq!(guard(None, A, false), Guard::First);
        assert!(Guard::Same.proceeds());
    }

    #[test]
    fn changed_dr_is_refused_and_names_the_rows() {
        let g = guard(Some(A), B, false);
        assert!(!g.proceeds());
        let Guard::Refused { message } = g else {
            panic!()
        };
        assert!(message.contains("--accept-regrant"));
        assert!(message.contains("Privacy & Security > Accessibility: Familiar for Mac"));
        assert!(message.contains("Screen & System Audio Recording"));
        assert!(!message.contains("AAAA111111") && !message.contains("ZZZZ999999"));
    }

    #[test]
    fn accept_regrant_proceeds_with_the_rows() {
        let g = guard(Some(A), B, true);
        assert!(g.proceeds());
        assert_eq!(
            g,
            Guard::Regrant {
                rows: regrant_rows()
            }
        );
    }
}
