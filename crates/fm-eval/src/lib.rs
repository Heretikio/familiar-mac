//! fm-eval: agent evals for Familiar for Mac (DESIGN 15.4, docs/EVALS.md).
//!
//! - `offline`: the scripted fixture tasks in process, against the engine
//!   with FakeAx loaded with the fixture model (no permission, no app).
//! - `live`: the same scripted tasks through the helper's `call` against the
//!   real Familiar Fixture, checked in its JSONL log (needs the grant, and
//!   `FM_EVAL_LIVE=1`).
//! - `agent`: headless Claude Code or pi runs of the task prompts, with
//!   transcripts and the audit log turned into the 15.4 metrics.

pub mod agent;
pub mod cli;
pub mod live;
pub mod model;
pub mod offline;
pub mod report;
pub mod run;
pub mod task;
