//! Fakes for testing without any permission (DESIGN 19.5, 19.8): [`FakeAx`]
//! answers from snapshots, records every call, applies scripted effects
//! through hooks, and injects errors and delays measured on a [`FakeClock`];
//! [`FakePlatform`] holds running apps, the frontmost app and CG windows.
//!
//! FakeAx also delivers AX notifications (M2): `subscribe` hands out a
//! [`Subscription`], and every change made through `set_attr`, a perform or
//! set hook, or [`FakeAx::emit`] sends its events synchronously, before the
//! call returns. Set `FM_FAKE_AX_OBSERVABLE=0` in the environment to make
//! every new FakeAx start unobservable (the engine's polling fallback), the
//! same as calling `set_observable(false)`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::capture::{CaptureErr, CaptureOpts, Display, Encoding, Image};
use crate::global::GlobalEvent;
use crate::input::KeyEvent;
use crate::mouse::MouseEvent;
use crate::names::{attr, notification, role};
use crate::observe::{AxEvent, EventTx, Subscription, queue};
use crate::snapshot::{SnapNode, Snapshot, SnapshotApp, json_to_value, value_to_json};
use crate::{
    ActivationPolicy, AxBackend, AxErr, AxValue, CgWindow, Clock, OpenSpec, Pid, Platform, Rect,
    RunningApp, SecureInput,
};

/// A fake element: the node id from the snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FakeEl(pub u64);

/// Ids at or above this belong to apps that have no snapshot.
const NO_APP_BASE: u64 = u64::MAX - (i32::MAX as u64) - 1;

#[derive(Debug, Clone)]
struct Node {
    pid: Pid,
    role: String,
    attrs: BTreeMap<String, Value>,
    actions: Vec<String>,
    settable: Vec<String>,
    children: Vec<u64>,
    parent: Option<u64>,
}

/// The fake's element tree, handed to hooks so they can change the UI.
#[derive(Debug, Default)]
pub struct FakeTree {
    nodes: HashMap<u64, Node>,
    roots: BTreeMap<Pid, u64>,
    next_id: u64,
}

impl FakeTree {
    fn insert(&mut self, pid: Pid, parent: Option<u64>, n: SnapNode) -> Result<u64, String> {
        if self.nodes.contains_key(&n.id) {
            return Err(format!("node id {} is used twice", n.id));
        }
        let id = n.id;
        self.next_id = self.next_id.max(id + 1);
        let mut kids = Vec::with_capacity(n.children.len());
        self.nodes.insert(
            id,
            Node {
                pid,
                role: n.role,
                attrs: n.attrs,
                actions: n.actions,
                settable: n.settable,
                children: Vec::new(),
                parent,
            },
        );
        for c in n.children {
            kids.push(self.insert(pid, Some(id), c)?);
        }
        self.nodes.get_mut(&id).expect("just inserted").children = kids;
        Ok(id)
    }

    fn node(&self, id: u64) -> Result<&Node, AxErr> {
        self.nodes.get(&id).ok_or(AxErr::InvalidElement)
    }

    /// Makes `id` read as hosted by process `pid` (`pid_of`), as a remote
    /// or ViewBridge view inside another app's window does.
    pub fn set_pid(&mut self, id: u64, pid: Pid) {
        if let Some(n) = self.nodes.get_mut(&id) {
            n.pid = pid;
        }
    }

    /// True while the element exists.
    pub fn contains(&self, id: u64) -> bool {
        self.nodes.contains_key(&id)
    }

    /// Gives `id` keyboard focus the way AppKit does: its app's
    /// AXFocusedUIElement becomes `id`, the element that had focus reads
    /// AXFocused false and `id` reads AXFocused true.
    pub fn focus(&mut self, id: u64) {
        let Some(app) = self
            .nodes
            .get(&id)
            .and_then(|n| self.roots.get(&n.pid).copied())
        else {
            return;
        };
        if let Some(Value::Object(o)) = self.get(app, attr::AXFocusedUIElement)
            && let Some(old) = o.get("el").and_then(Value::as_u64)
            && old != id
            && self.get(old, attr::AXFocused).is_some()
        {
            self.set(old, attr::AXFocused, Value::Bool(false));
        }
        self.set(
            app,
            attr::AXFocusedUIElement,
            serde_json::json!({ "el": id }),
        );
        self.set(id, attr::AXFocused, Value::Bool(true));
    }

    /// Makes `attr` settable on `id` (or not).
    pub fn set_settable(&mut self, id: u64, attr: &str, on: bool) {
        if let Some(n) = self.nodes.get_mut(&id) {
            n.settable.retain(|s| s != attr);
            if on {
                n.settable.push(attr.to_string());
            }
        }
    }

    /// The root (application element) of an app.
    pub fn root(&self, pid: Pid) -> Option<u64> {
        self.roots.get(&pid).copied()
    }

    pub fn role(&self, id: u64) -> Option<&str> {
        self.nodes.get(&id).map(|n| n.role.as_str())
    }

    /// A stored attribute in snapshot form.
    pub fn get(&self, id: u64, name: &str) -> Option<&Value> {
        self.nodes.get(&id).and_then(|n| n.attrs.get(name))
    }

    /// Sets an attribute in snapshot form (no hook runs).
    pub fn set(&mut self, id: u64, name: &str, v: Value) {
        if let Some(n) = self.nodes.get_mut(&id) {
            n.attrs.insert(name.to_string(), v);
        }
    }

    pub fn children(&self, id: u64) -> Vec<u64> {
        self.nodes
            .get(&id)
            .map(|n| n.children.clone())
            .unwrap_or_default()
    }

    pub fn parent(&self, id: u64) -> Option<u64> {
        self.nodes.get(&id).and_then(|n| n.parent)
    }

    /// Removes an element and its subtree (a sheet closing, a row deleted).
    pub fn remove(&mut self, id: u64) {
        let Some(n) = self.nodes.remove(&id) else {
            return;
        };
        if let Some(p) = n.parent
            && let Some(pn) = self.nodes.get_mut(&p)
        {
            pn.children.retain(|c| *c != id);
        }
        for c in n.children {
            self.remove_subtree(c);
        }
        self.roots.retain(|_, r| *r != id);
    }

    fn remove_subtree(&mut self, id: u64) {
        if let Some(n) = self.nodes.remove(&id) {
            for c in n.children {
                self.remove_subtree(c);
            }
        }
    }

    /// Adds a subtree under `parent` (a sheet opening, a new window). The ids
    /// in `node` must be unused. Returns the new subtree's root id.
    pub fn add_child(&mut self, parent: u64, node: SnapNode) -> Result<u64, String> {
        let pid = self
            .nodes
            .get(&parent)
            .map(|n| n.pid)
            .ok_or_else(|| format!("no node {parent}"))?;
        let id = self.insert(pid, Some(parent), node)?;
        self.nodes
            .get_mut(&parent)
            .expect("checked")
            .children
            .push(id);
        Ok(id)
    }

    /// Recreates an element and its subtree with new ids and the same content,
    /// in the same place, the way apps rebuild list rows. References to the
    /// old ids elsewhere in the tree follow. Returns the new id of `id`.
    pub fn recreate(&mut self, id: u64) -> Result<u64, String> {
        let mut order = Vec::new();
        self.collect(id, &mut order);
        if order.is_empty() {
            return Err(format!("no node {id}"));
        }
        let map: HashMap<u64, u64> = order
            .iter()
            .enumerate()
            .map(|(i, old)| (*old, self.next_id + i as u64))
            .collect();
        self.next_id += order.len() as u64;
        for old in &order {
            let mut n = self.nodes.remove(old).expect("collected");
            n.children = n.children.iter().map(|c| map[c]).collect();
            if let Some(p) = n.parent {
                n.parent = Some(*map.get(&p).unwrap_or(&p));
            }
            self.nodes.insert(map[old], n);
        }
        let new_id = map[&id];
        if let Some(p) = self.nodes[&new_id].parent
            && let Some(pn) = self.nodes.get_mut(&p)
        {
            for c in pn.children.iter_mut() {
                if *c == id {
                    *c = new_id;
                }
            }
        }
        for r in self.roots.values_mut() {
            if *r == id {
                *r = new_id;
            }
        }
        for n in self.nodes.values_mut() {
            for v in n.attrs.values_mut() {
                remap_refs(v, &map);
            }
        }
        Ok(new_id)
    }

    fn collect(&self, id: u64, out: &mut Vec<u64>) {
        if let Some(n) = self.nodes.get(&id) {
            out.push(id);
            for c in &n.children {
                self.collect(*c, out);
            }
        }
    }

    /// The first element (depth first from every root) whose AXTitle,
    /// AXDescription or AXValue equals `text`.
    pub fn find_by_text(&self, text: &str) -> Option<u64> {
        let mut stack: Vec<u64> = self.roots.values().rev().copied().collect();
        while let Some(id) = stack.pop() {
            let n = &self.nodes[&id];
            let hit = [attr::AXTitle, attr::AXDescription, attr::AXValue]
                .iter()
                .any(|a| n.attrs.get(*a).and_then(Value::as_str) == Some(text));
            if hit {
                return Some(id);
            }
            stack.extend(n.children.iter().rev());
        }
        None
    }
}

fn remap_refs(v: &mut Value, map: &HashMap<u64, u64>) {
    match v {
        Value::Object(o) if o.len() == 1 && o.contains_key("el") => {
            if let Some(old) = o["el"].as_u64()
                && let Some(new) = map.get(&old)
            {
                o.insert("el".into(), Value::from(*new));
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| remap_refs(x, map)),
        _ => {}
    }
}

/// Which trait method a recorded call or an injected fault refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FakeOp {
    Attr,
    Attrs,
    AttrNames,
    ActionNames,
    Settable,
    Set,
    Perform,
    ElementAt,
    ParamAttr,
    PidOf,
}

/// One recorded call.
#[derive(Debug, Clone, PartialEq)]
pub struct FakeCall {
    pub op: FakeOp,
    pub el: u64,
    /// Attribute or action name(s), comma-separated for `attrs`.
    pub name: Option<String>,
    /// The value written by `set_attr`.
    pub value: Option<AxValue<FakeEl>>,
}

/// What an injected fault does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FaultEffect {
    /// The call fails with this error (the message still counts as sent).
    Error(AxErr),
    /// The call takes this long on the FakeClock. If the app's messaging
    /// timeout is shorter, the clock advances by the timeout instead and the
    /// call fails with `CannotComplete`, like a hung app.
    Delay(Duration),
}

#[derive(Debug, Clone)]
struct Fault {
    op: Option<FakeOp>,
    el: Option<u64>,
    name: Option<String>,
    effect: FaultEffect,
    remaining: Option<u32>,
}

type PerformHook = Box<dyn FnMut(&mut FakeTree) + Send>;
type SetHook = Box<dyn FnMut(&mut FakeTree, &AxValue<FakeEl>) + Send>;

/// One `subscribe` that has not been dropped yet.
struct FakeSub {
    pid: Pid,
    names: Vec<&'static str>,
    tx: EventTx<FakeEl>,
}

#[derive(Default)]
struct State {
    tree: FakeTree,
    apps: BTreeMap<Pid, SnapshotApp>,
    trusted: bool,
    calls: Vec<FakeCall>,
    perform_hooks: Vec<(u64, String, PerformHook)>,
    set_hooks: Vec<(u64, String, SetHook)>,
    faults: Vec<Fault>,
    timeout: Option<f32>,
    /// Window ids `window_id` answers, by element (empty: `Ok(None)`, as
    /// on the Mac).
    window_ids: HashMap<u64, u32>,
    /// Whether `subscribe` works (default true).
    observable: bool,
    /// What `subscribe` answers instead of subscribing, when set.
    subscribe_err: Option<AxErr>,
    /// How many times `subscribe` was called.
    subscribes: usize,
    subs: Vec<FakeSub>,
}

/// The notification a change of `name` sends, if any.
fn attr_notification(name: &str) -> Option<&'static str> {
    Some(match name {
        attr::AXValue => notification::AXValueChanged,
        attr::AXTitle => notification::AXTitleChanged,
        attr::AXFocused => notification::AXFocusedUIElementChanged,
        attr::AXSelectedRows | attr::AXSelected => notification::AXSelectedRowsChanged,
        _ => return None,
    })
}

impl State {
    /// Sends a notification to every live subscription for `pid` that asked
    /// for it, forgetting subscriptions that were dropped.
    fn notify(&mut self, pid: Pid, el: Option<u64>, name: &'static str) {
        self.subs.retain(|s| {
            if s.pid != pid || !s.names.contains(&name) {
                return true;
            }
            s.tx.send(AxEvent {
                pid,
                element: el.map(FakeEl),
                notification: name,
            })
        });
    }

    /// The tree as it is now, for [`State::notify_changes`] (None when
    /// nobody listens, so hooks cost nothing extra).
    fn before_hooks(&self) -> Option<HashMap<u64, Node>> {
        (!self.subs.is_empty()).then(|| self.tree.nodes.clone())
    }

    /// The notifications for what hooks changed since `before`: elements
    /// destroyed and created (subtree roots only), windows and sheets
    /// created, watched attributes changed, and one AXLayoutChanged on the
    /// app when the structure changed.
    fn notify_changes(&mut self, before: Option<HashMap<u64, Node>>) {
        let Some(before) = before else { return };
        let mut out: Vec<(Pid, u64, &'static str)> = Vec::new();
        let mut layout: Vec<Pid> = Vec::new();
        let removed: HashSet<u64> = before
            .keys()
            .filter(|id| !self.tree.nodes.contains_key(id))
            .copied()
            .collect();
        let mut gone: Vec<u64> = removed
            .iter()
            .filter(|id| before[*id].parent.is_none_or(|p| !removed.contains(&p)))
            .copied()
            .collect();
        gone.sort_unstable();
        for id in gone {
            let pid = before[&id].pid;
            out.push((pid, id, notification::AXUIElementDestroyed));
            layout.push(pid);
        }
        let added: HashSet<u64> = self
            .tree
            .nodes
            .keys()
            .filter(|id| !before.contains_key(id))
            .copied()
            .collect();
        let mut new: Vec<u64> = added
            .iter()
            .filter(|id| {
                self.tree.nodes[*id]
                    .parent
                    .is_none_or(|p| !added.contains(&p))
            })
            .copied()
            .collect();
        new.sort_unstable();
        for id in new {
            let n = &self.tree.nodes[&id];
            out.push((n.pid, id, notification::AXCreated));
            match n.role.as_str() {
                role::AXWindow => out.push((n.pid, id, notification::AXWindowCreated)),
                role::AXSheet => out.push((n.pid, id, notification::AXSheetCreated)),
                _ => {}
            }
            layout.push(n.pid);
        }
        let mut kept: Vec<u64> = before
            .keys()
            .filter(|id| self.tree.nodes.contains_key(id))
            .copied()
            .collect();
        kept.sort_unstable();
        for id in kept {
            let (old, now) = (&before[&id], &self.tree.nodes[&id]);
            for a in [
                attr::AXValue,
                attr::AXTitle,
                attr::AXFocused,
                attr::AXSelectedRows,
                attr::AXSelected,
            ] {
                if old.attrs.get(a) != now.attrs.get(a)
                    && let Some(name) = attr_notification(a)
                {
                    out.push((now.pid, id, name));
                }
            }
        }
        layout.sort_unstable();
        layout.dedup();
        for (pid, id, name) in out {
            self.notify(pid, Some(id), name);
        }
        for pid in layout {
            let root = self.tree.root(pid);
            self.notify(pid, root, notification::AXLayoutChanged);
        }
    }
}

/// A scripted AX backend.
pub struct FakeAx {
    state: Mutex<State>,
    clock: Arc<FakeClock>,
}

impl Default for FakeAx {
    fn default() -> Self {
        FakeAx::new()
    }
}

impl std::fmt::Debug for FakeAx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = self.lock();
        f.debug_struct("FakeAx")
            .field("apps", &s.apps.keys().collect::<Vec<_>>())
            .field("nodes", &s.tree.nodes.len())
            .field("calls", &s.calls.len())
            .finish()
    }
}

impl FakeAx {
    /// An empty, trusted fake with its own clock.
    pub fn new() -> FakeAx {
        FakeAx::with_clock(Arc::new(FakeClock::new()))
    }

    /// An empty, trusted fake whose delays advance `clock`.
    pub fn with_clock(clock: Arc<FakeClock>) -> FakeAx {
        FakeAx {
            state: Mutex::new(State {
                trusted: true,
                observable: std::env::var_os("FM_FAKE_AX_OBSERVABLE").is_none_or(|v| v != "0"),
                ..State::default()
            }),
            clock,
        }
    }

    /// A fake loaded with one snapshot.
    pub fn from_snapshot(s: Snapshot) -> Result<FakeAx, String> {
        let f = FakeAx::new();
        f.load(s)?;
        Ok(f)
    }

    /// Adds an app from a snapshot. Node ids must be unique across loaded apps.
    pub fn load(&self, s: Snapshot) -> Result<(), String> {
        let mut st = self.lock();
        if st.apps.contains_key(&s.app.pid) {
            return Err(format!("pid {} is already loaded", s.app.pid));
        }
        let pid = s.app.pid;
        let root = st.tree.insert(pid, None, s.root)?;
        st.tree.roots.insert(pid, root);
        st.apps.insert(pid, s.app);
        Ok(())
    }

    /// Adds an app from snapshot JSON.
    pub fn load_json(&self, json: &str) -> Result<(), String> {
        self.load(Snapshot::from_json(json)?)
    }

    /// The clock delays advance.
    pub fn clock(&self) -> Arc<FakeClock> {
        self.clock.clone()
    }

    /// What `trusted()` answers (default true).
    pub fn set_trusted(&self, trusted: bool) {
        self.lock().trusted = trusted;
    }

    /// Runs `f` on the tree whenever `action` is performed on element `id`.
    pub fn on_perform(&self, id: u64, action: &str, f: impl FnMut(&mut FakeTree) + Send + 'static) {
        self.lock()
            .perform_hooks
            .push((id, action.to_string(), Box::new(f)));
    }

    /// Runs `f` instead of storing the value whenever `attr` is set on `id`
    /// (a hook that does nothing makes a field ignore writes).
    pub fn on_set(
        &self,
        id: u64,
        attr: &str,
        f: impl FnMut(&mut FakeTree, &AxValue<FakeEl>) + Send + 'static,
    ) {
        self.lock()
            .set_hooks
            .push((id, attr.to_string(), Box::new(f)));
    }

    /// Injects a fault. `op`, `el` and `name` narrow which calls it hits
    /// (`None` matches any); `times` limits how often (`None`: always).
    pub fn inject(
        &self,
        op: Option<FakeOp>,
        el: Option<u64>,
        name: Option<&str>,
        effect: FaultEffect,
        times: Option<u32>,
    ) {
        self.lock().faults.push(Fault {
            op,
            el,
            name: name.map(String::from),
            effect,
            remaining: times,
        });
    }

    /// Every following `op` on `el` fails with `err`.
    pub fn fail(&self, op: FakeOp, el: u64, err: AxErr) {
        self.inject(Some(op), Some(el), None, FaultEffect::Error(err), None);
    }

    /// Every following `op` on `el` takes `d` on the clock.
    pub fn delay(&self, op: FakeOp, el: u64, d: Duration) {
        self.inject(Some(op), Some(el), None, FaultEffect::Delay(d), None);
    }

    /// Removes every injected fault.
    pub fn clear_faults(&self) {
        self.lock().faults.clear();
    }

    /// Whether `subscribe` works (default true; off makes it answer
    /// `NotImplemented`, like an app without notifications).
    pub fn set_observable(&self, on: bool) {
        self.lock().observable = on;
    }

    /// Makes `subscribe` answer `err` (None: work again), for errors other
    /// than `NotImplemented` (which [`FakeAx::set_observable`] gives).
    pub fn fail_subscribe(&self, err: Option<AxErr>) {
        self.lock().subscribe_err = err;
    }

    /// How many times `subscribe` has been called.
    pub fn subscribes(&self) -> usize {
        self.lock().subscribes
    }

    /// Sends `notification` about element `id` to the subscriptions for
    /// its app, as if the app had posted it. Nothing is sent for an element
    /// that does not exist (its app is unknown).
    pub fn emit(&self, id: u64, notification: &'static str) {
        let mut st = self.lock();
        if let Some(pid) = st.tree.nodes.get(&id).map(|n| n.pid) {
            st.notify(pid, Some(id), notification);
        }
    }

    /// Makes `window_id` answer `id` for element `el`, as a backend that
    /// knows its windows' ids (Linux) would. Without it the fake answers
    /// `Ok(None)`, like the Mac.
    pub fn set_window_id(&self, el: u64, id: u32) {
        self.lock().window_ids.insert(el, id);
    }

    /// Changes the tree directly (no notification is sent).
    pub fn with_tree<R>(&self, f: impl FnOnce(&mut FakeTree) -> R) -> R {
        f(&mut self.lock().tree)
    }

    /// Every recorded call, oldest first.
    pub fn calls(&self) -> Vec<FakeCall> {
        self.lock().calls.clone()
    }

    /// Recorded `perform` calls as (element, action).
    pub fn performs(&self) -> Vec<(u64, String)> {
        self.lock()
            .calls
            .iter()
            .filter(|c| c.op == FakeOp::Perform)
            .map(|c| (c.el, c.name.clone().unwrap_or_default()))
            .collect()
    }

    /// Recorded `set_attr` calls as (element, attribute, value).
    pub fn sets(&self) -> Vec<(u64, String, AxValue<FakeEl>)> {
        self.lock()
            .calls
            .iter()
            .filter(|c| c.op == FakeOp::Set)
            .map(|c| {
                (
                    c.el,
                    c.name.clone().unwrap_or_default(),
                    c.value.clone().expect("set calls carry a value"),
                )
            })
            .collect()
    }

    pub fn clear_calls(&self) {
        self.lock().calls.clear();
    }

    /// The process-wide messaging timeout, if one was set.
    pub fn timeout(&self) -> Option<f32> {
        self.lock().timeout
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Records the call and applies faults. Returns the guard for the rest of the work.
    fn enter(
        &self,
        op: FakeOp,
        el: &FakeEl,
        name: Option<&str>,
        value: Option<&AxValue<FakeEl>>,
    ) -> Result<MutexGuard<'_, State>, AxErr> {
        let mut st = self.lock();
        st.calls.push(FakeCall {
            op,
            el: el.0,
            name: name.map(String::from),
            value: value.cloned(),
        });
        if el.0 >= NO_APP_BASE {
            return Err(AxErr::InvalidElement);
        }
        st.tree.node(el.0)?;
        let mut error = None;
        let mut delay = Duration::ZERO;
        for f in st.faults.iter_mut() {
            let hit = f.op.is_none_or(|o| o == op)
                && f.el.is_none_or(|e| e == el.0)
                && f.name.as_deref().is_none_or(|n| Some(n) == name)
                && f.remaining != Some(0);
            if !hit {
                continue;
            }
            if let Some(r) = f.remaining.as_mut() {
                *r -= 1;
            }
            match f.effect {
                FaultEffect::Error(e) => {
                    error.get_or_insert(e);
                }
                FaultEffect::Delay(d) => delay += d,
            }
        }
        if !delay.is_zero() {
            let timeout = st.timeout.map(Duration::from_secs_f32);
            if let Some(t) = timeout
                && delay > t
            {
                self.clock.advance(t);
                return Err(AxErr::CannotComplete);
            }
            self.clock.advance(delay);
        }
        if let Some(e) = error {
            return Err(e);
        }
        Ok(st)
    }

    /// The first node with `role` under `id` (not `id` itself), depth first.
    fn first_with_role(st: &State, id: u64, role: &str) -> Option<u64> {
        let n = st.tree.node(id).ok()?;
        n.children.iter().copied().find_map(|c| {
            if st.tree.role(c) == Some(role) {
                Some(c)
            } else {
                Self::first_with_role(st, c, role)
            }
        })
    }

    fn read(st: &State, id: u64, name: &str) -> Result<Option<AxValue<FakeEl>>, AxErr> {
        let n = st.tree.node(id)?;
        let els = |ids: Vec<u64>| {
            AxValue::List(ids.into_iter().map(|i| AxValue::El(FakeEl(i))).collect())
        };
        let kids_with = |r: &str| -> Vec<u64> {
            n.children
                .iter()
                .copied()
                .filter(|c| st.tree.role(*c) == Some(r))
                .collect()
        };
        match name {
            attr::AXRole => return Ok(Some(AxValue::Str(n.role.clone()))),
            attr::AXChildren => return Ok(Some(els(n.children.clone()))),
            attr::AXParent => {
                return match n.parent {
                    Some(p) => Ok(Some(AxValue::El(FakeEl(p)))),
                    None => Err(AxErr::AttributeUnsupported),
                };
            }
            _ => {}
        }
        if let Some(v) = n.attrs.get(name) {
            return Ok(json_to_value(name, v, &|i| FakeEl(i)));
        }
        if n.role == role::AXApplication {
            if name == attr::AXWindows {
                return Ok(Some(els(kids_with(role::AXWindow))));
            }
            if name == attr::AXMenuBar {
                // The app's own menu bar first (the Mac); else the first menu
                // bar under one of its windows, where Linux recordings put it
                // (LibreOffice's menu bar sits inside the frame).
                let own = kids_with(role::AXMenuBar).first().copied();
                let in_window = || {
                    kids_with(role::AXWindow)
                        .into_iter()
                        .find_map(|w| Self::first_with_role(st, w, role::AXMenuBar))
                };
                return Ok(own.or_else(in_window).map(|i| AxValue::El(FakeEl(i))));
            }
        }
        Err(AxErr::AttributeUnsupported)
    }
}

impl AxBackend for FakeAx {
    type El = FakeEl;

    fn trusted(&self) -> bool {
        self.lock().trusted
    }

    fn app_element(&self, pid: Pid) -> FakeEl {
        match self.lock().tree.root(pid) {
            Some(id) => FakeEl(id),
            None => FakeEl(NO_APP_BASE + pid.max(0) as u64),
        }
    }

    fn pid_of(&self, el: &FakeEl) -> Result<Pid, AxErr> {
        let st = self.enter(FakeOp::PidOf, el, None, None)?;
        Ok(st.tree.node(el.0)?.pid)
    }

    fn attrs(
        &self,
        el: &FakeEl,
        names: &[&'static str],
    ) -> Result<Vec<Option<AxValue<FakeEl>>>, AxErr> {
        let joined = names.join(",");
        let st = self.enter(FakeOp::Attrs, el, Some(&joined), None)?;
        st.tree.node(el.0)?;
        Ok(names
            .iter()
            .map(|n| FakeAx::read(&st, el.0, n).ok().flatten())
            .collect())
    }

    fn attr(&self, el: &FakeEl, name: &'static str) -> Result<Option<AxValue<FakeEl>>, AxErr> {
        let st = self.enter(FakeOp::Attr, el, Some(name), None)?;
        FakeAx::read(&st, el.0, name)
    }

    fn attr_names(&self, el: &FakeEl) -> Result<Vec<String>, AxErr> {
        let st = self.enter(FakeOp::AttrNames, el, None, None)?;
        let n = st.tree.node(el.0)?;
        let mut out = vec![attr::AXRole.to_string(), attr::AXChildren.to_string()];
        if n.parent.is_some() {
            out.push(attr::AXParent.to_string());
        }
        if n.role == role::AXApplication {
            out.push(attr::AXWindows.to_string());
            out.push(attr::AXMenuBar.to_string());
        }
        for k in n.attrs.keys() {
            if !out.contains(k) {
                out.push(k.clone());
            }
        }
        Ok(out)
    }

    fn action_names(&self, el: &FakeEl) -> Result<Vec<String>, AxErr> {
        let st = self.enter(FakeOp::ActionNames, el, None, None)?;
        Ok(st.tree.node(el.0)?.actions.clone())
    }

    fn settable(&self, el: &FakeEl, name: &'static str) -> Result<bool, AxErr> {
        let st = self.enter(FakeOp::Settable, el, Some(name), None)?;
        Ok(st.tree.node(el.0)?.settable.iter().any(|s| s == name))
    }

    fn set_attr(&self, el: &FakeEl, name: &'static str, v: AxValue<FakeEl>) -> Result<(), AxErr> {
        let mut st = self.enter(FakeOp::Set, el, Some(name), Some(&v))?;
        let settable = st.tree.node(el.0)?.settable.iter().any(|s| s == name);
        let hooked = st
            .set_hooks
            .iter()
            .any(|(id, a, _)| *id == el.0 && a == name);
        if hooked {
            let before = st.before_hooks();
            let State {
                tree, set_hooks, ..
            } = &mut *st;
            for (id, a, f) in set_hooks.iter_mut() {
                if *id == el.0 && a == name {
                    f(tree, &v);
                }
            }
            st.notify_changes(before);
            return Ok(());
        }
        if !settable {
            return Err(AxErr::AttributeUnsupported);
        }
        if name == attr::AXFocused && matches!(v, AxValue::Bool(true)) {
            st.tree.focus(el.0);
            let pid = st.tree.node(el.0)?.pid;
            st.notify(pid, Some(el.0), notification::AXFocusedUIElementChanged);
            return Ok(());
        }
        let json = value_to_json(name, &v, &|e: &FakeEl| e.0);
        st.tree.set(el.0, name, json);
        if let Some(n) = attr_notification(name) {
            let pid = st.tree.node(el.0)?.pid;
            st.notify(pid, Some(el.0), n);
        }
        Ok(())
    }

    fn perform(&self, el: &FakeEl, action: &'static str) -> Result<(), AxErr> {
        let mut st = self.enter(FakeOp::Perform, el, Some(action), None)?;
        if !st.tree.node(el.0)?.actions.iter().any(|a| a == action) {
            return Err(AxErr::ActionUnsupported);
        }
        let before = st.before_hooks();
        let State {
            tree,
            perform_hooks,
            ..
        } = &mut *st;
        for (id, a, f) in perform_hooks.iter_mut() {
            if *id == el.0 && a == action {
                f(tree);
            }
        }
        st.notify_changes(before);
        Ok(())
    }

    fn element_at(&self, app: &FakeEl, x: f64, y: f64) -> Result<Option<FakeEl>, AxErr> {
        let st = self.enter(FakeOp::ElementAt, app, None, None)?;
        fn hit(t: &FakeTree, id: u64, x: f64, y: f64) -> Option<u64> {
            let n = t.nodes.get(&id)?;
            for c in n.children.iter().rev() {
                if let Some(h) = hit(t, *c, x, y) {
                    return Some(h);
                }
            }
            let frame: Option<Rect> =
                n.attrs.get(attr::AXFrame).and_then(|v| {
                    match json_to_value(attr::AXFrame, v, &|i| FakeEl(i)) {
                        Some(AxValue::Rect(r)) => Some(r),
                        _ => None,
                    }
                });
            frame.filter(|r| r.contains(x, y)).map(|_| id)
        }
        Ok(hit(&st.tree, app.0, x, y).map(FakeEl))
    }

    fn param_attr(
        &self,
        el: &FakeEl,
        name: &'static str,
        p: AxValue<FakeEl>,
    ) -> Result<Option<AxValue<FakeEl>>, AxErr> {
        let st = self.enter(FakeOp::ParamAttr, el, Some(name), Some(&p))?;
        if name != crate::names::param::AXStringForRange {
            return Err(AxErr::AttributeUnsupported);
        }
        let AxValue::Range(loc, len) = p else {
            return Err(AxErr::IllegalArgument);
        };
        let text = match FakeAx::read(&st, el.0, attr::AXValue)? {
            Some(AxValue::Str(s)) => s,
            _ => return Err(AxErr::NoValue),
        };
        if loc < 0 || len < 0 {
            return Err(AxErr::IllegalArgument);
        }
        // AX ranges count UTF-16 units, as NSString does.
        let units: Vec<u16> = text.encode_utf16().collect();
        let from = (loc as usize).min(units.len());
        let to = from.saturating_add(len as usize).min(units.len());
        Ok(Some(AxValue::Str(String::from_utf16_lossy(
            &units[from..to],
        ))))
    }

    fn set_timeout(&self, seconds: f32) {
        self.lock().timeout = Some(seconds);
    }

    fn window_id(&self, window: &FakeEl) -> Result<Option<u32>, AxErr> {
        let st = self.lock();
        st.tree.node(window.0)?;
        Ok(st.window_ids.get(&window.0).copied())
    }

    fn subscribe(
        &self,
        pid: Pid,
        notifications: &[&'static str],
    ) -> Result<Subscription<FakeEl>, AxErr> {
        let mut st = self.lock();
        st.subscribes += 1;
        if let Some(e) = st.subscribe_err {
            return Err(e);
        }
        if !st.observable || st.tree.root(pid).is_none() {
            return Err(AxErr::NotImplemented);
        }
        let (tx, rx) = queue();
        st.subs.push(FakeSub {
            pid,
            names: notifications.to_vec(),
            tx,
        });
        // Dropping the subscription drops the receiver; the next event for
        // it fails to send and the entry is forgotten (State::notify).
        Ok(Subscription::new(rx, Box::new(())))
    }
}

/// A clock that only moves when told to (or when a fake "sleeps").
#[derive(Debug)]
pub struct FakeClock {
    base: Instant,
    offset: Mutex<Duration>,
}

impl Default for FakeClock {
    fn default() -> Self {
        FakeClock::new()
    }
}

impl FakeClock {
    pub fn new() -> FakeClock {
        FakeClock {
            base: Instant::now(),
            offset: Mutex::new(Duration::ZERO),
        }
    }

    pub fn advance(&self, d: Duration) {
        *self.offset.lock().unwrap_or_else(|p| p.into_inner()) += d;
    }

    /// Time advanced since creation.
    pub fn elapsed(&self) -> Duration {
        *self.offset.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Instant {
        self.base + self.elapsed()
    }

    fn sleep(&self, d: Duration) {
        self.advance(d);
    }
}

impl Clock for Arc<FakeClock> {
    fn now(&self) -> Instant {
        self.as_ref().now()
    }

    fn sleep(&self, d: Duration) {
        self.as_ref().sleep(d)
    }
}

#[derive(Debug, Default)]
struct PlatformState {
    apps: Vec<RunningApp>,
    frontmost: Option<Pid>,
    windows: Vec<CgWindow>,
    opened: Vec<OpenSpec>,
    open_result: Option<Result<Pid, String>>,
    /// App bundles on "disk": path to bundle identifier.
    bundles: Vec<(String, String)>,
    /// What `settings_language` answers.
    settings_language: Option<String>,
    /// `can_post_keys` answers the opposite (default: posting is there).
    no_key_posting: bool,
    /// Every `post_keys` call, oldest first.
    posted: Vec<(Pid, Vec<KeyEvent>)>,
    /// What `post_keys` returns (default: an error, like the trait's default).
    post_result: Option<Result<(), String>>,
    /// Runs on every successful post (the app reacting to the keys).
    post_hook: Option<PostHook>,
    /// What `since_user_input` returns (default: `None`, cannot tell).
    since_input: Option<Duration>,
    /// The last real input happened at this time on this clock:
    /// `since_user_input` then answers the time since (it grows as the
    /// clock moves). Wins over `since_input`.
    input_at: Option<(Arc<FakeClock>, Instant)>,
    /// Every `activate` request, oldest first.
    activated: Vec<Pid>,
    /// What `activate` returns (default: an error, like the trait's default).
    activate_result: Option<Result<(), String>>,
    /// Runs after every successful activation (the app validating its menus).
    activate_hook: Option<ActivateHook>,
    /// What `secure_input` returns (default: off).
    secure: SecureInput,
    /// A successful `open_app` makes the app frontmost (an app that
    /// activates itself on launch).
    open_activates: bool,
    /// `activate` takes requests without bringing the app forward (the
    /// system honours them late, or never).
    activate_defers: bool,
    /// Every `hide` request, oldest first.
    hidden_asks: Vec<Pid>,
    /// Every `terminate` request, oldest first.
    terminated: Vec<Pid>,
    /// `terminate` leaves the app running (it is asking the user, say
    /// whether to save); by default the app quits at once.
    terminate_stays: bool,
    /// What `terminate` returns (default: `Ok`).
    terminate_result: Option<Result<(), String>>,
    /// The screen is locked (`screen_locked` answers `Some(true)`).
    screen_locked: bool,
    /// `screen_locked` answers `None` (cannot tell).
    screen_lock_unknown: bool,
    /// What `screen_capture_allowed` answers (default false).
    capture_allowed: bool,
    /// `can_capture` answers false (default: it answers true).
    capture_missing: bool,
    displays: Vec<Display>,
    /// Scripted pictures by window id and by display id, scaled to the
    /// size asked for (a generated pattern when there is none).
    window_images: HashMap<u32, Image>,
    display_images: HashMap<u32, Image>,
    /// Every capture request, oldest first.
    captures: Vec<FakeCapture>,
    /// What the next captures answer instead of an image, when set.
    capture_err: Option<CaptureErr>,
    /// Every `encode` request, oldest first.
    encodes: Vec<Encoding>,
    /// `can_post_mouse` answers the opposite (default: posting is there).
    no_mouse_posting: bool,
    /// Every `post_mouse` call, oldest first.
    mouse_posted: Vec<(Pid, Vec<MouseEvent>)>,
    /// What `post_mouse` returns (default: an error, like the trait's).
    mouse_result: Option<Result<(), String>>,
    /// Runs on every successful mouse post (the app reacting).
    mouse_hook: Option<MouseHook>,
    /// `can_post_global` answers this (default false: no take-over).
    global_on: bool,
    /// Every `post_global` call, oldest first (failed ones too).
    global_posted: Vec<GlobalEvent>,
    /// `post_global` fails from this many posts on (counting from 0).
    global_fail_from: Option<usize>,
    /// Runs on every successful global post (the app or the user reacting).
    global_hook: Option<GlobalHook>,
    /// The real cursor (`cursor_position`); global mouse posts move it.
    cursor: Option<(f64, f64)>,
    /// Every `warp_cursor` request, oldest first.
    warps: Vec<(f64, f64)>,
}

/// One recorded capture request.
#[derive(Debug, Clone, PartialEq)]
pub enum FakeCapture {
    Window {
        id: u32,
        opts: CaptureOpts,
    },
    Display {
        id: u32,
        exclude_pids: Vec<Pid>,
        exclude_window_ids: Vec<u32>,
        opts: CaptureOpts,
    },
}

/// The bytes FakePlatform answers for a JPEG: a JPEG start and end marker
/// around a readable description, so tests can see what was asked.
pub fn fake_jpeg(img: &Image, quality: u8) -> Vec<u8> {
    let mut v = vec![0xFF, 0xD8, 0xFF, 0xE0];
    v.extend_from_slice(format!("FAKEJPEG q={quality} {}x{}", img.width, img.height).as_bytes());
    v.extend_from_slice(&[0xFF, 0xD9]);
    v
}

/// A picture for a capture with no scripted image: a gradient that differs
/// by `seed`, so two captures of different things never look the same.
fn pattern(w: u32, h: u32, seed: u32) -> Image {
    let mut img = Image::filled(w, h, [0, 0, 0, 255]);
    for y in 0..h {
        for x in 0..w {
            let r = ((x * 255) / w.max(1)) as u8;
            let g = ((y * 255) / h.max(1)) as u8;
            img.set_pixel(x as i64, y as i64, [r, g, (seed % 251) as u8, 255]);
        }
    }
    img
}

/// `src` (a picture of an area `full` points large) cut to `region` and
/// scaled to `w` x `h`.
fn picture(src: &Image, full: (f64, f64), region: Option<Rect>, w: u32, h: u32) -> Image {
    let cut = match region {
        Some(r) if full.0 > 0.0 && full.1 > 0.0 => {
            let sx = src.width as f64 / full.0;
            let sy = src.height as f64 / full.1;
            src.crop(
                (r.x.max(0.0) * sx) as u32,
                (r.y.max(0.0) * sy) as u32,
                (r.w * sx).round().max(1.0) as u32,
                (r.h * sy).round().max(1.0) as u32,
            )
        }
        _ => src.clone(),
    };
    cut.resized(w, h)
}

/// Running apps, the frontmost app and CG windows, set by the test.
#[derive(Debug, Default)]
pub struct FakePlatform {
    state: Mutex<PlatformState>,
}

impl FakePlatform {
    pub fn new() -> FakePlatform {
        FakePlatform::default()
    }

    fn lock(&self) -> MutexGuard<'_, PlatformState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Adds or replaces (by pid) a running app.
    pub fn add_app(&self, app: RunningApp) {
        let mut st = self.lock();
        st.apps.retain(|a| a.pid != app.pid);
        if app.frontmost {
            st.frontmost = Some(app.pid);
        }
        st.apps.push(app);
    }

    /// A regular app for a snapshot's app, started at `start_time`.
    pub fn app_for(snapshot: &SnapshotApp, start_time: u64) -> RunningApp {
        RunningApp {
            pid: snapshot.pid,
            start_time,
            bundle_id: snapshot.bundle_id.clone(),
            name: snapshot.name.clone(),
            path: None,
            frontmost: false,
            hidden: false,
            policy: ActivationPolicy::Regular,
        }
    }

    pub fn remove_app(&self, pid: Pid) {
        let mut st = self.lock();
        st.apps.retain(|a| a.pid != pid);
        if st.frontmost == Some(pid) {
            st.frontmost = None;
        }
    }

    pub fn set_frontmost(&self, pid: Option<Pid>) {
        self.lock().frontmost = pid;
    }

    pub fn set_windows(&self, windows: Vec<CgWindow>) {
        self.lock().windows = windows;
    }

    /// What `open_app` returns next (default: an error).
    pub fn set_open_result(&self, r: Result<Pid, String>) {
        self.lock().open_result = Some(r);
    }

    /// Every `open_app` request, oldest first.
    pub fn opened(&self) -> Vec<OpenSpec> {
        self.lock().opened.clone()
    }

    /// Whether `can_post_keys` answers true (default true: the fake records
    /// posts, as the Mac posts them). False plays a platform without
    /// pid-targeted key events (Linux).
    pub fn set_can_post_keys(&self, on: bool) {
        self.lock().no_key_posting = !on;
    }

    /// An app bundle at `path` with `bundle_id`, for `bundle_id_at`.
    pub fn add_bundle(&self, path: &str, bundle_id: &str) {
        let mut st = self.lock();
        st.bundles.retain(|(p, _)| p != path);
        st.bundles.push((path.to_string(), bundle_id.to_string()));
    }

    /// Every `post_keys` call as (pid, events), oldest first.
    pub fn posted(&self) -> Vec<(Pid, Vec<KeyEvent>)> {
        self.lock().posted.clone()
    }

    /// Runs `f` after every successful `post_keys`, outside the platform's
    /// lock, so it can change an `Arc<FakeAx>` tree the way the app would
    /// react to the keys. Makes posts succeed unless `set_post_result` says
    /// otherwise.
    pub fn on_post(&self, f: impl FnMut(Pid, &[KeyEvent]) + Send + 'static) {
        let mut st = self.lock();
        st.post_hook = Some(PostHook(Box::new(f)));
        st.post_result.get_or_insert(Ok(()));
    }

    /// What `post_keys` returns from now on (default: an error).
    pub fn set_post_result(&self, r: Result<(), String>) {
        self.lock().post_result = Some(r);
    }

    /// How long ago the user's last real input was (`None`: the platform
    /// cannot tell, the default).
    pub fn set_since_user_input(&self, d: Option<Duration>) {
        let mut st = self.lock();
        st.since_input = d;
        st.input_at = None;
    }

    /// The user gives real input now, on `clock`: `since_user_input`
    /// answers the time since, as the clock moves on.
    pub fn user_input_now(&self, clock: &Arc<FakeClock>) {
        self.lock().input_at = Some((clock.clone(), clock.now()));
    }

    /// Every `activate` request as a pid, oldest first.
    pub fn activated(&self) -> Vec<Pid> {
        self.lock().activated.clone()
    }

    /// What `activate` returns from now on (default: an error). An `Ok`
    /// makes the app frontmost.
    pub fn set_activate_result(&self, r: Result<(), String>) {
        self.lock().activate_result = Some(r);
    }

    /// Runs `f` with the new frontmost pid after every successful
    /// `activate`, outside the platform's lock, so it can change an
    /// `Arc<FakeAx>` tree the way an app revalidates its menus when it
    /// comes to the front. Makes activation succeed unless
    /// `set_activate_result` says otherwise.
    pub fn on_activate(&self, f: impl FnMut(Pid) + Send + 'static) {
        let mut st = self.lock();
        st.activate_hook = Some(ActivateHook(Box::new(f)));
        st.activate_result.get_or_insert(Ok(()));
    }

    /// From now on, a successful `open_app` brings the app to the front, as
    /// an app that activates itself on launch does.
    pub fn set_open_activates(&self, on: bool) {
        self.lock().open_activates = on;
    }

    /// From now on, a successful `activate` leaves the frontmost app as it
    /// is: the request was taken and lands late, if ever.
    pub fn set_activate_defers(&self, on: bool) {
        let mut st = self.lock();
        st.activate_defers = on;
        st.activate_result.get_or_insert(Ok(()));
    }

    /// What `settings_language` answers from now on (default: unknown).
    pub fn set_settings_language(&self, l: Option<&str>) {
        self.lock().settings_language = l.map(String::from);
    }

    /// What `secure_input` answers from now on (default: off).
    pub fn set_secure_input(&self, s: SecureInput) {
        self.lock().secure = s;
    }

    /// Every `hide` request as a pid, oldest first.
    pub fn hide_requests(&self) -> Vec<Pid> {
        self.lock().hidden_asks.clone()
    }

    /// Whether the app with `pid` is hidden now.
    pub fn is_hidden(&self, pid: Pid) -> bool {
        self.lock().apps.iter().any(|a| a.pid == pid && a.hidden)
    }

    /// Hides or shows the app with `pid` (Cmd+H).
    pub fn set_hidden(&self, pid: Pid, hidden: bool) {
        for a in self.lock().apps.iter_mut().filter(|a| a.pid == pid) {
            a.hidden = hidden;
        }
    }

    /// Every `terminate` request as a pid, oldest first.
    pub fn terminated(&self) -> Vec<Pid> {
        self.lock().terminated.clone()
    }

    /// From now on, a `terminate` request leaves the app running, as an app
    /// that asks the user first (whether to save changes) does.
    pub fn set_terminate_stays(&self, on: bool) {
        self.lock().terminate_stays = on;
    }

    /// What `terminate` returns from now on (default: `Ok`). An error
    /// leaves the app running.
    pub fn set_terminate_result(&self, r: Result<(), String>) {
        self.lock().terminate_result = Some(r);
    }

    /// What `can_capture` answers from now on (default true; false plays a
    /// platform without screenshots, Linux today).
    pub fn set_can_capture(&self, on: bool) {
        self.lock().capture_missing = !on;
    }

    /// What `screen_capture_allowed` answers from now on (default false:
    /// Screen Recording is not granted).
    pub fn set_screen_capture_allowed(&self, on: bool) {
        self.lock().capture_allowed = on;
    }

    /// The displays `displays` lists.
    pub fn set_displays(&self, displays: Vec<Display>) {
        self.lock().displays = displays;
    }

    /// The picture captures of window `id` return, scaled to the size asked.
    pub fn set_window_image(&self, id: u32, img: Image) {
        self.lock().window_images.insert(id, img);
    }

    /// The picture captures of display `id` return, scaled to the size asked.
    pub fn set_display_image(&self, id: u32, img: Image) {
        self.lock().display_images.insert(id, img);
    }

    /// What captures answer from now on instead of a picture (`None`:
    /// pictures again).
    pub fn set_capture_error(&self, e: Option<CaptureErr>) {
        self.lock().capture_err = e;
    }

    /// Every capture request, oldest first.
    pub fn captures(&self) -> Vec<FakeCapture> {
        self.lock().captures.clone()
    }

    /// Every `encode` request's format, oldest first.
    pub fn encodes(&self) -> Vec<Encoding> {
        self.lock().encodes.clone()
    }

    /// Whether `can_post_mouse` answers true (default true).
    pub fn set_can_post_mouse(&self, on: bool) {
        self.lock().no_mouse_posting = !on;
    }

    /// Every `post_mouse` call as (pid, events), oldest first.
    pub fn mouse_posted(&self) -> Vec<(Pid, Vec<MouseEvent>)> {
        self.lock().mouse_posted.clone()
    }

    /// What `post_mouse` returns from now on (default: an error).
    pub fn set_mouse_result(&self, r: Result<(), String>) {
        self.lock().mouse_result = Some(r);
    }

    /// Runs `f` after every successful `post_mouse`, outside the platform's
    /// lock, so it can change an `Arc<FakeAx>` tree the way the app would
    /// react to the click. Makes posts succeed unless `set_mouse_result`
    /// says otherwise.
    pub fn on_mouse(&self, f: impl FnMut(Pid, &[MouseEvent]) + Send + 'static) {
        let mut st = self.lock();
        st.mouse_hook = Some(MouseHook(Box::new(f)));
        st.mouse_result.get_or_insert(Ok(()));
    }

    /// Whether `can_post_global` answers true (default false).
    pub fn set_can_post_global(&self, on: bool) {
        self.lock().global_on = on;
    }

    /// Every `post_global` call, oldest first.
    pub fn global_posted(&self) -> Vec<GlobalEvent> {
        self.lock().global_posted.clone()
    }

    /// `post_global` fails for post number `n` (from 0) and every later
    /// one; `None` (the default) lets every post through.
    pub fn fail_global_from(&self, n: Option<usize>) {
        self.lock().global_fail_from = n;
    }

    /// Runs `f` after every successful `post_global`, outside the
    /// platform's lock (the app reacting, or the user moving the mouse:
    /// `f` may call [`FakePlatform::set_since_user_input`]). `f` may panic,
    /// to test that every key and button still comes up.
    pub fn on_global(&self, f: impl FnMut(&GlobalEvent) + Send + 'static) {
        self.lock().global_hook = Some(GlobalHook(Box::new(f)));
    }

    /// Where the real cursor is (`cursor_position`).
    pub fn set_cursor(&self, at: Option<(f64, f64)>) {
        self.lock().cursor = at;
    }

    /// Every `warp_cursor` request, oldest first.
    pub fn warps(&self) -> Vec<(f64, f64)> {
        self.lock().warps.clone()
    }

    /// What `screen_locked` answers from now on: `Some(true)` while the
    /// screen is locked, `None` when the platform cannot tell (default
    /// `Some(false)`).
    pub fn set_screen_locked(&self, locked: Option<bool>) {
        let mut st = self.lock();
        st.screen_lock_unknown = locked.is_none();
        st.screen_locked = locked == Some(true);
    }
}

impl Platform for FakePlatform {
    fn running_apps(&self) -> Vec<RunningApp> {
        let st = self.lock();
        st.apps
            .iter()
            .cloned()
            .map(|mut a| {
                a.frontmost = st.frontmost == Some(a.pid);
                a
            })
            .collect()
    }

    fn frontmost_pid(&self) -> Option<Pid> {
        self.lock().frontmost
    }

    fn process_start(&self, pid: Pid) -> Option<u64> {
        self.lock()
            .apps
            .iter()
            .find(|a| a.pid == pid)
            .map(|a| a.start_time)
    }

    fn windows(&self) -> Vec<CgWindow> {
        self.lock().windows.clone()
    }

    fn open_app(&self, spec: &OpenSpec, _timeout: Duration) -> Result<Pid, String> {
        let mut st = self.lock();
        st.opened.push(spec.clone());
        let r = st
            .open_result
            .clone()
            .unwrap_or_else(|| Err("FakePlatform: no open result set".to_string()));
        if let Ok(pid) = r
            && st.open_activates
        {
            st.frontmost = Some(pid);
        }
        r
    }

    fn can_post_keys(&self) -> bool {
        !self.lock().no_key_posting
    }

    fn bundle_id_at(&self, path: &str) -> Option<String> {
        let path = path.trim_end_matches('/');
        self.lock()
            .bundles
            .iter()
            .find(|(p, _)| p.trim_end_matches('/') == path)
            .map(|(_, id)| id.clone())
    }

    fn settings_language(&self) -> Option<String> {
        self.lock().settings_language.clone()
    }

    fn post_keys(&self, pid: Pid, events: &[KeyEvent]) -> Result<(), String> {
        let (r, hook) = {
            let mut st = self.lock();
            st.posted.push((pid, events.to_vec()));
            let r = st
                .post_result
                .clone()
                .unwrap_or_else(|| Err("FakePlatform: no post result set".to_string()));
            let hook = if r.is_ok() { st.post_hook.take() } else { None };
            (r, hook)
        };
        if let Some(mut h) = hook {
            (h.0)(pid, events);
            let mut st = self.lock();
            if st.post_hook.is_none() {
                st.post_hook = Some(h);
            }
        }
        r
    }

    fn since_user_input(&self) -> Option<Duration> {
        let st = self.lock();
        match &st.input_at {
            Some((clock, at)) => Some(clock.now().saturating_duration_since(*at)),
            None => st.since_input,
        }
    }

    fn secure_input(&self) -> SecureInput {
        self.lock().secure
    }

    /// Quits the app at once (it and its windows go away), unless
    /// `set_terminate_stays` or an error result says otherwise.
    fn terminate(&self, pid: Pid) -> Result<(), String> {
        let mut st = self.lock();
        st.terminated.push(pid);
        let r = st.terminate_result.clone().unwrap_or(Ok(()));
        if r.is_ok() && !st.terminate_stays {
            st.apps.retain(|a| a.pid != pid);
            st.windows.retain(|w| w.pid != pid);
            if st.frontmost == Some(pid) {
                st.frontmost = None;
            }
        }
        r
    }

    fn screen_locked(&self) -> Option<bool> {
        let st = self.lock();
        (!st.screen_lock_unknown).then_some(st.screen_locked)
    }

    fn can_post_mouse(&self) -> bool {
        !self.lock().no_mouse_posting
    }

    fn post_mouse(&self, pid: Pid, events: &[MouseEvent]) -> Result<(), String> {
        let (r, hook) = {
            let mut st = self.lock();
            st.mouse_posted.push((pid, events.to_vec()));
            let r = st
                .mouse_result
                .clone()
                .unwrap_or_else(|| Err("FakePlatform: no mouse result set".to_string()));
            let hook = if r.is_ok() {
                st.mouse_hook.take()
            } else {
                None
            };
            (r, hook)
        };
        if let Some(mut h) = hook {
            (h.0)(pid, events);
            let mut st = self.lock();
            if st.mouse_hook.is_none() {
                st.mouse_hook = Some(h);
            }
        }
        r
    }

    fn can_capture(&self) -> bool {
        !self.lock().capture_missing
    }

    fn screen_capture_allowed(&self) -> bool {
        self.lock().capture_allowed
    }

    fn displays(&self) -> Vec<Display> {
        self.lock().displays.clone()
    }

    /// Records the request, then answers the scripted picture of the window
    /// (or a pattern) at the size the options give for the window's bounds
    /// or the region. Answers `NotAllowed` while capture is not allowed,
    /// still recording the request, so a test sees a call the engine should
    /// not have made.
    fn capture_window(&self, window_id: u32, opts: &CaptureOpts) -> Result<Image, CaptureErr> {
        let mut st = self.lock();
        st.captures.push(FakeCapture::Window {
            id: window_id,
            opts: *opts,
        });
        if !st.capture_allowed {
            return Err(CaptureErr::NotAllowed);
        }
        if let Some(e) = st.capture_err.clone() {
            return Err(e);
        }
        let Some(b) = st
            .windows
            .iter()
            .find(|w| w.id == window_id)
            .map(|w| w.bounds)
        else {
            return Err(CaptureErr::NotFound);
        };
        let area = opts.region.unwrap_or(Rect::new(0.0, 0.0, b.w, b.h));
        let (w, h) = opts.image_size(area.w, area.h);
        Ok(match st.window_images.get(&window_id) {
            Some(src) => picture(src, (b.w, b.h), opts.region, w, h),
            None => pattern(w, h, window_id),
        })
    }

    fn capture_display(
        &self,
        display_id: u32,
        exclude_pids: &[Pid],
        exclude_window_ids: &[u32],
        opts: &CaptureOpts,
    ) -> Result<Image, CaptureErr> {
        let mut st = self.lock();
        st.captures.push(FakeCapture::Display {
            id: display_id,
            exclude_pids: exclude_pids.to_vec(),
            exclude_window_ids: exclude_window_ids.to_vec(),
            opts: *opts,
        });
        if !st.capture_allowed {
            return Err(CaptureErr::NotAllowed);
        }
        if let Some(e) = st.capture_err.clone() {
            return Err(e);
        }
        let Some(d) = st.displays.iter().find(|d| d.id == display_id).copied() else {
            return Err(CaptureErr::NotFound);
        };
        let area = opts
            .region
            .unwrap_or(Rect::new(0.0, 0.0, d.frame.w, d.frame.h));
        let (w, h) = opts.image_size(area.w, area.h);
        Ok(match st.display_images.get(&display_id) {
            Some(src) => picture(src, (d.frame.w, d.frame.h), opts.region, w, h),
            None => pattern(w, h, display_id.wrapping_add(7)),
        })
    }

    /// PNG through the pure-Rust writer; JPEG as [`fake_jpeg`] bytes.
    fn encode(&self, img: &Image, enc: Encoding) -> Result<Vec<u8>, String> {
        self.lock().encodes.push(enc);
        Ok(match enc {
            Encoding::Png => crate::capture::encode_png(img),
            Encoding::Jpeg(q) => fake_jpeg(img, q),
        })
    }

    fn hide(&self, pid: Pid) -> Result<(), String> {
        let mut st = self.lock();
        st.hidden_asks.push(pid);
        if st.frontmost == Some(pid) {
            st.frontmost = None;
        }
        for a in st.apps.iter_mut().filter(|a| a.pid == pid) {
            a.hidden = true;
        }
        Ok(())
    }

    fn can_post_global(&self) -> bool {
        self.lock().global_on
    }

    fn post_global(&self, ev: &GlobalEvent) -> Result<(), String> {
        let hook = {
            let mut st = self.lock();
            let n = st.global_posted.len();
            st.global_posted.push(ev.clone());
            if !st.global_on {
                return Err(crate::global::NO_GLOBAL_POSTING.into());
            }
            if st.global_fail_from.is_some_and(|f| n >= f) {
                return Err("FakePlatform: the global post failed".into());
            }
            if let GlobalEvent::Mouse(m) = ev {
                st.cursor = Some((m.x, m.y));
            }
            st.global_hook.take()
        };
        if let Some(h) = hook {
            // Put the hook back even when it panics (a test of the release
            // on every path makes it panic on purpose).
            struct Back<'a>(&'a FakePlatform, Option<GlobalHook>);
            impl Drop for Back<'_> {
                fn drop(&mut self) {
                    let mut st = self.0.lock();
                    if st.global_hook.is_none() {
                        st.global_hook = self.1.take();
                    }
                }
            }
            let mut back = Back(self, Some(h));
            if let Some(h) = back.1.as_mut() {
                (h.0)(ev);
            }
        }
        Ok(())
    }

    fn cursor_position(&self) -> Option<(f64, f64)> {
        self.lock().cursor
    }

    fn warp_cursor(&self, x: f64, y: f64) -> Result<(), String> {
        let mut st = self.lock();
        st.warps.push((x, y));
        st.cursor = Some((x, y));
        Ok(())
    }

    fn activate(&self, pid: Pid) -> Result<(), String> {
        let (r, hook) = {
            let mut st = self.lock();
            st.activated.push(pid);
            let r = st
                .activate_result
                .clone()
                .unwrap_or_else(|| Err("FakePlatform: no activate result set".to_string()));
            if r.is_ok() && !st.activate_defers {
                st.frontmost = Some(pid);
                // Activating a hidden app shows it, as AppKit does.
                for a in st.apps.iter_mut().filter(|a| a.pid == pid) {
                    a.hidden = false;
                }
            }
            let hook = if r.is_ok() && !st.activate_defers {
                st.activate_hook.take()
            } else {
                None
            };
            (r, hook)
        };
        if let Some(mut h) = hook {
            (h.0)(pid);
            let mut st = self.lock();
            if st.activate_hook.is_none() {
                st.activate_hook = Some(h);
            }
        }
        r
    }
}

/// What a test runs when an app is brought forward.
type ActivateFn = dyn FnMut(Pid) + Send;

/// A test's reaction to an app coming to the front.
struct ActivateHook(Box<ActivateFn>);

impl std::fmt::Debug for ActivateHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ActivateHook")
    }
}

/// What a test runs when a global event is posted.
type GlobalFn = dyn FnMut(&GlobalEvent) + Send;

/// A test's reaction to a global event.
struct GlobalHook(Box<GlobalFn>);

impl std::fmt::Debug for GlobalHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GlobalHook")
    }
}

/// What a test runs when mouse events are posted.
type MouseFn = dyn FnMut(Pid, &[MouseEvent]) + Send;

/// A test's reaction to posted mouse events.
struct MouseHook(Box<MouseFn>);

impl std::fmt::Debug for MouseHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MouseHook")
    }
}

/// What a test runs when keys are posted.
type PostFn = dyn FnMut(Pid, &[KeyEvent]) + Send;

/// A test's reaction to posted keys.
struct PostHook(Box<PostFn>);

impl std::fmt::Debug for PostHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PostHook")
    }
}
