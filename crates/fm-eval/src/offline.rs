//! `fm-eval offline`: the scripted fixture tasks in process, against
//! `Engine<TimedAx, FakePlatform, FakeClock>` loaded with the fixture model.
//! Calls go through `ToolCall::parse`, exactly as the MCP layer hands them
//! to the engine after argument repair. Nothing here needs a permission,
//! starts an app or sleeps.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use fm_ax_api::fake::{FakeClock, FakePlatform};
use fm_engine::{Engine, EngineConfig};
use fm_proto::handler::{CallContext, ClientInfo, EngineApi};
use fm_proto::ids::SessionId;
use fm_proto::policy::RefusedRules;
use fm_proto::tools::ToolCall;
use fm_proto::wire::HelloKind;
use serde_json::Value;

use crate::model::{self, Model, TimedAx};
use crate::run::{Build, Caller, TaskRun, missing, run_script};
use crate::task::{Group, Task};

/// One task's engine and model.
pub struct Offline {
    model: Model,
    engine: Engine<TimedAx, FakePlatform, FakeClock>,
    ctx: CallContext,
}

impl Offline {
    pub fn new(models: &Path) -> Result<Offline, String> {
        let model = model::fixture(models)?;
        let cfg = EngineConfig {
            ax_deadline: Duration::from_secs(10),
            ..EngineConfig::default()
        };
        let engine = Engine::with_config(
            model.ax.clone(),
            model.platform.clone(),
            model.clock.clone(),
            Arc::new(RefusedRules::defaults()),
            cfg,
        );
        let ctx = CallContext::new(
            SessionId::new("eval-offline").expect("a valid session id"),
            Arc::new(ClientInfo::named("fm-eval offline", HelloKind::Mcp)),
        );
        Ok(Offline { model, engine, ctx })
    }

    pub fn clock(&self) -> Arc<FakeClock> {
        self.model.clock.clone()
    }
}

impl Caller for Offline {
    fn app(&self) -> String {
        format!("pid:{}", model::PID)
    }

    fn call(&mut self, tool: &str, args: &Value) -> (String, bool) {
        let r = match ToolCall::parse(tool, args.clone()) {
            Ok(call) => {
                let r = self.engine.run(&self.ctx, &call);
                (r.output.text, r.output.is_error)
            }
            Err(e) => (e.render(), true),
        };
        self.model.poll();
        r
    }

    fn log_lines(&self) -> Vec<Value> {
        self.model.log.lines()
    }

    fn elapsed_ms(&self) -> u64 {
        self.model.clock.elapsed().as_millis() as u64
    }
}

/// Runs every task that can run offline; the others are reported skipped
/// with the reason.
pub fn run_all(tasks: &[Task], models: &Path, build: &dyn Build) -> Vec<TaskRun> {
    tasks.iter().map(|t| run_one(t, models, build)).collect()
}

pub fn run_one(t: &Task, models: &Path, build: &dyn Build) -> TaskRun {
    if t.script.is_none() {
        return TaskRun::skipped(t, format!("agent only: no scripted calls for {}", t.app));
    }
    if t.group != Group::Fixture {
        return TaskRun::skipped(t, format!("{} has no offline model", t.app));
    }
    if let Some(why) = missing(t, build) {
        return TaskRun::skipped(t, why);
    }
    if let Some(why) = &t.live_only {
        return TaskRun::skipped(t, format!("live only: {why}"));
    }
    let mut o = match Offline::new(models) {
        Ok(o) => o,
        Err(e) => {
            let mut r = TaskRun::skipped(t, String::new());
            r.status = crate::run::Status::Fail;
            r.reason = Some(format!("the fixture model does not load: {e}"));
            return r;
        }
    };
    run_script(t, &mut o, build.has_tool("mac_batch"))
}
