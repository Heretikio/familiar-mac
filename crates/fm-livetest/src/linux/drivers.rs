//! The Python drivers in `packaging/linux-test/` (drive_fixture.py,
//! focus_test.py, record_raw.py) print one JSON object per result on
//! stdout: `{"test": "...", "result": "pass|fail|skip", "detail": "..."}`.
//! This turns them into report lines; anything else on stdout is ignored.

use serde_json::Value;

use crate::report::Outcome;

/// The results a driver printed, in order.
pub fn parse_results(stdout: &str) -> Vec<(String, Outcome)> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(test) = v.get("test").and_then(Value::as_str) else {
            continue;
        };
        let detail = v
            .get("detail")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let o = match v.get("result").and_then(Value::as_str) {
            Some("pass") => Outcome::Pass(detail),
            Some("skip") => Outcome::Skip(detail),
            Some("fail") => Outcome::Fail(detail),
            other => Outcome::Fail(format!("unknown result {other:?}: {detail}")),
        };
        out.push((test.to_string(), o));
    }
    out
}

/// The JSON object a recorder printed (its last JSON line), if any.
pub fn last_json(stdout: &str) -> Option<Value> {
    stdout
        .lines()
        .rev()
        .map(str::trim)
        .filter(|l| l.starts_with('{'))
        .find_map(|l| serde_json::from_str(l).ok())
}

/// The last few lines of a driver's stderr, without the GLib "dbind"
/// warnings every AT-SPI client prints in a headless session.
pub fn stderr_tail(stderr: &str, n: usize) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|l| !l.contains("dbind-WARNING") && !l.trim().is_empty())
        .collect();
    lines[lines.len().saturating_sub(n)..].join(" | ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_parse_and_noise_is_ignored() {
        let out = "starting\n{\"test\": \"a\", \"result\": \"pass\", \"detail\": \"ok\"}\n{\"test\": \"b\", \"result\": \"skip\", \"detail\": \"no route\"}\n{\"test\": \"c\", \"result\": \"fail\"}\n{\"test\": \"d\", \"result\": \"maybe\"}\n{\"nope\": 1}\n{broken\n";
        let r = parse_results(out);
        assert_eq!(r.len(), 4);
        assert_eq!(r[0], ("a".into(), Outcome::Pass("ok".into())));
        assert_eq!(r[1], ("b".into(), Outcome::Skip("no route".into())));
        assert_eq!(r[2], ("c".into(), Outcome::Fail(String::new())));
        assert!(matches!(&r[3].1, Outcome::Fail(m) if m.contains("unknown result")));
    }

    #[test]
    fn last_json_and_stderr_tail() {
        assert_eq!(
            last_json("x\n{\"nodes\": 3}\n{\"nodes\": 68}\nbye\n").unwrap()["nodes"],
            68
        );
        assert!(last_json("nothing").is_none());
        let e = "(process:1): dbind-WARNING **: x\nTraceback\n\nValueError: boom\n";
        assert_eq!(stderr_tail(e, 2), "Traceback | ValueError: boom");
    }
}
