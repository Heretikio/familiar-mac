//! A fake AT-SPI app for package 2's tests (LINUX-PACKAGES "Tests run on
//! the Mac"): the AT-SPI interfaces the acting half calls, served with zbus
//! on a private Unix socket pair, peer to peer, plus an `org.gtk.Actions`
//! object on a second pair that stands in for the session bus. Every call
//! that changes something is written to the model's log, so a test can
//! prove what was sent and, for a refused action, that nothing was.

#![allow(dead_code)]

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

use fm_atspi_live::{Conn, El};
use zbus::blocking::Connection;
use zbus::blocking::connection::Builder;
use zbus::interface;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Signature, Value};

/// The unique name the fake app has on the accessibility bus.
pub const BUS: &str = ":1.7";

pub const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
pub const ACTION: &str = "org.a11y.atspi.Action";
pub const APPLICATION: &str = "org.a11y.atspi.Application";
pub const COMPONENT: &str = "org.a11y.atspi.Component";
pub const EDITABLE_TEXT: &str = "org.a11y.atspi.EditableText";
pub const HYPERTEXT: &str = "org.a11y.atspi.Hypertext";
pub const SELECTION: &str = "org.a11y.atspi.Selection";
pub const TEXT: &str = "org.a11y.atspi.Text";
pub const VALUE: &str = "org.a11y.atspi.Value";

/// AT-SPI state bits.
pub const CHECKED: u32 = 4;
pub const EDITABLE: u32 = 7;
pub const ENABLED: u32 = 8;
pub const FOCUSABLE: u32 = 11;
pub const FOCUSED: u32 = 12;
pub const SELECTED: u32 = 23;
pub const CHECKABLE: u32 = 41;

pub fn bit(s: u32) -> u64 {
    1u64 << s
}

/// One accessible object.
#[derive(Debug, Clone, Default)]
pub struct Node {
    pub role: String,
    pub name: String,
    pub states: u64,
    pub ifaces: Vec<&'static str>,
    pub actions: Vec<String>,
    /// What `GetActions` shows in place of each name, when set (GTK4
    /// translates it: "Klick" for `click`); `GetName` answers the name.
    pub shown_actions: Vec<String>,
    pub text: String,
    pub caret: i32,
    pub selection: Option<(i32, i32)>,
    pub value: f64,
    pub min: f64,
    pub max: f64,
    pub inc: f64,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    /// Window-relative x, y, w, h.
    pub extents: (i32, i32, i32, i32),
    /// Gecko: `EditableText` answers true and changes nothing.
    pub dead_editable: bool,
    /// GTK4: `GrabFocus` fails with an error.
    pub grab_focus_fails: bool,
    /// Settings: `SelectChild` selects the next row instead.
    pub selects_wrong_row: bool,
    /// Hypertext: character offset to the node it embeds.
    pub links: Vec<(i32, usize)>,
}

/// The whole fake app.
#[derive(Debug, Default)]
pub struct Model {
    pub nodes: Vec<Node>,
    pub toolkit: String,
    pub log: Vec<String>,
}

pub type Shared = Arc<Mutex<Model>>;

pub fn path_of(i: usize) -> String {
    if i == 0 {
        El::ROOT.to_string()
    } else {
        format!("/org/a11y/atspi/accessible/{i}")
    }
}

pub fn el(i: usize) -> El {
    El::new(BUS, path_of(i))
}

fn obj(i: Option<usize>) -> (String, OwnedObjectPath) {
    let p = match i {
        Some(i) => path_of(i),
        None => "/org/a11y/atspi/null".to_string(),
    };
    (BUS.to_string(), ObjectPath::try_from(p).unwrap().into())
}

fn link_path(i: usize) -> String {
    format!("/org/a11y/atspi/accessible/link{i}")
}

fn char_slice(s: &str, start: i32, end: i32) -> String {
    let n = s.chars().count() as i32;
    let end = if end < 0 || end > n { n } else { end };
    let start = start.clamp(0, end);
    s.chars()
        .skip(start as usize)
        .take((end - start) as usize)
        .collect()
}

struct Accessible(Shared, usize);
struct Action(Shared, usize);
struct Text(Shared, usize);
struct Editable(Shared, usize);
struct ValueIface(Shared, usize);
struct Selection(Shared, usize);
struct Component(Shared, usize);
struct Application(Shared);
struct Hypertext(Shared, usize);
struct Hyperlink(usize);

impl Accessible {
    fn with<R>(&self, f: impl FnOnce(&Node) -> R) -> R {
        f(&self.0.lock().unwrap().nodes[self.1])
    }
}

#[interface(name = "org.a11y.atspi.Accessible")]
impl Accessible {
    fn get_role_name(&self) -> String {
        self.with(|n| n.role.clone())
    }
    fn get_state(&self) -> Vec<u32> {
        self.with(|n| vec![n.states as u32, (n.states >> 32) as u32])
    }
    fn get_interfaces(&self) -> Vec<String> {
        self.with(|n| n.ifaces.iter().map(|s| s.to_string()).collect())
    }
    fn get_index_in_parent(&self) -> i32 {
        let m = self.0.lock().unwrap();
        match m.nodes[self.1].parent {
            Some(p) => m.nodes[p]
                .children
                .iter()
                .position(|c| *c == self.1)
                .map_or(-1, |i| i as i32),
            None => -1,
        }
    }
    fn get_children(&self) -> Vec<(String, OwnedObjectPath)> {
        self.with(|n| n.children.iter().map(|c| obj(Some(*c))).collect())
    }
    #[zbus(property)]
    fn parent(&self) -> (String, OwnedObjectPath) {
        self.with(|n| obj(n.parent))
    }
    #[zbus(property)]
    fn name(&self) -> String {
        self.with(|n| n.name.clone())
    }
}

#[interface(name = "org.a11y.atspi.Action")]
impl Action {
    fn get_actions(&self) -> Vec<(String, String, String)> {
        let m = self.0.lock().unwrap();
        let n = &m.nodes[self.1];
        n.actions
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let shown = n.shown_actions.get(i).unwrap_or(a);
                (shown.clone(), String::new(), String::new())
            })
            .collect()
    }
    fn get_name(&self, index: i32) -> zbus::fdo::Result<String> {
        let m = self.0.lock().unwrap();
        usize::try_from(index)
            .ok()
            .and_then(|i| m.nodes[self.1].actions.get(i).cloned())
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs(format!("no action {index}")))
    }
    fn do_action(&self, index: i32) -> bool {
        let mut m = self.0.lock().unwrap();
        let Some(name) = m.nodes[self.1].actions.get(index as usize).cloned() else {
            return false;
        };
        m.log.push(format!("DoAction {} {name}", self.1));
        let n = &mut m.nodes[self.1];
        if (n.states & bit(CHECKABLE)) != 0 && matches!(name.as_str(), "click" | "toggle") {
            n.states ^= bit(CHECKED);
        }
        true
    }
    #[zbus(property, name = "NActions")]
    fn n_actions(&self) -> i32 {
        self.0.lock().unwrap().nodes[self.1].actions.len() as i32
    }
}

#[interface(name = "org.a11y.atspi.Text")]
impl Text {
    fn get_text(&self, start: i32, end: i32) -> String {
        let m = self.0.lock().unwrap();
        char_slice(&m.nodes[self.1].text, start, end)
    }
    fn set_caret_offset(&self, offset: i32) -> bool {
        let mut m = self.0.lock().unwrap();
        m.log.push(format!("SetCaretOffset {} {offset}", self.1));
        let n = &mut m.nodes[self.1];
        n.caret = offset;
        n.selection = None;
        true
    }
    fn get_n_selections(&self) -> i32 {
        i32::from(self.0.lock().unwrap().nodes[self.1].selection.is_some())
    }
    fn get_selection(&self, _num: i32) -> (i32, i32) {
        self.0.lock().unwrap().nodes[self.1]
            .selection
            .unwrap_or((0, 0))
    }
    fn set_selection(&self, _num: i32, start: i32, end: i32) -> bool {
        let mut m = self.0.lock().unwrap();
        m.log.push(format!("SetSelection {} {start} {end}", self.1));
        m.nodes[self.1].selection = Some((start, end));
        true
    }
    fn add_selection(&self, start: i32, end: i32) -> bool {
        let mut m = self.0.lock().unwrap();
        m.log.push(format!("AddSelection {} {start} {end}", self.1));
        m.nodes[self.1].selection = Some((start, end));
        true
    }
    fn get_range_extents(&self, start: i32, end: i32, coord: u32) -> (i32, i32, i32, i32) {
        let m = self.0.lock().unwrap();
        let (x, y, _, h) = m.nodes[self.1].extents;
        // Coordinate type 1 (window) only; 8 points per character.
        assert_eq!(coord, 1, "window coordinates");
        (x + 8 * start, y, 8 * (end - start), h)
    }
    #[zbus(property)]
    fn caret_offset(&self) -> i32 {
        self.0.lock().unwrap().nodes[self.1].caret
    }
    #[zbus(property)]
    fn character_count(&self) -> i32 {
        self.0.lock().unwrap().nodes[self.1].text.chars().count() as i32
    }
}

#[interface(name = "org.a11y.atspi.EditableText")]
impl Editable {
    fn set_text_contents(&self, text: String) -> bool {
        let mut m = self.0.lock().unwrap();
        m.log.push(format!("SetTextContents {} {text}", self.1));
        let n = &mut m.nodes[self.1];
        if !n.dead_editable {
            n.text = text;
        }
        true
    }
    fn insert_text(&self, pos: i32, text: String, len: i32) -> bool {
        let mut m = self.0.lock().unwrap();
        m.log
            .push(format!("InsertText {} {pos} {text} {len}", self.1));
        let n = &mut m.nodes[self.1];
        if n.dead_editable {
            return true;
        }
        assert_eq!(len as usize, text.chars().count(), "length in characters");
        let head = char_slice(&n.text, 0, pos);
        let tail = char_slice(&n.text, pos, -1);
        n.text = format!("{head}{text}{tail}");
        n.caret = pos + len;
        true
    }
    fn delete_text(&self, start: i32, end: i32) -> bool {
        let mut m = self.0.lock().unwrap();
        m.log.push(format!("DeleteText {} {start} {end}", self.1));
        let n = &mut m.nodes[self.1];
        if n.dead_editable {
            return true;
        }
        let head = char_slice(&n.text, 0, start);
        let tail = char_slice(&n.text, end, -1);
        n.text = format!("{head}{tail}");
        n.selection = None;
        n.caret = start;
        true
    }
}

#[interface(name = "org.a11y.atspi.Value")]
impl ValueIface {
    #[zbus(property)]
    fn current_value(&self) -> f64 {
        self.0.lock().unwrap().nodes[self.1].value
    }
    #[zbus(property)]
    fn set_current_value(&mut self, v: f64) {
        let mut m = self.0.lock().unwrap();
        m.log.push(format!("CurrentValue {} {v}", self.1));
        m.nodes[self.1].value = v;
    }
    #[zbus(property)]
    fn minimum_value(&self) -> f64 {
        self.0.lock().unwrap().nodes[self.1].min
    }
    #[zbus(property)]
    fn maximum_value(&self) -> f64 {
        self.0.lock().unwrap().nodes[self.1].max
    }
    #[zbus(property)]
    fn minimum_increment(&self) -> f64 {
        self.0.lock().unwrap().nodes[self.1].inc
    }
}

impl Selection {
    fn child(&self, m: &Model, i: i32) -> Option<usize> {
        m.nodes[self.1].children.get(i as usize).copied()
    }
}

#[interface(name = "org.a11y.atspi.Selection")]
impl Selection {
    fn select_child(&self, i: i32) -> bool {
        let mut m = self.0.lock().unwrap();
        m.log.push(format!("SelectChild {} {i}", self.1));
        let wrong = m.nodes[self.1].selects_wrong_row;
        let i = if wrong { i + 1 } else { i };
        let Some(c) = self.child(&m, i) else {
            return wrong;
        };
        for k in m.nodes[self.1].children.clone() {
            m.nodes[k].states &= !bit(SELECTED);
        }
        m.nodes[c].states |= bit(SELECTED);
        true
    }
    fn deselect_child(&self, i: i32) -> bool {
        let mut m = self.0.lock().unwrap();
        m.log.push(format!("DeselectChild {} {i}", self.1));
        let Some(c) = self.child(&m, i) else {
            return false;
        };
        m.nodes[c].states &= !bit(SELECTED);
        true
    }
    fn clear_selection(&self) -> bool {
        let mut m = self.0.lock().unwrap();
        m.log.push(format!("ClearSelection {}", self.1));
        for k in m.nodes[self.1].children.clone() {
            m.nodes[k].states &= !bit(SELECTED);
        }
        true
    }
    fn is_child_selected(&self, i: i32) -> bool {
        let m = self.0.lock().unwrap();
        self.child(&m, i)
            .is_some_and(|c| m.nodes[c].states & bit(SELECTED) != 0)
    }
    #[zbus(property, name = "NSelectedChildren")]
    fn n_selected_children(&self) -> i32 {
        let m = self.0.lock().unwrap();
        m.nodes[self.1]
            .children
            .iter()
            .filter(|c| m.nodes[**c].states & bit(SELECTED) != 0)
            .count() as i32
    }
}

#[interface(name = "org.a11y.atspi.Component")]
impl Component {
    fn get_accessible_at_point(&self, x: i32, y: i32, coord: u32) -> (String, OwnedObjectPath) {
        assert_eq!(coord, 1, "window coordinates");
        let m = self.0.lock().unwrap();
        let hit = m.nodes[self.1].children.iter().rev().find(|c| {
            let (cx, cy, w, h) = m.nodes[**c].extents;
            x >= cx && y >= cy && x < cx + w && y < cy + h
        });
        obj(hit.copied())
    }
    fn grab_focus(&self) -> zbus::fdo::Result<bool> {
        let mut m = self.0.lock().unwrap();
        m.log.push(format!("GrabFocus {}", self.1));
        if m.nodes[self.1].grab_focus_fails {
            return Err(zbus::fdo::Error::Failed("cannot grab focus".into()));
        }
        m.nodes[self.1].states |= bit(FOCUSED);
        Ok(true)
    }
    fn scroll_to(&self, kind: u32) -> bool {
        let mut m = self.0.lock().unwrap();
        m.log.push(format!("ScrollTo {} {kind}", self.1));
        true
    }
    fn get_extents(&self, _coord: u32) -> (i32, i32, i32, i32) {
        self.0.lock().unwrap().nodes[self.1].extents
    }
}

#[interface(name = "org.a11y.atspi.Application")]
impl Application {
    #[zbus(property)]
    fn toolkit_name(&self) -> String {
        self.0.lock().unwrap().toolkit.clone()
    }
}

#[interface(name = "org.a11y.atspi.Hypertext")]
impl Hypertext {
    fn get_n_links(&self) -> i32 {
        self.0.lock().unwrap().nodes[self.1].links.len() as i32
    }
    fn get_link_index(&self, offset: i32) -> i32 {
        let m = self.0.lock().unwrap();
        m.nodes[self.1]
            .links
            .iter()
            .position(|(o, _)| *o == offset)
            .map_or(-1, |i| i as i32)
    }
    fn get_link(&self, i: i32) -> (String, OwnedObjectPath) {
        let m = self.0.lock().unwrap();
        let target = m.nodes[self.1].links[i as usize].1;
        (
            BUS.to_string(),
            ObjectPath::try_from(link_path(target)).unwrap().into(),
        )
    }
}

#[interface(name = "org.a11y.atspi.Hyperlink")]
impl Hyperlink {
    fn get_object(&self, _i: i32) -> (String, OwnedObjectPath) {
        obj(Some(self.0))
    }
}

/// `org.gtk.Actions` of one app on the fake session bus.
pub struct GtkActions {
    /// Name, enabled, parameter type.
    pub actions: Vec<(String, bool, String)>,
    pub log: Arc<Mutex<Vec<String>>>,
}

#[interface(name = "org.gtk.Actions")]
impl GtkActions {
    fn describe_all(&self) -> HashMap<String, (bool, Signature, Vec<OwnedValue>)> {
        self.actions
            .iter()
            .map(|(n, e, p)| {
                let sig = Signature::try_from(p.as_str()).unwrap();
                (n.clone(), (*e, sig, Vec::new()))
            })
            .collect()
    }
    fn activate(
        &self,
        name: String,
        params: Vec<OwnedValue>,
        _platform: HashMap<String, OwnedValue>,
    ) {
        self.log
            .lock()
            .unwrap()
            .push(format!("Activate {name} {}", params.len()));
    }
}

/// A served fake: the backend's connection and the model behind it.
pub struct Fake {
    pub conn: Arc<Conn>,
    pub model: Shared,
    pub server: Connection,
    pub session_server: Option<Connection>,
}

impl Fake {
    pub fn log(&self) -> Vec<String> {
        self.model.lock().unwrap().log.clone()
    }

    pub fn node(&self, i: usize) -> Node {
        self.model.lock().unwrap().nodes[i].clone()
    }

    pub fn update(&self, f: impl FnOnce(&mut Model)) {
        f(&mut self.model.lock().unwrap())
    }

    /// Emits an AT-SPI event signal from node `i`.
    pub fn emit(
        &self,
        i: usize,
        iface: &str,
        member: &str,
        detail: &str,
        d1: i32,
        data: Value<'_>,
    ) {
        let props: HashMap<String, Value<'_>> = HashMap::new();
        self.server
            .emit_signal(
                None::<&str>,
                path_of(i).as_str(),
                iface,
                member,
                &(detail, d1, 0i32, data, props),
            )
            .unwrap();
    }
}

/// Nothing: served so the object server is up before `build` returns.
struct Ready;

#[interface(name = "org.familiar.Fake")]
impl Ready {}

/// A connected client and server over a socket pair, peer to peer.
fn pair() -> (Connection, Connection) {
    let (a, b) = UnixStream::pair().unwrap();
    let guid = zbus::Guid::generate();
    let server = std::thread::spawn(move || {
        // An interface served from the builder makes `build` wait until
        // the object server's dispatcher listens; objects added later
        // otherwise race the first call, which is then never answered.
        Builder::async_io_unix_stream(a)
            .server(guid)
            .unwrap()
            .p2p()
            .serve_at("/familiar/fake", Ready)
            .unwrap()
            .build()
            .unwrap()
    });
    let client = Builder::async_io_unix_stream(b).p2p().build().unwrap();
    (server.join().unwrap(), client)
}

/// Serves `model` (node 0 is the application root) and, when given, an
/// `org.gtk.Actions` object at `gtk_path` on a fake session bus.
pub fn serve(model: Model, gtk: Option<(&str, GtkActions)>) -> Fake {
    let ifaces: Vec<Vec<&'static str>> = model.nodes.iter().map(|n| n.ifaces.clone()).collect();
    let links: Vec<usize> = model
        .nodes
        .iter()
        .flat_map(|n| n.links.iter().map(|(_, t)| *t))
        .collect();
    let model: Shared = Arc::new(Mutex::new(model));
    let (server, client) = pair();
    {
        let os = server.object_server();
        for (i, list) in ifaces.iter().enumerate() {
            let p = path_of(i);
            let s = || model.clone();
            os.at(p.as_str(), Accessible(s(), i)).unwrap();
            for iface in list {
                match *iface {
                    ACTION => os.at(p.as_str(), Action(s(), i)).unwrap(),
                    TEXT => os.at(p.as_str(), Text(s(), i)).unwrap(),
                    EDITABLE_TEXT => os.at(p.as_str(), Editable(s(), i)).unwrap(),
                    VALUE => os.at(p.as_str(), ValueIface(s(), i)).unwrap(),
                    SELECTION => os.at(p.as_str(), Selection(s(), i)).unwrap(),
                    COMPONENT => os.at(p.as_str(), Component(s(), i)).unwrap(),
                    APPLICATION => os.at(p.as_str(), Application(s())).unwrap(),
                    HYPERTEXT => os.at(p.as_str(), Hypertext(s(), i)).unwrap(),
                    _ => true,
                };
            }
        }
        for t in links {
            os.at(link_path(t).as_str(), Hyperlink(t)).unwrap();
        }
    }
    let (session_server, session) = match gtk {
        Some((path, actions)) => {
            let (srv, cli) = pair();
            srv.object_server().at(path, actions).unwrap();
            (Some(srv), Some(cli))
        }
        None => (None, None),
    };
    Fake {
        conn: Arc::new(Conn::from_connections(client, session)),
        model,
        server,
        session_server,
    }
}

/// A node with the Accessible interface and `role`.
pub fn node(role: &str, ifaces: &[&'static str]) -> Node {
    let mut v = vec![ACCESSIBLE];
    v.extend_from_slice(ifaces);
    Node {
        role: role.to_string(),
        ifaces: v,
        states: bit(ENABLED),
        ..Node::default()
    }
}

/// Appends `n` under `parent` and answers its index.
pub fn add(m: &mut Model, parent: usize, mut n: Node) -> usize {
    let i = m.nodes.len();
    n.parent = Some(parent);
    m.nodes.push(n);
    m.nodes[parent].children.push(i);
    i
}

/// Indexes of the form fixture's nodes.
pub struct Form {
    pub window: usize,
    pub button: usize,
    pub check: usize,
    pub entry: usize,
    pub password: usize,
    pub slider: usize,
    pub list: usize,
    pub rows: [usize; 3],
    pub doc: usize,
    pub link_target: usize,
}

/// A GTK4 app shaped like package 5's fixture form (LINUX-PACKAGES
/// package 5): a `filler` top-level with the GTK window actions and two
/// app actions (one destructive-named), a button, a check box, an entry,
/// a password entry, a slider, a list of three rows and a document with
/// one embedded link.
pub fn form(toolkit: &str) -> (Model, Form) {
    let mut m = Model {
        toolkit: toolkit.to_string(),
        ..Model::default()
    };
    m.nodes.push(node("application", &[APPLICATION]));
    let mut w = node("filler", &[ACTION, COMPONENT]);
    w.actions = [
        "window.close",
        "window.minimize",
        "window.toggle-maximized",
        "win.show-preferences",
        "view.move-to-trash",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    w.extents = (0, 0, 800, 600);
    let window = add(&mut m, 0, w);
    let mut b = node("push button", &[ACTION, COMPONENT]);
    b.name = "Save".into();
    b.actions = vec!["click".into()];
    b.extents = (10, 10, 100, 30);
    let button = add(&mut m, window, b);
    let mut c = node("check box", &[ACTION, COMPONENT]);
    c.actions = vec!["click".into()];
    c.states |= bit(CHECKABLE);
    c.extents = (10, 50, 100, 30);
    let check = add(&mut m, window, c);
    let mut e = node("text", &[TEXT, EDITABLE_TEXT, COMPONENT]);
    e.states |= bit(EDITABLE) | bit(FOCUSABLE);
    e.text = "hello".into();
    e.caret = 5;
    e.grab_focus_fails = true;
    e.extents = (10, 90, 300, 30);
    let entry = add(&mut m, window, e);
    let mut p = node("password text", &[TEXT, EDITABLE_TEXT, COMPONENT]);
    p.states |= bit(EDITABLE) | bit(FOCUSABLE);
    p.text = "\u{2022}\u{2022}\u{2022}".into();
    p.extents = (10, 130, 300, 30);
    let password = add(&mut m, window, p);
    let mut s = node("slider", &[VALUE]);
    s.value = 5.0;
    s.min = 0.0;
    s.max = 10.0;
    s.inc = 1.0;
    let slider = add(&mut m, window, s);
    let mut l = node("list box", &[SELECTION, COMPONENT]);
    l.extents = (10, 200, 300, 120);
    let list = add(&mut m, window, l);
    let mut rows = [0; 3];
    for (k, r) in rows.iter_mut().enumerate() {
        let mut n = node("list item", &[COMPONENT]);
        n.name = format!("Row {k}");
        n.extents = (10, 200 + 40 * k as i32, 300, 40);
        *r = add(&mut m, list, n);
    }
    let mut d = node("document web", &[TEXT, HYPERTEXT]);
    d.text = "Go to \u{FFFC} now".into();
    let doc = add(&mut m, window, d);
    let mut t = node("link", &[TEXT]);
    t.text = "the page".into();
    let link_target = add(&mut m, doc, t);
    m.nodes[doc].links = vec![(6, link_target)];
    (
        m,
        Form {
            window,
            button,
            check,
            entry,
            password,
            slider,
            list,
            rows,
            doc,
            link_target,
        },
    )
}

/// A policy that refuses the action-name patterns of LINUX-SPIKES spike 2
/// (package 3 owns the real one) and records every name it was asked.
#[derive(Default)]
pub struct Patterns {
    pub asked: Mutex<Vec<String>>,
}

impl fm_atspi_live::ActionPolicy for Patterns {
    fn refused(&self, _app_id: Option<&str>, action: &str) -> bool {
        self.asked.lock().unwrap().push(action.to_string());
        [
            "delete", "trash", "format", "empty", "quit", "kill", "unmount", "eject",
        ]
        .iter()
        .any(|p| action.contains(p))
    }
}
