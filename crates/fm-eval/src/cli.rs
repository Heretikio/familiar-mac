//! The command line of `fm-eval`.

use std::path::PathBuf;

use crate::agent::{self, Runner};
use crate::run::{Status, ThisBuild};
use crate::task::{self, Task};
use crate::{live, model, offline, report};

pub const USAGE: &str = "usage: fm-eval offline [--task <id>]... [-v]
       fm-eval live [--task <id>]... [--helper <path>] [--fixture <app>] [-v]
       fm-eval agent --runner claude|pi [--dry-run] [--task <id>]... [--model <name>] [--helper <path>]
       fm-eval list

  offline  the scripted fixture tasks in process against the fixture model;
           the JSON report goes to $FM_TEST_SCRATCH/fm-eval/offline-report.json
  live     the same scripts through `familiar-mac call` against the real
           Familiar Fixture; refuses to start unless FM_EVAL_LIVE=1
  agent    headless Claude Code (`claude -p`) or pi runs of the prompts;
           --dry-run prints the commands and writes nothing
  --tasks <dir> reads task files from another folder (default: crates/fm-eval/tasks)
  list     every task with its group, milestone and whether it has a script

Exit codes: 0 all ran tasks passed (skips included), 1 a task failed,
2 usage error or refused to start. See docs/EVALS.md.";

/// Parsed options shared by the modes.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Opts {
    pub mode: String,
    pub tasks: Vec<String>,
    pub verbose: bool,
    pub dry_run: bool,
    pub runner: Option<String>,
    pub model: Option<String>,
    pub helper: Option<PathBuf>,
    pub fixture: Option<PathBuf>,
    /// Another folder of task files (default: this crate's `tasks/`).
    pub tasks_dir: Option<PathBuf>,
}

pub fn parse(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut it = args.iter();
    o.mode = it.next().cloned().ok_or("no mode given")?;
    if !["offline", "live", "agent", "list"].contains(&o.mode.as_str()) {
        return Err(format!("unknown mode {:?}", o.mode));
    }
    while let Some(a) = it.next() {
        let mut val = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match a.as_str() {
            "--task" => o.tasks.push(val("--task")?),
            "-v" | "--verbose" => o.verbose = true,
            "--dry-run" => o.dry_run = true,
            "--runner" => o.runner = Some(val("--runner")?),
            "--model" => o.model = Some(val("--model")?),
            "--helper" => o.helper = Some(PathBuf::from(val("--helper")?)),
            "--fixture" => o.fixture = Some(PathBuf::from(val("--fixture")?)),
            "--tasks" => o.tasks_dir = Some(PathBuf::from(val("--tasks")?)),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    let agent_only = o.dry_run || o.runner.is_some() || o.model.is_some();
    if agent_only && o.mode != "agent" {
        return Err("--runner, --model and --dry-run belong to agent mode".into());
    }
    if o.fixture.is_some() && o.mode != "live" {
        return Err("--fixture belongs to live mode".into());
    }
    if o.mode == "agent" && o.runner.is_none() {
        return Err("agent mode needs --runner claude or --runner pi".into());
    }
    Ok(o)
}

/// The tasks to run: all, or the ones named with `--task`.
pub fn select(all: Vec<Task>, ids: &[String]) -> Result<Vec<Task>, String> {
    if ids.is_empty() {
        return Ok(all);
    }
    let mut out = Vec::new();
    for id in ids {
        match all.iter().find(|t| &t.id == id) {
            Some(t) => out.push(t.clone()),
            None => return Err(format!("no task {id:?}")),
        }
    }
    Ok(out)
}

/// The checkout's root (two levels above this crate).
pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

pub fn main(args: &[String]) -> u8 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return 0;
    }
    let o = match parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("fm-eval: {e}\n{USAGE}");
            return 2;
        }
    };
    // Refuse before reading anything: live runs drive the real app.
    if o.mode == "live" && !live::enabled() {
        eprintln!("{}", live::REFUSAL);
        return 2;
    }
    let tasks = match task::load_all(&o.tasks_dir.clone().unwrap_or_else(task::tasks_dir))
        .and_then(|t| select(t, &o.tasks))
    {
        Ok(t) => t,
        Err(e) => {
            eprintln!("fm-eval: {e}");
            return 2;
        }
    };
    match o.mode.as_str() {
        "list" => {
            for t in &tasks {
                println!(
                    "{:<34} {:<9} M{} {}",
                    t.id,
                    format!("{:?}", t.group).to_lowercase(),
                    t.milestone,
                    if t.script.is_some() {
                        "scripted"
                    } else {
                        "agent only"
                    }
                );
            }
            0
        }
        "offline" => {
            let runs = offline::run_all(&tasks, &model::models_dir(), &ThisBuild);
            finish("offline", &runs, o.verbose)
        }
        "live" => match live::run(&tasks, &o) {
            Ok(runs) => finish("live", &runs, o.verbose),
            Err(e) => {
                eprintln!("fm-eval live: {e}");
                1
            }
        },
        "agent" => {
            let runner = match Runner::parse(o.runner.as_deref().unwrap_or_default()) {
                Some(r) => r,
                None => {
                    eprintln!("fm-eval: --runner must be claude or pi\n{USAGE}");
                    return 2;
                }
            };
            agent::main(runner, &tasks, &o)
        }
        _ => unreachable!("parse checks the mode"),
    }
}

/// Prints the summary, writes the JSON report under FM_TEST_SCRATCH, and
/// returns the exit code.
pub fn finish(mode: &str, runs: &[crate::run::TaskRun], verbose: bool) -> u8 {
    println!("{}", report::text(mode, runs, verbose));
    match report::scratch_dir() {
        Some(dir) => match report::write(&dir, mode, &report::json(mode, runs)) {
            Ok(p) => println!("report: {}", p.display()),
            Err(e) => eprintln!("fm-eval: {e}"),
        },
        None => println!("report: not written (set FM_TEST_SCRATCH to keep the JSON report)"),
    }
    if runs.iter().any(|r| r.status == Status::Fail) {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &[&str]) -> Result<Opts, String> {
        parse(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn modes_and_flags() {
        let o = p(&["offline", "--task", "a", "--task", "b", "-v"]).unwrap();
        assert_eq!(o.tasks, vec!["a", "b"]);
        assert!(o.verbose);
        let o = p(&["agent", "--runner", "pi", "--dry-run", "--model", "chat"]).unwrap();
        assert!(o.dry_run);
        assert_eq!(o.runner.as_deref(), Some("pi"));
        assert!(p(&["agent"]).is_err(), "agent needs a runner");
        assert!(p(&["offline", "--dry-run"]).is_err());
        assert!(p(&["offline", "--fixture", "x"]).is_err());
        assert!(p(&["frob"]).is_err());
        assert!(p(&[]).is_err());
        assert!(p(&["offline", "--task"]).is_err());
    }
}
