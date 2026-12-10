//! What the selftest expects to find in the log, and the check itself. Pure
//! Rust, so the rules are unit-tested without AppKit.

use serde_json::Value;

use crate::log::Line;

/// One expected log line: an event, a control, and optionally a value the
/// line must carry.
#[derive(Debug, Clone, PartialEq)]
pub struct Expect {
    pub event: &'static str,
    pub control: &'static str,
    pub value: Option<Value>,
    /// Which window the control belongs to (for the report).
    pub group: &'static str,
}

impl Expect {
    pub fn new(group: &'static str, event: &'static str, control: &'static str) -> Expect {
        Expect {
            event,
            control,
            value: None,
            group,
        }
    }

    pub fn with(mut self, v: Value) -> Expect {
        self.value = Some(v);
        self
    }

    pub fn matches(&self, l: &Line) -> bool {
        l.event == self.event
            && l.control.as_deref() == Some(self.control)
            && self
                .value
                .as_ref()
                .is_none_or(|v| l.value.as_ref() == Some(v))
    }

    pub fn describe(&self) -> String {
        match &self.value {
            Some(v) => format!("{} {} = {}", self.event, self.control, v),
            None => format!("{} {}", self.event, self.control),
        }
    }
}

/// The result of checking a log against expectations.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub found: Vec<Expect>,
    pub missing: Vec<Expect>,
    /// Lines that must not appear but did (for example a disabled menu item
    /// that fired).
    pub unexpected: Vec<Line>,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.missing.is_empty() && self.unexpected.is_empty()
    }

    /// One line per expectation, then a summary.
    pub fn render(&self) -> String {
        let mut s = String::new();
        for e in &self.found {
            s.push_str(&format!("ok      [{}] {}\n", e.group, e.describe()));
        }
        for e in &self.missing {
            s.push_str(&format!("MISSING [{}] {}\n", e.group, e.describe()));
        }
        for l in &self.unexpected {
            s.push_str(&format!(
                "UNEXPECTED {} {}\n",
                l.event,
                l.control.as_deref().unwrap_or("")
            ));
        }
        s.push_str(&format!(
            "selftest: {} found, {} missing, {} unexpected\n",
            self.found.len(),
            self.missing.len(),
            self.unexpected.len()
        ));
        s
    }
}

/// Checks `lines` for every expectation and for forbidden controls.
pub fn check(lines: &[Line], expects: &[Expect], forbidden: &[&str]) -> Report {
    let mut found = Vec::new();
    let mut missing = Vec::new();
    for e in expects {
        if lines.iter().any(|l| e.matches(l)) {
            found.push(e.clone());
        } else {
            missing.push(e.clone());
        }
    }
    let unexpected = lines
        .iter()
        .filter(|l| {
            l.event != "value" && l.control.as_deref().is_some_and(|c| forbidden.contains(&c))
        })
        .cloned()
        .collect();
    Report {
        found,
        missing,
        unexpected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn line(event: &str, control: &str, value: Option<Value>) -> Line {
        Line {
            seq: 1,
            t_ms: 0,
            event: event.into(),
            control: Some(control.into()),
            value,
        }
    }

    #[test]
    fn finds_and_misses() {
        let lines = vec![
            line("value", "form.name", Some(json!("Ada"))),
            line("action", "form.ok", None),
        ];
        let expects = vec![
            Expect::new("form", "value", "form.name").with(json!("Ada")),
            Expect::new("form", "action", "form.ok"),
            Expect::new("form", "value", "form.name").with(json!("Bob")),
            Expect::new("form", "action", "form.cancel"),
        ];
        let r = check(&lines, &expects, &[]);
        assert_eq!(r.found.len(), 2);
        assert_eq!(r.missing.len(), 2);
        assert!(!r.ok());
        let text = r.render();
        assert!(
            text.contains("MISSING [form] value form.name = \"Bob\""),
            "{text}"
        );
        assert!(text.ends_with("selftest: 2 found, 2 missing, 0 unexpected\n"));
    }

    #[test]
    fn forbidden_controls_fail_the_check() {
        let lines = vec![line("menu", "menu.disabled", None)];
        let r = check(&lines, &[], &["menu.disabled"]);
        assert!(!r.ok());
        assert_eq!(r.unexpected.len(), 1);
        let r = check(&[], &[], &["menu.disabled"]);
        assert!(r.ok());
    }
}
