//! The offline fixture model: FakeAx loaded with `models/fixture.json` plus
//! hooks that imitate Familiar Fixture (DESIGN 15.2) closely enough for the
//! scripted eval tasks: the form's controls, the 500-row table, the outline,
//! the recreating table, the sheet, alert, popover, panel and context menu,
//! the timing window (an element 1.5 s after a press, a changing label, a
//! slow button) and the menus.
//!
//! Every hook writes the same JSONL lines the real fixture writes (see
//! `crates/fm-fixture/src/log.rs`), and a poller imitates the fixture's
//! 100 ms value poller after every call, so one checker reads the simulated
//! log offline and the real log live.
//!
//! What FakeAx alone cannot show, [`TimedAx`] adds: UI changes at set times
//! on the FakeClock, and a slow element whose press holds past the AX
//! messaging timeout.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fm_ax_api::fake::{FakeAx, FakeClock, FakeEl, FakePlatform, FakeTree};
use fm_ax_api::snapshot::{SnapNode, Snapshot};
use fm_ax_api::{AxBackend, AxErr, AxValue, CgWindow, Pid, Platform, Rect};
use serde_json::{Value, json};

/// The model's pid (any number no real test uses).
pub const PID: Pid = 900;
/// The fixture's AX messaging timeout as the app sets it (DESIGN 6.3).
pub const AX_TIMEOUT: Duration = Duration::from_secs(2);
/// How long the slow button blocks (the fixture's `--slow-ms` default).
pub const SLOW: Duration = Duration::from_millis(3000);
/// Seconds before the late element appears (`timing::LATE_SECS`).
pub const LATE: Duration = Duration::from_millis(1500);

/// Rows of the static table (`list::TABLE_ROWS`).
pub const TABLE_ROWS: usize = 500;

const INVOICE_BASE: u64 = 10_000;
const TASK_BASE: u64 = 70_000;
const OUTLINE: &[&str] = &["Fruits", "Vegetables", "Grains"];

/// The folder of the model files.
pub fn models_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("models")
}

// ---------------------------------------------------------------------------
// The simulated fixture log.

/// The fixture's JSONL log, kept in memory: `{"seq","t_ms","event","control","value"}`.
pub struct SimLog {
    lines: Mutex<Vec<Value>>,
    clock: Arc<FakeClock>,
}

impl SimLog {
    fn new(clock: Arc<FakeClock>) -> SimLog {
        SimLog {
            lines: Mutex::new(Vec::new()),
            clock,
        }
    }

    pub fn log(&self, event: &str, control: Option<&str>, value: Option<Value>) {
        let mut l = self.lines.lock().unwrap_or_else(|p| p.into_inner());
        let mut o = serde_json::Map::new();
        o.insert("seq".into(), json!(l.len() as u64 + 1));
        o.insert(
            "t_ms".into(),
            json!(self.clock.elapsed().as_millis() as u64),
        );
        o.insert("event".into(), json!(event));
        if let Some(c) = control {
            o.insert("control".into(), json!(c));
        }
        if let Some(v) = value {
            o.insert("value".into(), v);
        }
        l.push(Value::Object(o));
    }

    pub fn lines(&self) -> Vec<Value> {
        self.lines.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

// ---------------------------------------------------------------------------
// The value poller.

#[derive(Debug, Clone, Copy)]
enum Kind {
    Text,
    Secure,
    Toggle,
    Num,
    Int,
    /// A table: the selected row's index, -1 when none.
    TableSelect,
    /// An outline: the selected item's text, null when none.
    OutlineSelect,
}

struct Watch {
    control: &'static str,
    id: u64,
    kind: Kind,
}

/// Imitates the fixture's poller: every watched control whose value changed
/// since the last look gets a `value` (or `select`) line.
pub struct Poller {
    watches: Vec<Watch>,
    last: Mutex<HashMap<&'static str, Value>>,
    log: Arc<SimLog>,
}

fn text_of(t: &FakeTree, id: u64) -> Option<String> {
    t.get(id, "AXValue")
        .and_then(Value::as_str)
        .map(String::from)
        .or_else(|| {
            t.get(id, "AXTitle")
                .and_then(Value::as_str)
                .map(String::from)
        })
}

/// The text of a row: its first static text, depth first.
fn row_text(t: &FakeTree, row: u64) -> String {
    let mut stack = vec![row];
    while let Some(id) = stack.pop() {
        if t.role(id) == Some("AXStaticText")
            && let Some(s) = text_of(t, id)
        {
            return s;
        }
        let mut k = t.children(id);
        k.reverse();
        stack.extend(k);
    }
    String::new()
}

fn selected_row(t: &FakeTree, table: u64) -> Option<(usize, u64)> {
    t.children(table)
        .into_iter()
        .enumerate()
        .find(|(_, r)| t.get(*r, "AXSelected").and_then(Value::as_bool) == Some(true))
}

impl Poller {
    fn value(&self, t: &FakeTree, w: &Watch) -> Option<Value> {
        if !t.contains(w.id) {
            return None;
        }
        let v = t.get(w.id, "AXValue").cloned().unwrap_or(Value::Null);
        Some(match w.kind {
            Kind::Text => json!(v.as_str().unwrap_or_default()),
            Kind::Secure => json!({"len": v.as_str().unwrap_or_default().chars().count()}),
            Kind::Toggle => json!(v.as_i64().unwrap_or(0) == 1 || v.as_bool() == Some(true)),
            Kind::Num => json!((v.as_f64().unwrap_or(0.0) * 100.0).round() / 100.0),
            Kind::Int => json!(v.as_i64().unwrap_or(0)),
            Kind::TableSelect => json!(selected_row(t, w.id).map(|(i, _)| i as i64).unwrap_or(-1)),
            Kind::OutlineSelect => match selected_row(t, w.id) {
                Some((_, r)) => json!(row_text(t, r)),
                None => Value::Null,
            },
        })
    }

    /// Logs every change. A control that appears is registered without a
    /// line (the fixture's `watch`); one that disappears is forgotten.
    pub fn poll(&self, t: &FakeTree) {
        let mut last = self.last.lock().unwrap_or_else(|p| p.into_inner());
        for w in &self.watches {
            match self.value(t, w) {
                None => {
                    last.remove(w.control);
                }
                Some(v) => match last.get(w.control) {
                    None => {
                        last.insert(w.control, v);
                    }
                    Some(old) if *old == v => {}
                    Some(_) => {
                        let event = match w.kind {
                            Kind::TableSelect | Kind::OutlineSelect => "select",
                            _ => "value",
                        };
                        self.log.log(event, Some(w.control), Some(v.clone()));
                        last.insert(w.control, v);
                    }
                },
            }
        }
    }

    /// The current value of a watched control, as logged.
    fn current(&self, t: &FakeTree, control: &str) -> Value {
        self.watches
            .iter()
            .find(|w| w.control == control)
            .and_then(|w| self.value(t, w))
            .unwrap_or(Value::Null)
    }
}

// ---------------------------------------------------------------------------
// The timed wrapper.

type Edit = Box<dyn FnOnce(&mut FakeTree) + Send>;

/// Edits due at a time on the FakeClock.
#[derive(Default)]
pub struct Schedule {
    edits: Mutex<Vec<(Duration, Edit)>>,
}

impl Schedule {
    fn at(&self, when: Duration, f: impl FnOnce(&mut FakeTree) + Send + 'static) {
        self.edits
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((when, Box::new(f)));
    }

    fn due(&self, now: Duration) -> Vec<Edit> {
        let mut e = self.edits.lock().unwrap_or_else(|p| p.into_inner());
        let mut out = Vec::new();
        let mut i = 0;
        while i < e.len() {
            if e[i].0 <= now {
                out.push(e.remove(i).1);
            } else {
                i += 1;
            }
        }
        out
    }
}

/// FakeAx plus timed edits and slow elements.
pub struct TimedAx {
    pub inner: Arc<FakeAx>,
    clock: Arc<FakeClock>,
    schedule: Arc<Schedule>,
    slow: HashSet<u64>,
}

impl TimedAx {
    fn tick(&self) {
        for f in self.schedule.due(self.clock.elapsed()) {
            self.inner.with_tree(f);
        }
    }
}

impl AxBackend for TimedAx {
    type El = FakeEl;

    fn trusted(&self) -> bool {
        self.inner.trusted()
    }
    fn app_element(&self, pid: Pid) -> FakeEl {
        self.tick();
        self.inner.app_element(pid)
    }
    fn pid_of(&self, el: &FakeEl) -> Result<Pid, AxErr> {
        self.tick();
        self.inner.pid_of(el)
    }
    fn attrs(
        &self,
        el: &FakeEl,
        names: &[&'static str],
    ) -> Result<Vec<Option<AxValue<FakeEl>>>, AxErr> {
        self.tick();
        self.inner.attrs(el, names)
    }
    fn attr(&self, el: &FakeEl, name: &'static str) -> Result<Option<AxValue<FakeEl>>, AxErr> {
        self.tick();
        self.inner.attr(el, name)
    }
    fn attr_names(&self, el: &FakeEl) -> Result<Vec<String>, AxErr> {
        self.tick();
        self.inner.attr_names(el)
    }
    fn action_names(&self, el: &FakeEl) -> Result<Vec<String>, AxErr> {
        self.tick();
        self.inner.action_names(el)
    }
    fn settable(&self, el: &FakeEl, name: &'static str) -> Result<bool, AxErr> {
        self.tick();
        self.inner.settable(el, name)
    }
    fn set_attr(&self, el: &FakeEl, name: &'static str, v: AxValue<FakeEl>) -> Result<(), AxErr> {
        self.tick();
        self.inner.set_attr(el, name, v)
    }
    fn perform(&self, el: &FakeEl, action: &'static str) -> Result<(), AxErr> {
        self.tick();
        self.inner.perform(el, action)?;
        if self.slow.contains(&el.0) {
            // The app's main thread is blocked: the reply never comes in time.
            self.clock.advance(AX_TIMEOUT);
            return Err(AxErr::CannotComplete);
        }
        Ok(())
    }
    fn element_at(&self, app: &FakeEl, x: f64, y: f64) -> Result<Option<FakeEl>, AxErr> {
        self.tick();
        self.inner.element_at(app, x, y)
    }
    fn param_attr(
        &self,
        el: &FakeEl,
        name: &'static str,
        p: AxValue<FakeEl>,
    ) -> Result<Option<AxValue<FakeEl>>, AxErr> {
        self.tick();
        self.inner.param_attr(el, name, p)
    }
    fn set_timeout(&self, seconds: f32) {
        self.inner.set_timeout(seconds)
    }
}

// ---------------------------------------------------------------------------
// Building the model.

/// The fixture model, ready for an engine.
pub struct Model {
    pub ax: Arc<TimedAx>,
    pub platform: Arc<FakePlatform>,
    pub clock: Arc<FakeClock>,
    pub log: Arc<SimLog>,
    pub poller: Arc<Poller>,
}

impl Model {
    /// Runs the poller once (the runner calls this after every tool call).
    pub fn poll(&self) {
        let p = self.poller.clone();
        self.ax.inner.with_tree(|t| p.poll(t));
    }
}

fn node(id: u64, role: &str) -> SnapNode {
    SnapNode::new(id, role)
}

fn frame(x: f64, y: f64, w: f64, h: f64) -> Value {
    json!([x, y, w, h])
}

fn button(id: u64, title: &str, ident: &str, f: Value) -> SnapNode {
    node(id, "AXButton")
        .attr("AXTitle", json!(title))
        .attr("AXIdentifier", json!(ident))
        .attr("AXFrame", f)
        .action("AXPress")
}

fn text(id: u64, value: &str, f: Value) -> SnapNode {
    node(id, "AXStaticText")
        .attr("AXValue", json!(value))
        .attr("AXFrame", f)
}

fn menu_item(id: u64, title: &str, ident: Option<&str>) -> SnapNode {
    let mut n = node(id, "AXMenuItem")
        .attr("AXTitle", json!(title))
        .attr("AXEnabled", json!(true))
        .action("AXPress")
        .action("AXCancel");
    if let Some(i) = ident {
        n = n.attr("AXIdentifier", json!(i));
    }
    n
}

/// A table row with one text cell per column, ids `base..base + 1 + 2 * cols`.
fn row(base: u64, y: f64, x: f64, cells: &[(&str, f64, Option<String>)]) -> SnapNode {
    let mut r = node(base, "AXRow")
        .attr("AXSelected", json!(false))
        .attr("AXFrame", frame(x, y, 460.0, 20.0));
    let mut cx = x;
    for (k, (value, w, ident)) in cells.iter().enumerate() {
        let id = base + 1 + 2 * k as u64;
        let mut t = text(id + 1, value, frame(cx, y, *w, 20.0));
        if let Some(i) = ident {
            t = t.attr("AXIdentifier", json!(i));
        }
        r = r.child(
            node(id, "AXCell")
                .attr("AXFrame", frame(cx, y, *w, 20.0))
                .child(t),
        );
        cx += w;
    }
    r
}

fn task_row(i: usize, title: &str) -> SnapNode {
    row(
        TASK_BASE + 10 * i as u64,
        540.0 + 20.0 * i as f64,
        556.0,
        &[(title, 300.0, Some(format!("list.live.row{i}")))],
    )
}

/// Loads the snapshot and fills in what is generated (the long notes, the
/// 500 rows, the outline and the recreating table's first rows).
fn snapshot(dir: &Path) -> Result<Snapshot, String> {
    let path = dir.join("fixture.json");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut s = Snapshot::from_json(&text)?;
    fn find(n: &mut SnapNode, id: u64) -> Option<&mut SnapNode> {
        if n.id == id {
            return Some(n);
        }
        n.children.iter_mut().find_map(|c| find(c, id))
    }
    let notes = "Dear Sam, thanks for the letter. ".repeat(40);
    find(&mut s.root, 105)
        .ok_or("no notes node 105")?
        .attrs
        .insert("AXValue".into(), json!(notes.trim_end()));
    let table = find(&mut s.root, 203).ok_or("no table node 203")?;
    for i in 0..TABLE_ROWS {
        table.children.push(row(
            INVOICE_BASE + 5 * i as u64,
            124.0 + 20.0 * i as f64,
            556.0,
            &[
                (&format!("Invoice {}", 1001 + i), 200.0, None),
                (&format!("${}.00", i + 1), 120.0, None),
            ],
        ));
    }
    let outline = find(&mut s.root, 206).ok_or("no outline node 206")?;
    for (i, name) in OUTLINE.iter().enumerate() {
        outline.children.push(
            row(
                6100 + 10 * i as u64,
                358.0 + 20.0 * i as f64,
                556.0,
                &[(name, 300.0, None)],
            )
            .attr("AXDisclosing", json!(false))
            .attr("AXDisclosureLevel", json!(0)),
        );
    }
    let live = find(&mut s.root, 209).ok_or("no recreating table node 209")?;
    for i in 0..5 {
        live.children.push(task_row(i, &format!("Task {}", i + 1)));
    }
    Ok(s)
}

/// CG window ids for the model's windows.
fn cg_id(ax_window: u64) -> u32 {
    9000 + ax_window as u32
}

fn cg(ax_window: u64, b: Rect, order: u32) -> CgWindow {
    CgWindow {
        id: cg_id(ax_window),
        pid: PID,
        bounds: b,
        layer: 0,
        on_screen: true,
        order,
    }
}

/// Adds a window in front of the others (an alert, a panel).
fn add_cg(p: &FakePlatform, w: CgWindow) {
    let mut wins = p.windows();
    for x in wins.iter_mut() {
        x.order += 1;
    }
    wins.push(CgWindow { order: 0, ..w });
    p.set_windows(wins);
}

fn remove_cg(p: &FakePlatform, id: u32) {
    let mut wins = p.windows();
    wins.retain(|w| w.id != id);
    p.set_windows(wins);
}

/// The value of a `window` log line: `{"change": "moved", "frame": [x, y, w, h]}`
/// (the same shape `fm-fixture` writes).
pub fn window_value(change: &str, r: Rect) -> Value {
    let n = |x: f64| x.round() as i64;
    json!({"change": change, "frame": [n(r.x), n(r.y), n(r.w), n(r.h)]})
}

/// Inserts `text` at the selected range of a text element (AXSelectedText).
fn insert_selected(t: &mut FakeTree, id: u64, text: &str) {
    let cur = t
        .get(id, "AXValue")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let units: Vec<u16> = cur.encode_utf16().collect();
    let (loc, len) = match t.get(id, "AXSelectedTextRange") {
        Some(Value::Array(a)) if a.len() == 2 => (
            a[0].as_u64().unwrap_or(0) as usize,
            a[1].as_u64().unwrap_or(0) as usize,
        ),
        _ => (units.len(), 0),
    };
    let from = loc.min(units.len());
    let to = (from + len).min(units.len());
    let mut out: Vec<u16> = units[..from].to_vec();
    out.extend(text.encode_utf16());
    let caret = out.len();
    out.extend(&units[to..]);
    t.set(id, "AXValue", json!(String::from_utf16_lossy(&out)));
    t.set(id, "AXSelectedTextRange", json!([caret, 0]));
}

/// Builds the fixture model from `dir` (normally [`models_dir`]).
pub fn fixture(dir: &Path) -> Result<Model, String> {
    let clock = Arc::new(FakeClock::new());
    let fake = Arc::new(FakeAx::with_clock(clock.clone()));
    let s = snapshot(dir)?;
    let windows: Vec<(u64, Rect)> = s
        .root
        .children
        .iter()
        .filter(|c| c.role == "AXWindow")
        .filter_map(|c| {
            let f = c.attrs.get("AXFrame")?;
            let r: Rect = serde_json::from_value(f.clone()).ok()?;
            Some((c.id, r))
        })
        .collect();
    let app = FakePlatform::app_for(&s.app, 4242);
    fake.load(s)?;
    let platform = Arc::new(FakePlatform::new());
    let mut app = app;
    app.frontmost = false;
    app.path = Some("/Applications/Familiar Fixture.app".into());
    platform.add_app(app);
    platform.set_windows(
        windows
            .iter()
            .enumerate()
            .map(|(i, (id, r))| cg(*id, *r, i as u32))
            .collect(),
    );
    let log = Arc::new(SimLog::new(clock.clone()));
    let schedule = Arc::new(Schedule::default());
    let w = |control, id, kind| Watch { control, id, kind };
    let poller = Arc::new(Poller {
        watches: vec![
            w("form.name", 102, Kind::Text),
            w("form.password", 103, Kind::Secure),
            w("form.search", 104, Kind::Text),
            w("form.notes", 105, Kind::Text),
            w("form.agree", 106, Kind::Toggle),
            w("form.notify", 107, Kind::Toggle),
            w("form.size.small", 109, Kind::Toggle),
            w("form.size.medium", 110, Kind::Toggle),
            w("form.size.large", 111, Kind::Toggle),
            w("form.color", 112, Kind::Text),
            w("form.city", 113, Kind::Text),
            w("form.volume", 114, Kind::Num),
            w("form.count", 115, Kind::Int),
            w("list.table", 203, Kind::TableSelect),
            w("list.outline", 206, Kind::OutlineSelect),
            w("list.live", 209, Kind::TableSelect),
            w("dialogs.sheet.field", 3102, Kind::Text),
        ],
        last: Mutex::new(HashMap::new()),
        log: log.clone(),
    });
    let m = Hooks {
        ax: fake.clone(),
        log: log.clone(),
        poller: poller.clone(),
        platform: platform.clone(),
        clock: clock.clone(),
        schedule: schedule.clone(),
    };
    m.install();
    fake.with_tree(|t| poller.poll(t));
    let ax = Arc::new(TimedAx {
        inner: fake,
        clock: clock.clone(),
        schedule,
        slow: [406].into_iter().collect(),
    });
    Ok(Model {
        ax,
        platform,
        clock,
        log,
        poller,
    })
}

struct Hooks {
    ax: Arc<FakeAx>,
    log: Arc<SimLog>,
    poller: Arc<Poller>,
    platform: Arc<FakePlatform>,
    clock: Arc<FakeClock>,
    schedule: Arc<Schedule>,
}

impl Hooks {
    fn press(&self, id: u64, f: impl FnMut(&mut FakeTree) + Send + 'static) {
        self.ax.on_perform(id, "AXPress", f);
    }

    /// A button that only logs `action` with its id.
    fn logs_action(&self, id: u64, control: &'static str) {
        let log = self.log.clone();
        self.press(id, move |_| log.log("action", Some(control), None));
    }

    fn install(&self) {
        self.form();
        self.lists();
        self.dialogs();
        self.timing();
        self.menus();
        self.windows();
    }

    /// Window moves, resizes, minimizing and closing, logged the way the
    /// fixture's window observers log them (`window` lines, M2).
    fn windows(&self) {
        for (id, name) in [
            (100, "form"),
            (200, "list"),
            (300, "dialogs"),
            (400, "timing"),
        ] {
            let cg = cg_id(id);
            let frame_of = move |t: &FakeTree| -> Rect {
                t.get(id, "AXFrame")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default()
            };
            let set_frame = {
                let p = self.platform.clone();
                move |t: &mut FakeTree, r: Rect| {
                    t.set(id, "AXFrame", frame(r.x, r.y, r.w, r.h));
                    let mut wins = p.windows();
                    for w in wins.iter_mut().filter(|w| w.id == cg) {
                        w.bounds = r;
                    }
                    p.set_windows(wins);
                }
            };
            let (log, sf) = (self.log.clone(), set_frame.clone());
            self.ax.on_set(id, "AXPosition", move |t, v| {
                if let AxValue::Point(x, y) = v {
                    let r = Rect {
                        x: *x,
                        y: *y,
                        ..frame_of(t)
                    };
                    sf(t, r);
                    log.log("window", Some(name), Some(window_value("moved", r)));
                }
            });
            let (log, sf) = (self.log.clone(), set_frame);
            self.ax.on_set(id, "AXSize", move |t, v| {
                if let AxValue::Size(w, h) = v {
                    let r = Rect {
                        w: *w,
                        h: *h,
                        ..frame_of(t)
                    };
                    sf(t, r);
                    log.log("window", Some(name), Some(window_value("resized", r)));
                }
            });
            let (log, p) = (self.log.clone(), self.platform.clone());
            self.ax.on_set(id, "AXMinimized", move |t, v| {
                let Some(on) = v.as_bool() else { return };
                let was = t.get(id, "AXMinimized").and_then(Value::as_bool) == Some(true);
                t.set(id, "AXMinimized", json!(on));
                let mut wins = p.windows();
                for w in wins.iter_mut().filter(|w| w.id == cg) {
                    w.on_screen = !on;
                }
                p.set_windows(wins);
                if on != was {
                    let change = if on { "minimized" } else { "deminiaturized" };
                    log.log(
                        "window",
                        Some(name),
                        Some(window_value(change, frame_of(t))),
                    );
                }
            });
            let (log, p) = (self.log.clone(), self.platform.clone());
            self.press(id + 99, move |t| {
                let r = frame_of(t);
                t.remove(id);
                remove_cg(&p, cg);
                log.log("window", Some(name), Some(window_value("closed", r)));
            });
        }
    }

    fn form(&self) {
        self.logs_action(131, "form.submit");
        self.logs_action(130, "form.cancel");
        for (id, control) in [(106, "form.agree"), (107, "form.notify")] {
            let log = self.log.clone();
            self.press(id, move |t| {
                let on = t.get(id, "AXValue").and_then(Value::as_i64) == Some(1);
                t.set(id, "AXValue", json!(if on { 0 } else { 1 }));
                log.log("action", Some(control), Some(json!(!on)));
            });
        }
        for (id, size) in [(109, "small"), (110, "medium"), (111, "large")] {
            let log = self.log.clone();
            self.press(id, move |t| {
                for r in [109, 110, 111] {
                    t.set(r, "AXValue", json!(if r == id { 1 } else { 0 }));
                }
                log.log("action", Some("form.size"), Some(json!(size)));
            });
        }
        // The pop-up: AXPress opens its menu; an item press picks and closes.
        const MENU: u64 = 1120;
        self.press(112, move |t| {
            if t.contains(MENU) {
                return;
            }
            let mut m = node(MENU, "AXMenu").action("AXCancel");
            for (k, c) in ["Red", "Green", "Blue"].iter().enumerate() {
                m = m.child(menu_item(MENU + 1 + k as u64, c, None));
            }
            let _ = t.add_child(112, m);
        });
        self.ax.on_perform(MENU, "AXCancel", |t| t.remove(MENU));
        for (k, c) in ["Red", "Green", "Blue"].iter().enumerate() {
            let log = self.log.clone();
            self.press(MENU + 1 + k as u64, move |t| {
                t.set(112, "AXValue", json!(c));
                t.remove(MENU);
                log.log("action", Some("form.color"), Some(json!(c)));
            });
        }
        // Text insertion at the caret (AXSelectedText).
        for id in [102, 104, 105, 113, 3102] {
            self.ax.on_set(id, "AXSelectedText", move |t, v| {
                if let Some(s) = v.as_str() {
                    insert_selected(t, id, s);
                }
            });
        }
        // The stepper and its label.
        for (action, d) in [("AXIncrement", 1), ("AXDecrement", -1)] {
            let log = self.log.clone();
            self.ax.on_perform(115, action, move |t| {
                let v =
                    (t.get(115, "AXValue").and_then(Value::as_i64).unwrap_or(0) + d).clamp(0, 10);
                t.set(115, "AXValue", json!(v));
                t.set(116, "AXValue", json!(v.to_string()));
                log.log("action", Some("form.count"), Some(json!(v)));
            });
        }
        for (action, d) in [("AXIncrement", 10.0), ("AXDecrement", -10.0)] {
            let log = self.log.clone();
            self.ax.on_perform(114, action, move |t| {
                let v = (t.get(114, "AXValue").and_then(Value::as_f64).unwrap_or(0.0) + d)
                    .clamp(0.0, 100.0);
                t.set(114, "AXValue", json!(v));
                log.log("action", Some("form.volume"), Some(json!(v)));
            });
        }
    }

    fn lists(&self) {
        // Selection through the table's AXSelectedRows, read back on the rows.
        for table in [203, 206, 209] {
            self.ax.on_set(table, "AXSelectedRows", move |t, v| {
                let want: Vec<u64> = v
                    .as_list()
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|x| x.as_el().map(|e| e.0))
                    .collect();
                for r in t.children(table) {
                    t.set(r, "AXSelected", json!(want.contains(&r)));
                }
                let list: Vec<Value> = want.iter().map(|i| json!({"el": i})).collect();
                t.set(table, "AXSelectedRows", Value::Array(list));
            });
        }
        // Add Task: a new row, then a reload that builds every row anew.
        let log = self.log.clone();
        let reloads = Arc::new(Mutex::new(0u64));
        self.press(210, move |t| {
            let rows = t.children(209);
            let n = rows.len() + 1;
            let _ = t.add_child(209, task_row(n - 1, &format!("Task {n}")));
            log.log("action", Some("list.live.add"), Some(json!(n)));
            let mut k = reloads.lock().unwrap_or_else(|p| p.into_inner());
            *k += 1;
            for r in t.children(209) {
                let _ = t.recreate(r);
            }
            log.log(
                "reload",
                Some("list.live"),
                Some(json!({"reloads": *k, "rows": n})),
            );
        });
    }

    fn dialogs(&self) {
        // The sheet.
        const SHEET: u64 = 3100;
        let log = self.log.clone();
        self.press(302, move |t| {
            log.log("action", Some("dialogs.sheet.open"), None);
            if t.contains(SHEET) {
                return;
            }
            let sheet = node(SHEET, "AXSheet")
                .attr("AXTitle", json!("Rename"))
                .attr("AXIdentifier", json!("dialogs.sheet"))
                .attr("AXFrame", frame(1110.0, 82.0, 320.0, 140.0))
                .attr("AXDefaultButton", json!({"el": 3104}))
                .attr("AXCancelButton", json!({"el": 3103}))
                .child(text(3101, "New name:", frame(1126.0, 100.0, 80.0, 18.0)))
                .child(
                    node(3102, "AXTextField")
                        .attr("AXIdentifier", json!("dialogs.sheet.field"))
                        .attr("AXValue", json!("Untitled"))
                        .attr("AXSelectedTextRange", json!([0, 8]))
                        .attr("AXFrame", frame(1126.0, 124.0, 200.0, 22.0))
                        .action("AXConfirm")
                        .settable("AXValue")
                        .settable("AXSelectedText")
                        .settable("AXSelectedTextRange")
                        .settable("AXFocused"),
                )
                .child(button(
                    3103,
                    "Cancel",
                    "dialogs.sheet.cancel",
                    frame(1250.0, 180.0, 80.0, 28.0),
                ))
                .child(button(
                    3104,
                    "OK",
                    "dialogs.sheet.ok",
                    frame(1340.0, 180.0, 60.0, 28.0),
                ));
            let _ = t.add_child(300, sheet);
            log.log("open", Some("dialogs.sheet"), None);
        });
        for (id, control, result) in [
            (3104, "dialogs.sheet.ok", "ok"),
            (3103, "dialogs.sheet.cancel", "cancel"),
        ] {
            let log = self.log.clone();
            let poller = self.poller.clone();
            self.press(id, move |t| {
                log.log("action", Some(control), None);
                let field = poller.current(t, "dialogs.sheet.field");
                poller.poll(t);
                t.remove(SHEET);
                poller.poll(t);
                log.log(
                    "close",
                    Some("dialogs.sheet"),
                    Some(json!({"result": result, "field": field})),
                );
            });
        }

        // The alert: an app-modal dialog window.
        const ALERT: u64 = 3200;
        let alert_frame = Rect::new(1100.0, 200.0, 420.0, 170.0);
        let (log, p) = (self.log.clone(), self.platform.clone());
        self.press(303, move |t| {
            log.log("action", Some("dialogs.alert.open"), None);
            if t.contains(ALERT) {
                return;
            }
            let w = node(ALERT, "AXWindow")
                .attr("AXTitle", json!(""))
                .attr("AXSubrole", json!("AXDialog"))
                .attr(
                    "AXFrame",
                    frame(alert_frame.x, alert_frame.y, alert_frame.w, alert_frame.h),
                )
                .attr("AXMain", json!(true))
                .attr("AXModal", json!(true))
                .attr("AXDefaultButton", json!({"el": 3203}))
                .child(text(
                    3201,
                    "Delete the item?",
                    frame(1180.0, 220.0, 300.0, 18.0),
                ))
                .child(text(
                    3202,
                    "This cannot be undone.",
                    frame(1180.0, 244.0, 300.0, 18.0),
                ))
                .child(button(
                    3203,
                    "Delete",
                    "dialogs.alert.delete",
                    frame(1420.0, 330.0, 80.0, 28.0),
                ))
                .child(button(
                    3204,
                    "Keep",
                    "dialogs.alert.keep",
                    frame(1330.0, 330.0, 80.0, 28.0),
                ));
            if let Some(root) = t.root(PID) {
                let _ = t.add_child(root, w);
                t.set(root, "AXFocusedWindow", json!({"el": ALERT}));
            }
            add_cg(&p, cg(ALERT, alert_frame, 0));
            log.log("open", Some("dialogs.alert"), None);
        });
        for (id, result) in [(3203, "delete"), (3204, "keep")] {
            let (log, p) = (self.log.clone(), self.platform.clone());
            self.press(id, move |t| {
                t.remove(ALERT);
                if let Some(root) = t.root(PID) {
                    t.set(root, "AXFocusedWindow", json!({"el": 100}));
                }
                remove_cg(&p, cg_id(ALERT));
                log.log("close", Some("dialogs.alert"), Some(json!(result)));
            });
        }

        // The popover.
        const POPOVER: u64 = 3400;
        let log = self.log.clone();
        self.press(304, move |t| {
            log.log("action", Some("dialogs.popover.open"), None);
            if t.contains(POPOVER) {
                return;
            }
            let pop = node(POPOVER, "AXPopover")
                .attr("AXFrame", frame(1096.0, 215.0, 200.0, 90.0))
                .child(text(3401, "Popover", frame(1110.0, 225.0, 80.0, 18.0)))
                .child(button(
                    3402,
                    "Popover Action",
                    "dialogs.popover.action",
                    frame(1110.0, 250.0, 140.0, 24.0),
                ));
            let _ = t.add_child(300, pop);
            log.log("open", Some("dialogs.popover"), None);
        });
        let log = self.log.clone();
        self.press(3402, move |t| {
            log.log("action", Some("dialogs.popover.action"), None);
            t.remove(POPOVER);
            log.log("close", Some("dialogs.popover"), Some(json!("action")));
        });

        // The modal panel.
        const PANEL: u64 = 3300;
        let panel_frame = Rect::new(560.0, 300.0, 300.0, 120.0);
        let (log, p) = (self.log.clone(), self.platform.clone());
        self.press(305, move |t| {
            log.log("action", Some("dialogs.panel.open"), None);
            if t.contains(PANEL) {
                return;
            }
            let w = node(PANEL, "AXWindow")
                .attr("AXTitle", json!("Confirm Panel"))
                .attr("AXSubrole", json!("AXDialog"))
                .attr(
                    "AXFrame",
                    frame(panel_frame.x, panel_frame.y, panel_frame.w, panel_frame.h),
                )
                .attr("AXModal", json!(true))
                .attr("AXDefaultButton", json!({"el": 3303}))
                .child(text(
                    3301,
                    "Apply the change?",
                    frame(576.0, 330.0, 200.0, 18.0),
                ))
                .child(button(
                    3302,
                    "Dismiss",
                    "dialogs.panel.dismiss",
                    frame(640.0, 380.0, 90.0, 28.0),
                ))
                .child(button(
                    3303,
                    "Confirm",
                    "dialogs.panel.confirm",
                    frame(740.0, 380.0, 90.0, 28.0),
                ));
            if let Some(root) = t.root(PID) {
                let _ = t.add_child(root, w);
            }
            add_cg(&p, cg(PANEL, panel_frame, 0));
            log.log("open", Some("dialogs.panel"), None);
        });
        for (id, control, result) in [
            (3303, "dialogs.panel.confirm", "confirm"),
            (3302, "dialogs.panel.dismiss", "dismiss"),
        ] {
            let (log, p) = (self.log.clone(), self.platform.clone());
            self.press(id, move |t| {
                log.log("action", Some(control), None);
                t.remove(PANEL);
                remove_cg(&p, cg_id(PANEL));
                log.log("close", Some("dialogs.panel"), Some(json!(result)));
            });
        }

        // The context menu of the context target.
        const CONTEXT: u64 = 3500;
        self.ax.on_perform(306, "AXShowMenu", |t| {
            if t.contains(CONTEXT) {
                return;
            }
            let m = node(CONTEXT, "AXMenu")
                .action("AXCancel")
                .child(menu_item(3501, "Copy Item", Some("dialogs.context.copy")))
                .child(menu_item(
                    3502,
                    "Rename Item",
                    Some("dialogs.context.rename"),
                ));
            let _ = t.add_child(306, m);
        });
        self.ax
            .on_perform(CONTEXT, "AXCancel", |t| t.remove(CONTEXT));
        for (id, control) in [
            (3501, "dialogs.context.copy"),
            (3502, "dialogs.context.rename"),
        ] {
            let log = self.log.clone();
            self.press(id, move |t| {
                t.remove(CONTEXT);
                log.log("menu", Some(control), None);
            });
        }
    }

    fn timing(&self) {
        const LATER: u64 = 4100;
        let generation = Arc::new(Mutex::new(0u64));
        let (log, clock, schedule) = (self.log.clone(), self.clock.clone(), self.schedule.clone());
        self.press(402, move |t| {
            log.log("action", Some("timing.later.open"), None);
            let g = {
                let mut g = generation.lock().unwrap_or_else(|p| p.into_inner());
                *g += 1;
                *g
            };
            t.remove(LATER);
            let (log, generation) = (log.clone(), generation.clone());
            schedule.at(clock.elapsed() + LATE, move |t| {
                if *generation.lock().unwrap_or_else(|p| p.into_inner()) != g || t.contains(LATER) {
                    return;
                }
                let b = button(
                    LATER,
                    "Arrived",
                    "timing.later.button",
                    frame(1096.0, 495.0, 100.0, 24.0),
                );
                let _ = t.add_child(400, b);
                log.log("appear", Some("timing.later.button"), None);
            });
        });
        self.logs_action(LATER, "timing.later.button");
        let log = self.log.clone();
        let changes = Arc::new(Mutex::new(0u32));
        self.press(404, move |t| {
            let mut n = changes.lock().unwrap_or_else(|p| p.into_inner());
            *n += 1;
            let text = format!("Changed {n}");
            t.set(405, "AXValue", json!(text));
            log.log("action", Some("timing.change"), None);
            log.log("label", Some("timing.label"), Some(json!(text)));
        });
        let (log, clock, schedule) = (self.log.clone(), self.clock.clone(), self.schedule.clone());
        self.press(406, move |_| {
            log.log(
                "slow_start",
                Some("timing.slow"),
                Some(json!(SLOW.as_millis() as u64)),
            );
            let log = log.clone();
            schedule.at(clock.elapsed() + SLOW, move |_| {
                log.log("slow_end", Some("timing.slow"), None);
            });
        });
        let log = self.log.clone();
        self.press(407, move |_| {
            log.log(
                "ignored",
                Some("timing.keyonly"),
                Some(json!("the window is not key")),
            );
        });
    }

    fn menus(&self) {
        for (id, control) in [
            (5003, "menu.quit"),
            (5012, "menu.hello"),
            (5017, "menu.leaf"),
            (5018, "menu.sibling"),
            (5019, "menu.disabled"),
            (5020, "menu.shortcut"),
            (5021, "menu.export"),
            (5024, "menu.dynamic.1"),
        ] {
            let log = self.log.clone();
            self.press(id, move |_| log.log("menu", Some(control), None));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_loads_with_its_generated_rows() {
        let m = fixture(&models_dir()).unwrap();
        m.ax.inner.with_tree(|t| {
            assert_eq!(t.children(203).len(), TABLE_ROWS);
            assert_eq!(row_text(t, t.children(203)[249]), "Invoice 1250");
            assert_eq!(t.children(209).len(), 5);
            assert_eq!(t.children(206).len(), 3);
        });
        assert_eq!(m.platform.windows().len(), 4);
        assert!(m.log.lines().is_empty(), "loading logs nothing");
    }

    #[test]
    fn insertion_replaces_the_selected_range() {
        let m = fixture(&models_dir()).unwrap();
        m.ax.inner.with_tree(|t| {
            t.set(102, "AXValue", json!("Ada Byron"));
            t.set(102, "AXSelectedTextRange", json!([4, 5]));
            insert_selected(t, 102, "Lovelace");
            assert_eq!(t.get(102, "AXValue"), Some(&json!("Ada Lovelace")));
            assert_eq!(t.get(102, "AXSelectedTextRange"), Some(&json!([12, 0])));
        });
    }

    #[test]
    fn the_poller_logs_changes_like_the_fixture() {
        let m = fixture(&models_dir()).unwrap();
        m.ax.inner
            .with_tree(|t| t.set(102, "AXValue", json!("Ada")));
        m.poll();
        m.poll();
        let l = m.log.lines();
        assert_eq!(l.len(), 1);
        assert_eq!(l[0]["event"], "value");
        assert_eq!(l[0]["control"], "form.name");
        assert_eq!(l[0]["value"], "Ada");
        assert_eq!(l[0]["seq"], 1);
    }

    #[test]
    fn a_late_element_appears_on_the_clock() {
        let m = fixture(&models_dir()).unwrap();
        m.ax.perform(&FakeEl(402), "AXPress").unwrap();
        let app = m.ax.app_element(PID);
        m.ax.attr(&app, "AXRole").unwrap();
        m.ax.inner.with_tree(|t| assert!(!t.contains(4100)));
        m.clock.advance(LATE);
        m.ax.attr(&app, "AXRole").unwrap();
        m.ax.inner.with_tree(|t| assert!(t.contains(4100)));
        let events: Vec<String> = m
            .log
            .lines()
            .iter()
            .map(|l| l["event"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(events, ["action", "appear"]);
    }

    #[test]
    fn the_slow_button_times_out_after_logging() {
        let m = fixture(&models_dir()).unwrap();
        assert_eq!(
            m.ax.perform(&FakeEl(406), "AXPress"),
            Err(AxErr::CannotComplete)
        );
        assert_eq!(m.log.lines()[0]["event"], "slow_start");
    }
}
