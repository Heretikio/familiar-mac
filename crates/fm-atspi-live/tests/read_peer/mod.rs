//! A fake AT-SPI peer (LINUX-PACKAGES "Tests run on the Mac"): a small
//! in-memory model of apps and their accessible objects, served with zbus
//! over a private Unix socket pair, so the backend is tested with no
//! accessibility bus. The client end is wrapped in [`Conn`] with
//! `Conn::from_connections`.
//!
//! One peer plays the registry, the message bus (`GetConnectionUnixProcessID`)
//! and every app: a call is routed by its destination (the app's unique
//! name) and object path. It answers the `Accessible`, `Component`, `Text`,
//! `Value`, `Action`, `Selection` and `Application` calls the reading half
//! makes, plus `Properties.Get` and `GetAll`, and records every call so
//! tests can check what was sent. Package 2 can include this file from its
//! own tests (`#[path = "read_peer/mod.rs"] mod read_peer;`).

#![allow(dead_code)]

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, mpsc};

use atspi::{Role, State, StateSet};
use fm_atspi_live::Conn;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type as MsgType;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, StructureBuilder, Value};

pub const ROOT: &str = "/org/a11y/atspi/accessible/root";
pub const REGISTRY: &str = "org.a11y.atspi.Registry";

/// One accessible object.
#[derive(Debug, Clone)]
pub struct Obj {
    pub role: Role,
    pub name: String,
    pub description: String,
    pub accessible_id: String,
    pub help: Option<String>,
    pub states: Vec<State>,
    pub parent: Option<(String, String)>,
    pub children: Vec<(String, String)>,
    /// `(x, y, w, h)` in window coordinates; `Some` gives a `Component`.
    pub extents: Option<(i32, i32, i32, i32)>,
    /// `Some` gives a `Text`.
    pub text: Option<String>,
    pub caret: i32,
    pub selection: Option<(i32, i32)>,
    /// `(min, max, current, increment)`; `Some` gives a `Value`.
    pub value: Option<(f64, f64, f64, f64)>,
    /// Non-empty gives an `Action`. `GetName` answers these.
    pub actions: Vec<String>,
    /// What `GetActions` shows in its first field where it differs from
    /// the name (GTK4 translates it: "Klick" for `click`).
    pub shown_actions: HashMap<usize, String>,
    pub labelled_by: Option<(String, String)>,
    pub attributes: Vec<(String, String)>,
    /// `Some` gives a `Selection`.
    pub selected: Option<Vec<(String, String)>>,
    pub toolkit: Option<String>,
    /// Never answer any call on this object.
    pub hang: bool,
    /// Answer `GetAll` with UnknownMethod (an app that only has `Get`).
    pub no_get_all: bool,
}

impl Obj {
    pub fn new(role: Role) -> Obj {
        Obj {
            role,
            name: String::new(),
            description: String::new(),
            accessible_id: String::new(),
            help: None,
            states: vec![
                State::Enabled,
                State::Sensitive,
                State::Visible,
                State::Showing,
            ],
            parent: None,
            children: Vec::new(),
            extents: None,
            text: None,
            caret: 0,
            selection: None,
            value: None,
            actions: Vec::new(),
            shown_actions: HashMap::new(),
            labelled_by: None,
            attributes: Vec::new(),
            selected: None,
            toolkit: None,
            hang: false,
            no_get_all: false,
        }
    }

    pub fn name(mut self, n: &str) -> Obj {
        self.name = n.into();
        self
    }

    pub fn description(mut self, d: &str) -> Obj {
        self.description = d.into();
        self
    }

    pub fn id(mut self, i: &str) -> Obj {
        self.accessible_id = i.into();
        self
    }

    pub fn state(mut self, s: State) -> Obj {
        self.states.push(s);
        self
    }

    pub fn without(mut self, s: State) -> Obj {
        self.states.retain(|x| *x != s);
        self
    }

    pub fn at(mut self, x: i32, y: i32, w: i32, h: i32) -> Obj {
        self.extents = Some((x, y, w, h));
        self
    }

    pub fn text(mut self, t: &str) -> Obj {
        self.text = Some(t.into());
        self
    }

    pub fn value(mut self, min: f64, max: f64, cur: f64, inc: f64) -> Obj {
        self.value = Some((min, max, cur, inc));
        self
    }

    pub fn action(mut self, a: &str) -> Obj {
        self.actions.push(a.into());
        self
    }

    /// An action whose `GetActions` word is a translation of its name.
    pub fn translated_action(mut self, name: &str, shown: &str) -> Obj {
        self.shown_actions.insert(self.actions.len(), shown.into());
        self.actions.push(name.into());
        self
    }

    pub fn attribute(mut self, k: &str, v: &str) -> Obj {
        self.attributes.push((k.into(), v.into()));
        self
    }

    fn states_words(&self) -> Vec<u32> {
        let mut set = StateSet::empty();
        for s in &self.states {
            set.insert(*s);
        }
        let b = set.bits();
        vec![b as u32, (b >> 32) as u32]
    }

    fn interfaces(&self, is_root: bool) -> Vec<&'static str> {
        let mut v = vec!["org.a11y.atspi.Accessible"];
        if is_root {
            v.push("org.a11y.atspi.Application");
        }
        if self.extents.is_some() {
            v.push("org.a11y.atspi.Component");
        }
        if self.text.is_some() {
            v.push("org.a11y.atspi.Text");
        }
        if self.value.is_some() {
            v.push("org.a11y.atspi.Value");
        }
        if !self.actions.is_empty() {
            v.push("org.a11y.atspi.Action");
        }
        if self.selected.is_some() {
            v.push("org.a11y.atspi.Selection");
        }
        v
    }
}

/// Everything the peer serves.
#[derive(Debug, Default)]
pub struct Model {
    pub objs: HashMap<(String, String), Obj>,
    /// App unique names in registry order.
    pub apps: Vec<String>,
    pub pids: HashMap<String, u32>,
    /// Every call as `"<dest> <path> <iface>.<member>"`.
    pub calls: Vec<String>,
    /// The coordinate types `GetExtents` was asked for.
    pub coord_types: Vec<u32>,
    /// Well-known names on the fake session bus and their owners' pids.
    pub session_names: Vec<(String, u32)>,
    /// What `org.gnome.ScreenSaver.GetActive` answers (`None`: no such
    /// service).
    pub locked: Option<bool>,
}

impl Model {
    /// Adds an app: its root object with the application role.
    pub fn app(&mut self, bus: &str, pid: u32, name: &str, toolkit: &str) {
        let mut root = Obj::new(Role::Application).name(name);
        root.toolkit = Some(toolkit.into());
        self.objs.insert((bus.into(), ROOT.into()), root);
        self.apps.push(bus.into());
        self.pids.insert(bus.into(), pid);
    }

    /// Adds `obj` at `path` under `parent` (same app), as its last child.
    pub fn add(&mut self, bus: &str, parent: &str, path: &str, mut obj: Obj) {
        obj.parent = Some((bus.into(), parent.into()));
        self.objs.insert((bus.into(), path.into()), obj);
        if let Some(p) = self.objs.get_mut(&(bus.to_string(), parent.to_string())) {
            p.children.push((bus.into(), path.into()));
        }
    }

    /// Adds `obj` at `path` with no parent link (a label reached only
    /// through `labelled-by`).
    pub fn detached(&mut self, bus: &str, path: &str, obj: Obj) {
        self.objs.insert((bus.into(), path.into()), obj);
    }

    pub fn get_mut(&mut self, bus: &str, path: &str) -> &mut Obj {
        self.objs
            .get_mut(&(bus.to_string(), path.to_string()))
            .expect("object")
    }

    /// Removes an object (and its link from the parent).
    pub fn remove(&mut self, bus: &str, path: &str) {
        let key = (bus.to_string(), path.to_string());
        if let Some(o) = self.objs.remove(&key)
            && let Some(p) = o.parent
            && let Some(po) = self.objs.get_mut(&p)
        {
            po.children.retain(|c| *c != key);
        }
    }
}

/// A running fake peer.
pub struct Peer {
    pub model: Arc<Mutex<Model>>,
    pub conn: Arc<Conn>,
}

impl Peer {
    /// Serves `model` as the accessibility bus and returns the backend's
    /// connection to it (with no session bus).
    pub fn start(model: Model) -> Peer {
        let model = Arc::new(Mutex::new(model));
        let a11y = serve_on_pair(model.clone());
        Peer {
            model,
            conn: Arc::new(Conn::from_connections(a11y, None)),
        }
    }

    /// As [`Peer::start`], plus a fake session bus served from the same
    /// model (`ListNames`, pids of `session_names`, the screen saver).
    pub fn start_with_session(model: Model) -> Peer {
        let model = Arc::new(Mutex::new(model));
        let a11y = serve_on_pair(model.clone());
        let session = serve_on_pair(model.clone());
        Peer {
            model,
            conn: Arc::new(Conn::from_connections(a11y, Some(session))),
        }
    }

    pub fn calls(&self) -> Vec<String> {
        self.model.lock().unwrap().calls.clone()
    }

    pub fn clear_calls(&self) {
        self.model.lock().unwrap().calls.clear();
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut Model) -> R) -> R {
        f(&mut self.model.lock().unwrap())
    }
}

/// Serves the model on one end of a fresh socket pair and returns a
/// connection on the other end.
fn serve_on_pair(model: Arc<Mutex<Model>>) -> Connection {
    let (client_sock, server_sock) = UnixStream::pair().expect("socket pair");
    let (ready_tx, ready_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let guid = zbus::Guid::generate();
        let server = zbus::blocking::connection::Builder::async_io_unix_stream(server_sock)
            .server(guid)
            .expect("server guid")
            .p2p()
            .build()
            .expect("server connection");
        let iter = MessageIterator::from(&server);
        ready_tx.send(()).expect("ready");
        serve(&server, iter, &model);
    });
    let client = zbus::blocking::connection::Builder::async_io_unix_stream(client_sock)
        .p2p()
        .build()
        .expect("client connection");
    ready_rx.recv().expect("server ready");
    client
}

fn objref(bus: &str, path: &str) -> (String, OwnedObjectPath) {
    (
        bus.to_string(),
        OwnedObjectPath::try_from(path.to_string()).expect("path"),
    )
}

fn null_ref() -> (String, OwnedObjectPath) {
    objref("", "/org/a11y/atspi/null")
}

fn ref_value(bus: &str, path: &str) -> Value<'static> {
    let p = ObjectPath::try_from(path.to_string()).expect("path");
    Value::from(
        StructureBuilder::new()
            .add_field(bus.to_string())
            .add_field(p)
            .build()
            .expect("structure"),
    )
}

const UNKNOWN_OBJECT: &str = "org.freedesktop.DBus.Error.UnknownObject";
const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
const INVALID_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";

fn serve(server: &Connection, iter: MessageIterator, model: &Mutex<Model>) {
    for msg in iter {
        let Ok(msg) = msg else {
            break;
        };
        if msg.message_type() != MsgType::MethodCall {
            continue;
        }
        let hdr = msg.header();
        let dest = hdr.destination().map(|d| d.to_string()).unwrap_or_default();
        let path = hdr.path().map(|p| p.to_string()).unwrap_or_default();
        let iface = hdr.interface().map(|i| i.to_string()).unwrap_or_default();
        let member = hdr.member().map(|m| m.to_string()).unwrap_or_default();
        let mut m = model.lock().unwrap();
        m.calls.push(format!("{dest} {path} {iface}.{member}"));
        let r = answer(server, &hdr, &msg, &mut m, &dest, &path, &iface, &member);
        drop(m);
        if let Err(e) = r {
            let _ = server.reply_error(&hdr, e.0, &e.1);
        }
    }
}

type Fail = (&'static str, String);

#[allow(clippy::too_many_arguments)]
fn answer(
    s: &Connection,
    hdr: &zbus::message::Header<'_>,
    msg: &zbus::Message,
    m: &mut Model,
    dest: &str,
    path: &str,
    iface: &str,
    member: &str,
) -> Result<(), Fail> {
    let send = |r: zbus::Result<()>| r.map_err(|e| ("org.example.Fake.Error", e.to_string()));
    // The message bus.
    if dest == "org.freedesktop.DBus" {
        return match member {
            "ListNames" => {
                let names: Vec<String> = m.session_names.iter().map(|(n, _)| n.clone()).collect();
                send(s.reply(hdr, &(names,)))
            }
            "GetConnectionUnixProcessID" => {
                let (name,): (String,) = msg.body().deserialize().map_err(bad)?;
                let owner = m.pids.get(&name).copied().or_else(|| {
                    m.session_names
                        .iter()
                        .find(|(n, _)| *n == name)
                        .map(|(_, p)| *p)
                });
                match owner {
                    Some(p) => send(s.reply(hdr, &(p,))),
                    None => Err((
                        "org.freedesktop.DBus.Error.NameHasNoOwner",
                        format!("no {name}"),
                    )),
                }
            }
            _ => Err((UNKNOWN_METHOD, member.to_string())),
        };
    }
    if dest == "org.gnome.ScreenSaver" {
        return match (m.locked, member) {
            (Some(l), "GetActive") => send(s.reply(hdr, &(l,))),
            (None, _) => Err((
                "org.freedesktop.DBus.Error.ServiceUnknown",
                "no screen saver".into(),
            )),
            _ => Err((UNKNOWN_METHOD, member.to_string())),
        };
    }
    // The registry's root lists the apps.
    if dest == REGISTRY {
        return match (path, member) {
            (ROOT, "GetChildren") => {
                let kids: Vec<_> = m.apps.iter().map(|b| objref(b, ROOT)).collect();
                send(s.reply(hdr, &kids))
            }
            _ => Err((UNKNOWN_METHOD, member.to_string())),
        };
    }
    let key = (dest.to_string(), path.to_string());
    let Some(o) = m.objs.get(&key).cloned() else {
        return Err((UNKNOWN_OBJECT, format!("{dest} {path}")));
    };
    if o.hang {
        return Ok(());
    }
    let is_root = path == ROOT;
    let has = |i: &str| o.interfaces(is_root).contains(&i);
    match (iface, member) {
        ("org.freedesktop.DBus.Properties", "Get") => {
            let (pi, pn): (String, String) = msg.body().deserialize().map_err(bad)?;
            match prop(&o, is_root, &pi, &pn) {
                Some(v) => send(s.reply(hdr, &v)),
                None => Err((INVALID_ARGS, format!("no property {pi}.{pn}"))),
            }
        }
        ("org.freedesktop.DBus.Properties", "GetAll") => {
            if o.no_get_all {
                return Err((UNKNOWN_METHOD, "GetAll".into()));
            }
            let (pi,): (String,) = msg.body().deserialize().map_err(bad)?;
            let mut all: HashMap<String, Value<'static>> = HashMap::new();
            if pi == "org.a11y.atspi.Accessible" {
                for n in [
                    "Name",
                    "Description",
                    "Parent",
                    "AccessibleId",
                    "ChildCount",
                ] {
                    if let Some(v) = prop(&o, is_root, &pi, n) {
                        all.insert(n.to_string(), v);
                    }
                }
                if let Some(h) = &o.help {
                    all.insert("HelpText".into(), Value::from(h.clone()));
                }
            }
            send(s.reply(hdr, &all))
        }
        ("org.a11y.atspi.Accessible", "GetRole") => send(s.reply(hdr, &(o.role as u32,))),
        ("org.a11y.atspi.Accessible", "GetRoleName") => {
            send(s.reply(hdr, &(o.role.name().to_string(),)))
        }
        ("org.a11y.atspi.Accessible", "GetState") => send(s.reply(hdr, &(o.states_words(),))),
        ("org.a11y.atspi.Accessible", "GetInterfaces") => {
            let v: Vec<String> = o
                .interfaces(is_root)
                .iter()
                .map(|x| x.to_string())
                .collect();
            send(s.reply(hdr, &(v,)))
        }
        ("org.a11y.atspi.Accessible", "GetChildren") => {
            let kids: Vec<_> = o.children.iter().map(|(b, p)| objref(b, p)).collect();
            send(s.reply(hdr, &(kids,)))
        }
        ("org.a11y.atspi.Accessible", "GetIndexInParent") => {
            let i = o
                .parent
                .as_ref()
                .and_then(|p| m.objs.get(p))
                .and_then(|p| p.children.iter().position(|c| *c == key))
                .map(|i| i as i32)
                .unwrap_or(-1);
            send(s.reply(hdr, &(i,)))
        }
        ("org.a11y.atspi.Accessible", "GetRelationSet") => {
            let mut rels: Vec<(u32, Vec<(String, OwnedObjectPath)>)> = Vec::new();
            if let Some((b, p)) = &o.labelled_by {
                rels.push((2, vec![objref(b, p)]));
            }
            send(s.reply(hdr, &(rels,)))
        }
        ("org.a11y.atspi.Accessible", "GetAttributes") => {
            let a: HashMap<String, String> = o.attributes.iter().cloned().collect();
            send(s.reply(hdr, &(a,)))
        }
        ("org.a11y.atspi.Component", "GetExtents") if has("org.a11y.atspi.Component") => {
            let (ct,): (u32,) = msg.body().deserialize().map_err(bad)?;
            m.coord_types.push(ct);
            let e = o.extents.unwrap_or_default();
            send(s.reply(hdr, &(e,)))
        }
        ("org.a11y.atspi.Text", "GetText") if has("org.a11y.atspi.Text") => {
            let (a, b): (i32, i32) = msg.body().deserialize().map_err(bad)?;
            let t: Vec<char> = o.text.clone().unwrap_or_default().chars().collect();
            let end = if b < 0 {
                t.len()
            } else {
                (b as usize).min(t.len())
            };
            let start = (a.max(0) as usize).min(end);
            let out: String = t[start..end].iter().collect();
            send(s.reply(hdr, &(out,)))
        }
        ("org.a11y.atspi.Text", "GetNSelections") if has("org.a11y.atspi.Text") => {
            send(s.reply(hdr, &(o.selection.map(|_| 1i32).unwrap_or(0),)))
        }
        ("org.a11y.atspi.Text", "GetSelection") if has("org.a11y.atspi.Text") => {
            let (st, en) = o.selection.unwrap_or((0, 0));
            send(s.reply(hdr, &(st, en)))
        }
        ("org.a11y.atspi.Action", "GetActions") if has("org.a11y.atspi.Action") => {
            let v: Vec<(String, String, String)> = o
                .actions
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let shown = o.shown_actions.get(&i).unwrap_or(a);
                    (shown.clone(), String::new(), String::new())
                })
                .collect();
            send(s.reply(hdr, &(v,)))
        }
        ("org.a11y.atspi.Action", "GetName") if has("org.a11y.atspi.Action") => {
            let (i,): (i32,) = msg.body().deserialize().map_err(bad)?;
            match o.actions.get(i.max(0) as usize) {
                Some(n) if i >= 0 => send(s.reply(hdr, &(n.clone(),))),
                _ => Err((INVALID_ARGS, format!("no action {i}"))),
            }
        }
        ("org.a11y.atspi.Selection", "GetSelectedChild") if has("org.a11y.atspi.Selection") => {
            let (i,): (i32,) = msg.body().deserialize().map_err(bad)?;
            let r = o
                .selected
                .as_ref()
                .and_then(|l| l.get(i.max(0) as usize))
                .map(|(b, p)| objref(b, p))
                .unwrap_or_else(null_ref);
            send(s.reply(hdr, &(r,)))
        }
        _ => Err((UNKNOWN_METHOD, format!("{iface}.{member}"))),
    }
}

fn bad(e: zbus::Error) -> Fail {
    (INVALID_ARGS, e.to_string())
}

fn prop(o: &Obj, is_root: bool, iface: &str, name: &str) -> Option<Value<'static>> {
    match (iface, name) {
        ("org.a11y.atspi.Accessible", "Name") => Some(Value::from(o.name.clone())),
        ("org.a11y.atspi.Accessible", "Description") => Some(Value::from(o.description.clone())),
        ("org.a11y.atspi.Accessible", "AccessibleId") => Some(Value::from(o.accessible_id.clone())),
        ("org.a11y.atspi.Accessible", "HelpText") => o.help.clone().map(Value::from),
        ("org.a11y.atspi.Accessible", "ChildCount") => Some(Value::from(o.children.len() as i32)),
        ("org.a11y.atspi.Accessible", "Parent") => Some(match &o.parent {
            Some((b, p)) => ref_value(b, p),
            None if is_root => ref_value(REGISTRY, ROOT),
            None => ref_value("", "/org/a11y/atspi/null"),
        }),
        ("org.a11y.atspi.Application", "ToolkitName") if is_root => {
            o.toolkit.clone().map(Value::from)
        }
        ("org.a11y.atspi.Text", "CharacterCount") => o
            .text
            .as_ref()
            .map(|t| Value::from(t.chars().count() as i32)),
        ("org.a11y.atspi.Text", "CaretOffset") => o.text.as_ref().map(|_| Value::from(o.caret)),
        ("org.a11y.atspi.Value", n) => {
            let (min, max, cur, inc) = o.value?;
            Some(Value::from(match n {
                "MinimumValue" => min,
                "MaximumValue" => max,
                "CurrentValue" => cur,
                "MinimumIncrement" => inc,
                _ => return None,
            }))
        }
        ("org.a11y.atspi.Selection", "NSelectedChildren") => {
            o.selected.as_ref().map(|l| Value::from(l.len() as i32))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------
// A GTK4-shaped app, as LINUX-SPIKES spike 2 saw them: the window is a
// `filler` child of the application, menu items have no name and a
// `labelled-by` label, the password field is `password text`, and the
// window and widgets expose GTK app actions beside `click`.
// ---------------------------------------------------------------------

pub const APP: &str = ":1.42";
pub const PID: u32 = 4242;
pub const WIN: &str = "/org/a11y/atspi/accessible/1";
pub const SAVE: &str = "/org/a11y/atspi/accessible/2";
pub const ENTRY: &str = "/org/a11y/atspi/accessible/3";
pub const PASSWORD: &str = "/org/a11y/atspi/accessible/4";
pub const CHECK: &str = "/org/a11y/atspi/accessible/5";
pub const SWITCH: &str = "/org/a11y/atspi/accessible/6";
pub const SLIDER: &str = "/org/a11y/atspi/accessible/7";
pub const LABEL: &str = "/org/a11y/atspi/accessible/8";
pub const MENU_BUTTON: &str = "/org/a11y/atspi/accessible/9";
pub const POPOVER: &str = "/org/a11y/atspi/accessible/10";
pub const MENU_ITEM: &str = "/org/a11y/atspi/accessible/11";
pub const MENU_LABEL: &str = "/org/a11y/atspi/accessible/12";
pub const LIST: &str = "/org/a11y/atspi/accessible/13";
pub const ROW_A: &str = "/org/a11y/atspi/accessible/14";
pub const ROW_B: &str = "/org/a11y/atspi/accessible/15";
pub const TEXT_VIEW: &str = "/org/a11y/atspi/accessible/16";
pub const DIALOG: &str = "/org/a11y/atspi/accessible/17";
pub const BOX: &str = "/org/a11y/atspi/accessible/18";
pub const DROP_DOWN: &str = "/org/a11y/atspi/accessible/19";

/// A second app: LibreOffice-shaped, a frame with a menu bar.
pub const OFFICE: &str = ":1.77";
pub const OFFICE_PID: u32 = 5151;
pub const OFFICE_FRAME: &str = "/org/a11y/atspi/accessible/100";
pub const OFFICE_BAR: &str = "/org/a11y/atspi/accessible/101";
pub const OFFICE_FILE: &str = "/org/a11y/atspi/accessible/102";
pub const OFFICE_OPEN: &str = "/org/a11y/atspi/accessible/103";

/// The model the read tests use.
pub fn gtk_fixture() -> Model {
    let mut m = Model::default();
    m.app(APP, PID, "Familiar Fixture", "GTK");
    m.add(
        APP,
        ROOT,
        WIN,
        Obj::new(Role::Filler)
            .name("Familiar Fixture")
            .at(0, 0, 800, 600)
            .action("window.close")
            .action("window.minimize")
            .action("window.toggle-maximized")
            .action("win.show-preferences"),
    );
    m.add(APP, WIN, BOX, Obj::new(Role::Panel).at(0, 0, 800, 600));
    m.add(
        APP,
        BOX,
        SAVE,
        Obj::new(Role::Button)
            .name("Save")
            .description("Saves the form")
            .id("save-button")
            .state(State::Focusable)
            .at(20, 40, 80, 30)
            .action("click"),
    );
    m.add(
        APP,
        BOX,
        ENTRY,
        Obj::new(Role::Entry)
            .name("Name")
            .state(State::Editable)
            .state(State::SingleLine)
            .state(State::Focusable)
            .state(State::Focused)
            .at(20, 80, 200, 30)
            .text("hello")
            .attribute("placeholder-text", "Your name")
            .action("activate"),
    );
    if let Some(e) = m.objs.get_mut(&(APP.to_string(), ENTRY.to_string())) {
        e.selection = Some((1, 3));
        e.caret = 3;
    }
    m.add(
        APP,
        BOX,
        PASSWORD,
        Obj::new(Role::PasswordText)
            .name("Password")
            .state(State::Editable)
            .state(State::SingleLine)
            .at(20, 120, 200, 30)
            .text("hunter2"),
    );
    m.add(
        APP,
        BOX,
        CHECK,
        Obj::new(Role::CheckBox)
            .name("Subscribe")
            .state(State::Checkable)
            .state(State::Checked)
            .at(20, 160, 120, 24)
            .action("click"),
    );
    m.add(
        APP,
        BOX,
        SWITCH,
        Obj::new(Role::ToggleButton)
            .name("Dark mode")
            .at(20, 190, 60, 24)
            .action("click"),
    );
    m.add(
        APP,
        BOX,
        SLIDER,
        Obj::new(Role::Slider)
            .name("Volume")
            .at(20, 220, 200, 24)
            .value(0.0, 100.0, 40.0, 1.0),
    );
    m.add(
        APP,
        BOX,
        LABEL,
        Obj::new(Role::Label)
            .name("Welcome to the fixture")
            .at(20, 10, 300, 20)
            .text("Welcome to the fixture"),
    );
    m.add(
        APP,
        BOX,
        DROP_DOWN,
        Obj::new(Role::ComboBox)
            .name("Colour")
            .at(240, 40, 120, 30)
            .action("click"),
    );
    m.add(
        APP,
        BOX,
        MENU_BUTTON,
        Obj::new(Role::ToggleButton)
            .name("Main Menu")
            .state(State::HasPopup)
            .at(760, 4, 32, 32)
            .action("click"),
    );
    m.add(APP, MENU_BUTTON, POPOVER, Obj::new(Role::Menu));
    // GTK4: the item's name is empty; its label is a separate object with
    // role `invalid` and a Text, reached only through `labelled-by`.
    let mut item = Obj::new(Role::MenuItem).action("click").action("app.open");
    item.labelled_by = Some((APP.into(), MENU_LABEL.into()));
    m.add(APP, POPOVER, MENU_ITEM, item);
    m.detached(
        APP,
        MENU_LABEL,
        Obj::new(Role::Invalid).text("Open\u{2026}"),
    );
    let mut list = Obj::new(Role::ListBox).name("Places").at(400, 80, 200, 100);
    list.selected = Some(vec![(APP.into(), ROW_B.into())]);
    m.add(APP, BOX, LIST, list);
    m.add(
        APP,
        LIST,
        ROW_A,
        Obj::new(Role::ListItem)
            .name("Home")
            .state(State::Selectable)
            .at(400, 80, 200, 30),
    );
    m.add(
        APP,
        LIST,
        ROW_B,
        Obj::new(Role::ListItem)
            .name("Documents")
            .state(State::Selectable)
            .state(State::Selected)
            .at(400, 110, 200, 30),
    );
    m.add(
        APP,
        BOX,
        TEXT_VIEW,
        Obj::new(Role::Text)
            .name("Notes")
            .state(State::Editable)
            .state(State::MultiLine)
            .at(20, 260, 400, 200)
            .text("line one\nline two"),
    );
    m.add(
        APP,
        ROOT,
        DIALOG,
        Obj::new(Role::Dialog)
            .name("Preferences")
            .state(State::Modal)
            .at(0, 0, 400, 300),
    );

    m.app(OFFICE, OFFICE_PID, "soffice", "LibreOffice");
    m.add(
        OFFICE,
        ROOT,
        OFFICE_FRAME,
        Obj::new(Role::Frame)
            .name("Untitled 1 - LibreOffice Writer")
            .at(0, 0, 1200, 900),
    );
    m.add(
        OFFICE,
        OFFICE_FRAME,
        OFFICE_BAR,
        Obj::new(Role::MenuBar).at(0, 0, 1200, 24),
    );
    m.add(
        OFFICE,
        OFFICE_BAR,
        OFFICE_FILE,
        Obj::new(Role::Menu)
            .name("File")
            .at(0, 0, 40, 24)
            .action("click"),
    );
    m.add(
        OFFICE,
        OFFICE_FILE,
        OFFICE_OPEN,
        Obj::new(Role::MenuItem).name("Open...").action("click"),
    );
    m
}
