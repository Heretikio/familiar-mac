//! The text summary and the JSON report of a run. The JSON report is
//! written only under `FM_TEST_SCRATCH`.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::run::{Status, TaskRun};

/// Totals over a run.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Totals {
    pub pass: usize,
    pub fail: usize,
    pub skipped: usize,
    pub calls: usize,
    pub bytes: usize,
    pub verified: usize,
    pub unverifiable: usize,
}

pub fn totals(runs: &[TaskRun]) -> Totals {
    let mut t = Totals::default();
    for r in runs {
        match r.status {
            Status::Pass => t.pass += 1,
            Status::Fail => t.fail += 1,
            Status::Skipped => t.skipped += 1,
        }
        t.calls += r.metrics.tool_calls;
        t.bytes += r.metrics.result_bytes;
        t.verified += r.metrics.verified;
        t.unverifiable += r.metrics.unverifiable;
    }
    t
}

/// One line per task, then the totals.
pub fn text(mode: &str, runs: &[TaskRun], verbose: bool) -> String {
    let mut out = Vec::new();
    let w = runs.iter().map(|r| r.id.len()).max().unwrap_or(10);
    for r in runs {
        let tag = match r.status {
            Status::Pass => "PASS",
            Status::Fail => "FAIL",
            Status::Skipped => "SKIP",
        };
        let m = &r.metrics;
        let line = match r.status {
            Status::Skipped => format!(
                "{tag} {:<w$}  skipped: {}",
                r.id,
                r.reason.as_deref().unwrap_or_default()
            ),
            _ => {
                let errs = if m.error_codes.is_empty() {
                    "-".to_string()
                } else {
                    m.error_codes.join(",")
                };
                let mut l = format!(
                    "{tag} {:<w$}  calls={} bytes={} errors={errs} verified={} unverifiable={} ms={}",
                    r.id, m.tool_calls, m.result_bytes, m.verified, m.unverifiable, m.ms
                );
                if let Some(why) = &r.reason {
                    l.push_str(&format!("\n     {why}"));
                }
                l
            }
        };
        out.push(line);
        for n in &r.notes {
            out.push(format!("     note: {n}"));
        }
        if verbose {
            for s in &r.steps {
                out.push(format!("   > {} {}", s.tool, s.args));
                for l in s.text.lines() {
                    out.push(format!("     | {l}"));
                }
            }
        }
    }
    let t = totals(runs);
    out.push(format!(
        "{mode}: {} passed, {} failed, {} skipped; {} tool calls, {} result bytes, {} verified, {} unverifiable",
        t.pass, t.fail, t.skipped, t.calls, t.bytes, t.verified, t.unverifiable
    ));
    out.join("\n")
}

/// The JSON report.
pub fn json(mode: &str, runs: &[TaskRun]) -> Value {
    let t = totals(runs);
    json!({
        "mode": mode,
        "version": fm_proto::VERSION,
        "tools": fm_proto::tools::SHIPPED,
        "totals": {
            "pass": t.pass, "fail": t.fail, "skipped": t.skipped,
            "tool_calls": t.calls, "result_bytes": t.bytes,
            "verified": t.verified, "unverifiable": t.unverifiable,
        },
        "tasks": runs,
    })
}

/// `$FM_TEST_SCRATCH/fm-eval`, or None when the variable is not set.
pub fn scratch_dir() -> Option<PathBuf> {
    let s = std::env::var_os("FM_TEST_SCRATCH").filter(|s| !s.is_empty())?;
    Some(PathBuf::from(s).join("fm-eval"))
}

/// Writes `<dir>/<mode>-report.json`; returns the path.
pub fn write(dir: &Path, mode: &str, v: &Value) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let p = dir.join(format!("{mode}-report.json"));
    let text = serde_json::to_string_pretty(v).expect("reports serialize");
    std::fs::write(&p, format!("{text}\n"))
        .map_err(|e| format!("cannot write {}: {e}", p.display()))?;
    Ok(p)
}
