//! Results of a run: each test passes, fails or is skipped with a reason.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Pass(String),
    Fail(String),
    Skip(String),
}

impl Outcome {
    pub fn pass() -> Outcome {
        Outcome::Pass(String::new())
    }
}

/// Builds an outcome from a condition.
pub fn expect(ok: bool, why_not: impl Into<String>) -> Outcome {
    if ok {
        Outcome::pass()
    } else {
        Outcome::Fail(why_not.into())
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub results: Vec<(String, Outcome)>,
    /// Print each result as it arrives.
    pub echo: bool,
}

/// What the run means for the exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing failed.
    Ok,
    /// Something failed.
    Failed,
}

impl Report {
    pub fn new(echo: bool) -> Report {
        Report {
            results: Vec::new(),
            echo,
        }
    }

    pub fn add(&mut self, name: &str, o: Outcome) {
        if self.echo {
            println!("{}", line(name, &o));
        }
        self.results.push((name.to_string(), o));
    }

    pub fn pass(&mut self, name: &str) {
        self.add(name, Outcome::pass());
    }

    pub fn fail(&mut self, name: &str, why: impl Into<String>) {
        self.add(name, Outcome::Fail(why.into()));
    }

    pub fn skip(&mut self, name: &str, why: impl Into<String>) {
        self.add(name, Outcome::Skip(why.into()));
    }

    pub fn count(&self) -> (usize, usize, usize) {
        let mut c = (0, 0, 0);
        for (_, o) in &self.results {
            match o {
                Outcome::Pass(_) => c.0 += 1,
                Outcome::Fail(_) => c.1 += 1,
                Outcome::Skip(_) => c.2 += 1,
            }
        }
        c
    }

    pub fn verdict(&self) -> Verdict {
        if self.count().1 > 0 {
            Verdict::Failed
        } else {
            Verdict::Ok
        }
    }

    pub fn summary(&self, what: &str) -> String {
        let (p, f, s) = self.count();
        format!("{what}: {p} passed, {f} failed, {s} skipped")
    }
}

fn line(name: &str, o: &Outcome) -> String {
    match o {
        Outcome::Pass(m) if m.is_empty() => format!("ok   {name}"),
        Outcome::Pass(m) => format!("ok   {name} ({m})"),
        Outcome::Fail(m) => format!("FAIL {name}: {m}"),
        Outcome::Skip(m) => format!("skip {name}: {m}"),
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (n, o) in &self.results {
            writeln!(f, "{}", line(n, o))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_verdicts() {
        let mut r = Report::new(false);
        r.pass("a");
        r.skip("b", "fm-app is still a stub");
        assert_eq!(r.verdict(), Verdict::Ok);
        r.add("c", expect(false, "no TextEdit in mac_context"));
        r.add("d", expect(true, "unused"));
        assert_eq!(r.count(), (2, 1, 1));
        assert_eq!(r.verdict(), Verdict::Failed);
        let text = r.to_string();
        assert!(text.contains("skip b: fm-app is still a stub"));
        assert!(text.contains("FAIL c: no TextEdit in mac_context"));
        assert_eq!(r.summary("bundle"), "bundle: 2 passed, 1 failed, 1 skipped");
    }
}
