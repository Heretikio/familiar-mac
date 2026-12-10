//! Test harness: FakeAx loaded with hand-made snapshots, FakePlatform with
//! matching running apps and CG windows, and one shared FakeClock. Nothing
//! here needs a permission or sleeps.

#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;

use fm_ax_api::fake::{FakeAx, FakeClock, FakePlatform};
use fm_ax_api::snapshot::Snapshot;
use fm_ax_api::{ActivationPolicy, AxBackend, CgWindow, Clock, Platform, Rect, RunningApp};
use fm_engine::{Engine, EngineConfig};
use fm_proto::approval::TakeoverGate;
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{CallContext, ClientInfo, EngineApi, EngineResult, Refusals};
use fm_proto::ids::SessionId;
use fm_proto::policy::{RefusalReason, RefusedRules, TargetIdentity};
use fm_proto::results::RESULT_BYTE_CAP;
use fm_proto::tools::ToolCall;
use fm_proto::wire::HelloKind;
use serde_json::Value;

pub fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("testdata")
        .join(name)
}

pub fn snapshot(name: &str) -> Snapshot {
    let s = std::fs::read_to_string(testdata(&format!("{name}.json"))).unwrap();
    Snapshot::from_json(&s).unwrap()
}

/// The first CG window id of each snapshot app, so goldens read like the design.
pub fn base_window_id(pid: i32) -> u32 {
    match pid {
        812 => 4821,
        700 => 7001,
        400 => 4001,
        500 => 5001,
        600 => 6001,
        p => p as u32 * 10,
    }
}

pub fn start_time(pid: i32) -> u64 {
    1_000 + pid as u64
}

pub struct H {
    pub ax: Arc<FakeAx>,
    pub platform: Arc<FakePlatform>,
    pub clock: Arc<FakeClock>,
    order: u32,
}

impl H {
    /// Loads the named snapshots; the first one's app is frontmost and its
    /// windows are in front.
    pub fn new(names: &[&str]) -> H {
        let ax = Arc::new(FakeAx::new());
        let clock = ax.clock();
        let mut h = H {
            ax,
            platform: Arc::new(FakePlatform::new()),
            clock,
            order: 0,
        };
        for (i, n) in names.iter().enumerate() {
            h.load(n, i == 0);
        }
        h
    }

    pub fn load(&mut self, name: &str, frontmost: bool) {
        let s = snapshot(name);
        let pid = s.app.pid;
        let mut app = FakePlatform::app_for(&s.app, start_time(pid));
        app.frontmost = frontmost;
        app.path = Some(format!("/Applications/{}.app", s.app.name));
        let mut wins = self.platform.windows();
        let base = base_window_id(pid);
        let mut k = 0;
        for c in &s.root.children {
            if c.role != "AXWindow" {
                continue;
            }
            let f = c
                .attrs
                .get("AXFrame")
                .and_then(|v| serde_json::from_value::<Rect>(v.clone()).ok());
            let minimized = c
                .attrs
                .get("AXMinimized")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(b) = f {
                wins.push(CgWindow {
                    id: base + k,
                    pid,
                    bounds: b,
                    layer: 0,
                    on_screen: !minimized,
                    order: self.order,
                });
                self.order += 1;
            }
            k += 1;
        }
        self.ax.load(s).unwrap();
        self.platform.add_app(app);
        self.platform.set_windows(wins);
    }

    /// A running app with no snapshot (refused apps, apps without AX), with
    /// one CG window in front of the others when `window` is set.
    pub fn add_plain_app(&mut self, pid: i32, bundle: &str, name: &str, window: Option<Rect>) {
        self.platform.add_app(RunningApp {
            pid,
            start_time: start_time(pid),
            bundle_id: Some(bundle.into()),
            name: name.into(),
            path: None,
            frontmost: false,
            hidden: false,
            policy: ActivationPolicy::Regular,
        });
        if let Some(b) = window {
            let mut wins = self.platform.windows();
            for w in wins.iter_mut() {
                w.order += 1;
            }
            wins.push(CgWindow {
                id: pid as u32 * 10,
                pid,
                bounds: b,
                layer: 0,
                on_screen: true,
                order: 0,
            });
            self.platform.set_windows(wins);
        }
    }

    pub fn config() -> EngineConfig {
        EngineConfig {
            ax_deadline: std::time::Duration::from_secs(10),
            ..EngineConfig::default()
        }
    }

    pub fn engine(&self) -> Engine<FakeAx, FakePlatform, FakeClock> {
        self.engine_with(H::config())
    }

    pub fn engine_with(&self, cfg: EngineConfig) -> Engine<FakeAx, FakePlatform, FakeClock> {
        Engine::with_config(
            self.ax.clone(),
            self.platform.clone(),
            self.clock.clone(),
            Arc::new(RefusedRules::defaults()),
            cfg,
        )
    }

    /// An engine whose settings store answers the take-over gate with
    /// `gate` (and refuses like the defaults otherwise).
    pub fn engine_gate(&self, gate: TakeoverGate) -> Engine<FakeAx, FakePlatform, FakeClock> {
        self.engine_gate_with(Arc::new(GateRules::new(gate)), H::config())
    }

    pub fn engine_gate_with(
        &self,
        rules: Arc<GateRules>,
        cfg: EngineConfig,
    ) -> Engine<FakeAx, FakePlatform, FakeClock> {
        Engine::with_config(
            self.ax.clone(),
            self.platform.clone(),
            self.clock.clone(),
            rules,
            cfg,
        )
    }

    /// An engine over another backend (a wrapper around this FakeAx).
    pub fn engine_over<B: AxBackend>(
        &self,
        b: Arc<B>,
        cfg: EngineConfig,
    ) -> Engine<B, FakePlatform, FakeClock> {
        Engine::with_config(
            b,
            self.platform.clone(),
            self.clock.clone(),
            Arc::new(RefusedRules::defaults()),
            cfg,
        )
    }

    pub fn now(&self) -> std::time::Instant {
        self.clock.now()
    }
}

/// The default refusals with a take-over gate, an ask answer and the
/// restore setting a test chooses; records every ask.
pub struct GateRules {
    pub gate: Mutex<TakeoverGate>,
    pub answer: Mutex<Result<(), ToolError>>,
    pub asks: Mutex<Vec<String>>,
    pub restore: Mutex<bool>,
    /// Runs while the ask is open (the person clicking, the stop key).
    #[allow(clippy::type_complexity)]
    pub on_ask: Mutex<Option<Box<dyn Fn() + Send>>>,
    rules: RefusedRules,
}

impl GateRules {
    pub fn new(gate: TakeoverGate) -> GateRules {
        GateRules {
            gate: Mutex::new(gate),
            answer: Mutex::new(Ok(())),
            asks: Mutex::new(Vec::new()),
            restore: Mutex::new(true),
            on_ask: Mutex::new(None),
            rules: RefusedRules::defaults(),
        }
    }
}

impl Refusals for GateRules {
    fn check(&self, target: &TargetIdentity) -> Option<RefusalReason> {
        self.rules.check(target)
    }
    fn takeover_gate(&self) -> TakeoverGate {
        *self.gate.lock().unwrap()
    }
    fn ask_takeover(
        &self,
        _ctx: &CallContext,
        app: Option<&TargetIdentity>,
        what: &str,
    ) -> Result<(), ToolError> {
        self.asks.lock().unwrap().push(format!(
            "{}: {what}",
            app.map(|a| a.name.as_str()).unwrap_or("?")
        ));
        if let Some(f) = self.on_ask.lock().unwrap().as_ref() {
            f();
        }
        self.answer.lock().unwrap().clone()
    }
    fn restore_after_takeover(&self) -> bool {
        *self.restore.lock().unwrap()
    }
}

pub fn ctx(session: &str) -> CallContext {
    CallContext::new(
        SessionId::new(session).unwrap(),
        Arc::new(ClientInfo::named("test", HelloKind::Mcp)),
    )
}

/// Runs one call and checks the invariants every result keeps: under the
/// byte cap, and an error is a catalogue error with its fixed next step.
pub fn call<E: EngineApi>(e: &E, c: &CallContext, tool: &str, args: Value) -> EngineResult {
    let call =
        ToolCall::parse(tool, args).unwrap_or_else(|e| panic!("bad test call: {}", e.render()));
    let r = e.run(c, &call);
    check_invariants(&r);
    r
}

pub fn check_invariants(r: &EngineResult) {
    let t = &r.output.text;
    assert!(t.len() < RESULT_BYTE_CAP, "{} bytes", t.len());
    assert!(!t.contains('\u{2014}'), "em dash in output: {t}");
    if r.output.is_error {
        let first = t.lines().next().unwrap();
        let code = first
            .strip_prefix("Error [")
            .and_then(|x| x.split_once(']'))
            .map(|(c, _)| c)
            .unwrap_or_else(|| panic!("not a catalogue error: {t}"));
        let code = ErrorCode::parse(code).unwrap_or_else(|| panic!("unknown code in {t}"));
        assert_eq!(
            t.lines().nth(1).unwrap(),
            format!("Next step: {}", code.next_step()),
            "{t}"
        );
        assert_eq!(r.audit.error, Some(code), "{t}");
    } else {
        assert!(r.audit.error.is_none(), "{t}");
    }
}

pub fn ok<E: EngineApi>(e: &E, c: &CallContext, tool: &str, args: Value) -> String {
    let r = call(e, c, tool, args);
    assert!(!r.output.is_error, "{tool} failed: {}", r.output.text);
    r.output.text
}

pub fn fails<E: EngineApi>(
    e: &E,
    c: &CallContext,
    tool: &str,
    args: Value,
    code: ErrorCode,
) -> String {
    let r = call(e, c, tool, args);
    assert!(
        r.output.is_error,
        "{tool} should fail with {code}: {}",
        r.output.text
    );
    assert!(
        r.output.text.starts_with(&format!("Error [{code}]")),
        "wanted {code}: {}",
        r.output.text
    );
    r.output.text
}

/// The ref shown on the line that contains `needle`.
pub fn ref_of(text: &str, needle: &str) -> String {
    let line = text
        .lines()
        .find(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no line with {needle:?} in:\n{text}"));
    let i = line
        .find("[m")
        .unwrap_or_else(|| panic!("no ref on {line:?}"));
    let rest = &line[i + 1..];
    rest[..rest.find(']').unwrap()].to_string()
}

/// Compares with `testdata/golden/<name>.txt`; `UPDATE_GOLDEN=1` rewrites it.
/// Also checks the token budget (bytes divided by 4).
pub fn golden(name: &str, text: &str, budget_tokens: usize) {
    let path = testdata(&format!("golden/{name}.txt"));
    let tokens = text.len().div_ceil(4);
    assert!(
        tokens <= budget_tokens,
        "{name}: {tokens} tokens, budget {budget_tokens}\n{text}"
    );
    if std::env::var("UPDATE_GOLDEN").is_ok() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{text}\n")).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("missing golden {path:?}; run with UPDATE_GOLDEN=1"));
    assert_eq!(text, want.trim_end_matches('\n'), "golden {name} differs");
}

pub fn frontmost(p: &FakePlatform) -> Option<i32> {
    p.frontmost_pid()
}

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use fm_ax_api::fake::{FakeEl, FakeTree};
use fm_ax_api::{AxErr, AxValue, Pid};

type Edit = Box<dyn FnOnce(&mut FakeTree) + Send>;
type Before = Box<dyn Fn(&str, &FakeEl) + Send + Sync>;

/// A FakeAx wrapper for what FakeAx alone cannot show: UI changes at set
/// times on the FakeClock (an app updating while the engine polls), a hook
/// before every call (gates for the threading tests), and elements hosted
/// by another process.
pub struct Wrap {
    pub inner: Arc<FakeAx>,
    clock: Arc<FakeClock>,
    edits: Mutex<Vec<(Duration, Edit)>>,
    before: Mutex<Option<Arc<Before>>>,
    owners: Mutex<HashMap<u64, Pid>>,
}

impl Wrap {
    pub fn new(h: &H) -> Arc<Wrap> {
        Arc::new(Wrap {
            inner: h.ax.clone(),
            clock: h.clock.clone(),
            edits: Mutex::new(Vec::new()),
            before: Mutex::new(None),
            owners: Mutex::new(HashMap::new()),
        })
    }

    /// Applies `f` to the tree once the clock has advanced `at` from now.
    pub fn at(&self, at: Duration, f: impl FnOnce(&mut FakeTree) + Send + 'static) {
        let when = self.clock.elapsed() + at;
        self.edits.lock().unwrap().push((when, Box::new(f)));
    }

    pub fn before_each(&self, f: impl Fn(&str, &FakeEl) + Send + Sync + 'static) {
        *self.before.lock().unwrap() = Some(Arc::new(Box::new(f)));
    }

    /// `pid_of` answers `pid` for this element (a view hosted by another app).
    pub fn host(&self, el: u64, pid: Pid) {
        self.owners.lock().unwrap().insert(el, pid);
    }

    fn enter(&self, op: &str, el: &FakeEl) {
        let now = self.clock.elapsed();
        let due: Vec<Edit> = {
            let mut e = self.edits.lock().unwrap();
            let mut due = Vec::new();
            let mut i = 0;
            while i < e.len() {
                if e[i].0 <= now {
                    due.push(e.remove(i).1);
                } else {
                    i += 1;
                }
            }
            due
        };
        for f in due {
            self.inner.with_tree(f);
        }
        let b = self.before.lock().unwrap().clone();
        if let Some(b) = b {
            b(op, el);
        }
    }
}

impl AxBackend for Wrap {
    type El = FakeEl;

    fn trusted(&self) -> bool {
        self.inner.trusted()
    }
    fn app_element(&self, pid: Pid) -> FakeEl {
        self.inner.app_element(pid)
    }
    fn pid_of(&self, el: &FakeEl) -> Result<Pid, AxErr> {
        self.enter("pid_of", el);
        if let Some(p) = self.owners.lock().unwrap().get(&el.0) {
            return Ok(*p);
        }
        self.inner.pid_of(el)
    }
    fn attrs(
        &self,
        el: &FakeEl,
        names: &[&'static str],
    ) -> Result<Vec<Option<AxValue<FakeEl>>>, AxErr> {
        self.enter("attrs", el);
        self.inner.attrs(el, names)
    }
    fn attr(&self, el: &FakeEl, name: &'static str) -> Result<Option<AxValue<FakeEl>>, AxErr> {
        self.enter("attr", el);
        self.inner.attr(el, name)
    }
    fn attr_names(&self, el: &FakeEl) -> Result<Vec<String>, AxErr> {
        self.enter("attr_names", el);
        self.inner.attr_names(el)
    }
    fn action_names(&self, el: &FakeEl) -> Result<Vec<String>, AxErr> {
        self.enter("action_names", el);
        self.inner.action_names(el)
    }
    fn settable(&self, el: &FakeEl, name: &'static str) -> Result<bool, AxErr> {
        self.enter("settable", el);
        self.inner.settable(el, name)
    }
    fn set_attr(&self, el: &FakeEl, name: &'static str, v: AxValue<FakeEl>) -> Result<(), AxErr> {
        self.enter("set_attr", el);
        self.inner.set_attr(el, name, v)
    }
    fn perform(&self, el: &FakeEl, action: &'static str) -> Result<(), AxErr> {
        self.enter("perform", el);
        self.inner.perform(el, action)
    }
    fn element_at(&self, app: &FakeEl, x: f64, y: f64) -> Result<Option<FakeEl>, AxErr> {
        self.enter("element_at", app);
        self.inner.element_at(app, x, y)
    }
    fn param_attr(
        &self,
        el: &FakeEl,
        name: &'static str,
        p: AxValue<FakeEl>,
    ) -> Result<Option<AxValue<FakeEl>>, AxErr> {
        self.enter("param_attr", el);
        self.inner.param_attr(el, name, p)
    }
    fn set_timeout(&self, seconds: f32) {
        self.inner.set_timeout(seconds)
    }
}

/// Grows the Ledger snapshot's invoice table (`table_list`) to `n` rows,
/// built the way the snapshot's own rows are (its JSON keeps 12 rows).
pub fn grow_invoices(h: &H, n: usize) {
    use fm_ax_api::snapshot::SnapNode;
    use serde_json::json;
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    h.ax.with_tree(|t| {
        let have = t
            .children(100010)
            .into_iter()
            .filter(|k| t.role(*k) == Some("AXRow"))
            .count();
        for i in have..n {
            let rid = 110_000 + i as u64 * 10;
            let y = 160 + 22 * i as i64;
            let vals = [
                format!("Invoice {}", 1001 + i),
                format!("{} {}", i % 28 + 1, MONTHS[i % 12]),
                format!("${}.00", (i * 37) % 900 + 10),
            ];
            let xs = [(110, 260), (370, 140), (510, 160)];
            let ids = ["NameCell", "DateCell", "AmountCell"];
            let mut row = SnapNode::new(rid, "AXRow")
                .attr("AXFrame", json!([100, y, 680, 22]))
                .settable("AXSelected");
            for k in 0..3 {
                let cid = rid + 1 + 2 * k as u64;
                let (x, w) = xs[k];
                row = row.child(
                    SnapNode::new(cid, "AXCell")
                        .attr("AXIdentifier", json!(ids[k]))
                        .attr("AXFrame", json!([x, y, w, 22]))
                        .child(
                            SnapNode::new(cid + 1, "AXStaticText")
                                .attr("AXValue", json!(vals[k]))
                                .attr("AXFrame", json!([x + 4, y + 2, w - 8, 18])),
                        ),
                );
            }
            t.add_child(100010, row).unwrap();
        }
    });
}
