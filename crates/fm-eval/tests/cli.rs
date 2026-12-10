//! The `fm-eval` binary: live refuses without FM_EVAL_LIVE=1, agent
//! --dry-run prints commands whose configs live under scratch and writes
//! nothing, offline writes its report only under FM_TEST_SCRATCH.

use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let base = std::env::var_os("FM_TEST_SCRATCH")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let d = base.join(format!("fm-eval-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn files_under(d: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(d) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(files_under(&p));
            }
            out.push(p);
        }
    }
    out
}

/// fm-eval with a scratch HOME and scratch FM_TEST_SCRATCH.
fn eval(dir: &Path, args: &[&str]) -> std::process::Output {
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    Command::new(env!("CARGO_BIN_EXE_fm-eval"))
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home)
        .env("FM_TEST_SCRATCH", dir.join("scratch"))
        .output()
        .unwrap()
}

#[test]
fn live_refuses_without_the_switch() {
    let d = scratch("live");
    let o = eval(&d, &["live"]);
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("FM_EVAL_LIVE=1"), "{err}");
    assert!(
        files_under(&d.join("scratch")).is_empty(),
        "nothing written"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn agent_dry_runs_print_scratch_configs_and_write_nothing() {
    for runner in ["claude", "pi"] {
        let d = scratch(runner);
        let o = eval(
            &d,
            &[
                "agent",
                "--runner",
                runner,
                "--dry-run",
                "--task",
                "fixture-form-fill",
                "--task",
                "textedit-write-save",
            ],
        );
        let out = String::from_utf8_lossy(&o.stdout);
        assert_eq!(
            o.status.code(),
            Some(0),
            "{out}\n{}",
            String::from_utf8_lossy(&o.stderr)
        );
        let root = d
            .join("scratch")
            .join("fm-eval")
            .join(format!("agent-{runner}"));
        let flag = if runner == "claude" {
            "--mcp-config"
        } else {
            "--agent-dir"
        };
        let paths: Vec<&str> = out
            .lines()
            .flat_map(|l| l.split_whitespace().skip_while(|w| *w != flag).nth(1))
            .collect();
        assert_eq!(paths.len(), 2, "{out}");
        for p in paths {
            assert!(
                Path::new(p).starts_with(&root),
                "{p} is not under {}",
                root.display()
            );
        }
        if runner == "claude" {
            assert!(out.contains("--strict-mcp-config"), "{out}");
            assert!(out.contains("\"familiar-mac\""), "{out}");
        } else {
            assert!(out.contains("PI_CODING_AGENT_DIR="), "{out}");
            assert!(out.contains("--provider llm-lan"), "{out}");
        }
        assert!(
            files_under(&d.join("scratch")).is_empty(),
            "dry run wrote {:?}",
            files_under(&d)
        );
        assert!(files_under(&d.join("home")).is_empty(), "HOME untouched");
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[test]
fn offline_writes_its_report_under_scratch_only() {
    let d = scratch("offline");
    let o = eval(&d, &["offline"]);
    let out = String::from_utf8_lossy(&o.stdout);
    assert_eq!(o.status.code(), Some(0), "{out}");
    assert!(
        out.contains("skipped: mac_key not in this build")
            || fm_proto::tools::SHIPPED.contains(&"mac_key"),
        "{out}"
    );
    let report = d.join("scratch/fm-eval/offline-report.json");
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
    assert!(v["totals"]["pass"].as_u64().unwrap() >= 12);
    assert_eq!(v["totals"]["fail"], 0);
    assert_eq!(
        files_under(&d.join("scratch")).len(),
        2,
        "the folder and the report"
    );
    assert!(files_under(&d.join("home")).is_empty(), "HOME untouched");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn usage_errors_exit_2() {
    let d = scratch("usage");
    assert_eq!(eval(&d, &["frobnicate"]).status.code(), Some(2));
    assert_eq!(eval(&d, &["agent"]).status.code(), Some(2));
    assert_eq!(
        eval(&d, &["agent", "--runner", "gpt", "--dry-run"])
            .status
            .code(),
        Some(2)
    );
    let _ = std::fs::remove_dir_all(&d);
}
