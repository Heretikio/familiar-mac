//! Reading the tree (package 1): the AX attributes the engine asks for,
//! answered from AT-SPI (`Accessible`, `Component`, `Text`, `Value`,
//! `Selection`, `Action`), plus the app element, pids and window ids. The
//! mapping table is LINUX-VIABILITY 4.3; the spike rules (LINUX-SPIKES
//! spike 2) apply: top-level windows are the application's direct children
//! whatever their role (GTK 4.22 windows are `filler`), and a nameless item
//! takes its name from its `labelled-by` relation (GTK4 menu items).
//!
//! One element read costs a handful of D-Bus calls (`GetRole`, `GetState`,
//! `Properties.GetAll` on `Accessible`, `GetInterfaces`, and what the asked
//! attributes need: `GetExtents`, `GetChildren`, text and value reads);
//! each is made at most once per [`attrs`] call.
//!
//! What AT-SPI cannot tell is answered as no value, never guessed:
//! `AXFocusedWindow`, `AXMainWindow`, `AXFrontmost` and
//! `AXFocusedUIElement` (ACTIVE and FOCUSED are stale in a headless
//! session, spike 2 finding 8), `AXMinimized` beyond the ICONIFIED state
//! (spike 5: minimize leaves no trace), `AXURL`, the default and cancel
//! buttons. Password fields (`password text`) never give a value, a
//! selection or a length (LINUX-VIABILITY 4.7).
//!
//! Coordinates are window-relative (`Component.GetExtents` with the WINDOW
//! coordinate type), as `AtspiAx::coord_space` says.

use std::cell::OnceCell;
use std::collections::HashMap;

use atspi::{State, StateSet};
use fm_ax_api::names::{action as act, attr as a, role as r, subrole as sr};
use fm_ax_api::{AxErr, AxValue, Pid, Rect};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::conn::REGISTRY;
use crate::roles::{self, Place};
use crate::{Conn, El, states};

pub(crate) const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
pub(crate) const COMPONENT: &str = "org.a11y.atspi.Component";
pub(crate) const TEXT: &str = "org.a11y.atspi.Text";
pub(crate) const VALUE: &str = "org.a11y.atspi.Value";
pub(crate) const ACTION: &str = "org.a11y.atspi.Action";
pub(crate) const SELECTION: &str = "org.a11y.atspi.Selection";
pub(crate) const APPLICATION: &str = "org.a11y.atspi.Application";

/// `ATSPI_COORD_TYPE_WINDOW`.
pub const COORD_WINDOW: u32 = 1;

/// `ATSPI_RELATION_LABELLED_BY`.
const RELATION_LABELLED_BY: u32 = 2;

/// The longest text read as a value; longer text is cut (the engine shows
/// far less).
pub const MAX_TEXT: i32 = 65_536;

/// The null object reference AT-SPI uses for "none".
const NULL_PATH: &str = "/org/a11y/atspi/null";

/// The check mark the Mac uses in `AXMenuItemMarkChar`.
const CHECK_MARK: &str = "\u{2713}";

/// An object reference on the wire: `(so)`.
pub type ObjRef = (String, OwnedObjectPath);

/// An element from an object reference, `None` for the null reference.
pub fn el_from(bus: &str, path: &str) -> Option<El> {
    if bus.is_empty() || path.is_empty() || path == NULL_PATH {
        None
    } else {
        Some(El::new(bus, path))
    }
}

fn el_from_ref(r: &ObjRef) -> Option<El> {
    el_from(&r.0, r.1.as_str())
}

fn v_ref(v: &Value<'_>) -> Option<El> {
    match v {
        Value::Value(inner) => v_ref(inner),
        Value::Structure(s) => match s.fields() {
            [Value::Str(b), Value::ObjectPath(p)] => el_from(b.as_str(), p.as_str()),
            [Value::Str(b), Value::Str(p)] => el_from(b.as_str(), p.as_str()),
            _ => None,
        },
        _ => None,
    }
}

fn v_str(v: &Value<'_>) -> Option<String> {
    match v {
        Value::Value(inner) => v_str(inner),
        Value::Str(s) => Some(s.to_string()),
        _ => None,
    }
}

fn v_f64(v: &Value<'_>) -> Option<f64> {
    Some(match v {
        Value::Value(inner) => return v_f64(inner),
        Value::F64(x) => *x,
        Value::I32(x) => *x as f64,
        Value::U32(x) => *x as f64,
        Value::I64(x) => *x as f64,
        Value::U64(x) => *x as f64,
        Value::I16(x) => *x as f64,
        Value::U16(x) => *x as f64,
        Value::U8(x) => *x as f64,
        _ => return None,
    })
}

fn v_i64(v: &Value<'_>) -> Option<i64> {
    match v {
        Value::Value(inner) => v_i64(inner),
        Value::I32(x) => Some(*x as i64),
        Value::U32(x) => Some(*x as i64),
        Value::I64(x) => Some(*x),
        Value::U64(x) => i64::try_from(*x).ok(),
        Value::I16(x) => Some(*x as i64),
        Value::U16(x) => Some(*x as i64),
        Value::U8(x) => Some(*x as i64),
        _ => None,
    }
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.trim().is_empty())
}

/// Errors that end a whole read: the element is gone, the app does not
/// answer, or the bus is unreachable. Anything else makes one attribute
/// empty.
fn fatal(e: AxErr) -> bool {
    matches!(
        e,
        AxErr::InvalidElement | AxErr::CannotComplete | AxErr::ApiDisabled
    )
}

/// Turns a non-fatal error into "no value".
fn soft<T>(r: Result<Option<T>, AxErr>) -> Result<Option<T>, AxErr> {
    match r {
        Err(e) if !fatal(e) => Ok(None),
        other => other,
    }
}

/// A resolved name and the label element it came from, if any.
type Label = (Option<String>, Option<El>);

/// One element being read, with every D-Bus answer fetched at most once.
pub(crate) struct Node<'a> {
    c: &'a Conn,
    el: &'a El,
    role_name: OnceCell<Result<String, AxErr>>,
    states: OnceCell<Result<StateSet, AxErr>>,
    props: OnceCell<Result<HashMap<String, OwnedValue>, AxErr>>,
    ifaces: OnceCell<Result<Vec<String>, AxErr>>,
    place: OnceCell<Result<Place, AxErr>>,
    label: OnceCell<Result<Label, AxErr>>,
    extents: OnceCell<Result<Option<Rect>, AxErr>>,
    children: OnceCell<Result<Vec<El>, AxErr>>,
}

impl<'a> Node<'a> {
    pub(crate) fn new(c: &'a Conn, el: &'a El) -> Node<'a> {
        Node {
            c,
            el,
            role_name: OnceCell::new(),
            states: OnceCell::new(),
            props: OnceCell::new(),
            ifaces: OnceCell::new(),
            place: OnceCell::new(),
            label: OnceCell::new(),
            extents: OnceCell::new(),
            children: OnceCell::new(),
        }
    }

    fn call<B, R>(&self, iface: &str, method: &str, body: &B) -> Result<R, AxErr>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
        R: serde::de::DeserializeOwned + zbus::zvariant::Type,
    {
        self.c
            .call(&self.el.bus, &self.el.path, iface, method, body)
    }

    fn prop(&self, iface: &str, name: &str) -> Result<OwnedValue, AxErr> {
        self.c.prop(&self.el.bus, &self.el.path, iface, name)
    }

    pub(crate) fn is_root(&self) -> bool {
        self.el.path.as_ref() == El::ROOT
    }

    /// The AT-SPI role name (atspi's spelling, `button` for libatspi's
    /// `push button`).
    pub(crate) fn role_name(&self) -> Result<String, AxErr> {
        self.role_name
            .get_or_init(|| {
                let n: u32 = self.call(ACCESSIBLE, "GetRole", &())?;
                match atspi::Role::try_from(n) {
                    Ok(role) => Ok(role.name().to_string()),
                    Err(_) => self.call(ACCESSIBLE, "GetRoleName", &()),
                }
            })
            .clone()
    }

    pub(crate) fn states(&self) -> Result<StateSet, AxErr> {
        *self
            .states
            .get_or_init(|| states::state_set(self.c, self.el))
    }

    /// `Accessible`'s properties in one call (`Name`, `Description`,
    /// `Parent`, `AccessibleId`, `HelpText`), one by one when the app does
    /// not answer `GetAll`.
    fn props(&self) -> Result<&HashMap<String, OwnedValue>, AxErr> {
        self.props
            .get_or_init(|| {
                match self.call::<_, HashMap<String, OwnedValue>>(
                    "org.freedesktop.DBus.Properties",
                    "GetAll",
                    &(ACCESSIBLE,),
                ) {
                    Ok(m) => Ok(m),
                    Err(e) if fatal(e) => Err(e),
                    Err(_) => {
                        let mut m = HashMap::new();
                        for n in ["Name", "Description", "Parent"] {
                            match self.prop(ACCESSIBLE, n) {
                                Ok(v) => {
                                    m.insert(n.to_string(), v);
                                }
                                Err(e) if fatal(e) => return Err(e),
                                Err(_) => {}
                            }
                        }
                        Ok(m)
                    }
                }
            })
            .as_ref()
            .map_err(|e| *e)
    }

    fn prop_str(&self, name: &str) -> Result<Option<String>, AxErr> {
        Ok(self.props()?.get(name).and_then(|v| v_str(v)))
    }

    /// The raw `Name`.
    pub(crate) fn name(&self) -> Result<Option<String>, AxErr> {
        Ok(non_empty(self.prop_str("Name")?))
    }

    pub(crate) fn parent(&self) -> Result<Option<El>, AxErr> {
        if self.is_root() {
            return Ok(None);
        }
        Ok(self.props()?.get("Parent").and_then(|v| v_ref(v)))
    }

    pub(crate) fn interfaces(&self) -> Result<&[String], AxErr> {
        self.ifaces
            .get_or_init(|| self.call(ACCESSIBLE, "GetInterfaces", &()))
            .as_deref()
            .map_err(|e| *e)
    }

    pub(crate) fn has(&self, iface: &str) -> Result<bool, AxErr> {
        Ok(self.interfaces()?.iter().any(|i| i == iface))
    }

    /// A direct child of the application is a window (spike 2 finding 1).
    pub(crate) fn top_level(&self) -> Result<bool, AxErr> {
        Ok(self.place()?.top_level)
    }

    fn place(&self) -> Result<Place, AxErr> {
        *self.place.get_or_init(|| {
            if self.is_root() {
                return Ok(Place::default());
            }
            let parent = self.parent()?;
            let top_level = parent
                .as_ref()
                .is_some_and(|p| p.bus == self.el.bus && p.path.as_ref() == El::ROOT);
            let mut in_menu_bar = false;
            if !top_level
                && self.role_name()? == "menu"
                && let Some(p) = &parent
            {
                in_menu_bar = soft(Node::new(self.c, p).role_name().map(Some))?.as_deref()
                    == Some("menu bar");
            }
            Ok(Place {
                top_level,
                in_menu_bar,
            })
        })
    }

    /// The AX role and subrole.
    pub(crate) fn ax_role(&self) -> Result<(&'static str, Option<&'static str>), AxErr> {
        if self.is_root() {
            return Ok((r::AXApplication, None));
        }
        let name = self.role_name()?;
        let set = self.states()?;
        let place = self.place()?;
        Ok(roles::ax_role_in(&name, set, place).unwrap_or((r::AXUnknown, None)))
    }

    fn password(&self) -> Result<bool, AxErr> {
        Ok(!self.is_root() && roles::is_password(&self.role_name()?))
    }

    /// The name, through `labelled-by` when the element has none of its
    /// own (spike 2 finding 2), and the label element.
    fn label(&self) -> Result<Label, AxErr> {
        self.label
            .get_or_init(|| {
                if let Some(n) = self.name()? {
                    return Ok((Some(n), None));
                }
                if self.is_root() {
                    return Ok((None, None));
                }
                let rels: Vec<(u32, Vec<ObjRef>)> =
                    match self.call(ACCESSIBLE, "GetRelationSet", &()) {
                        Ok(v) => v,
                        Err(e) if fatal(e) => return Err(e),
                        Err(_) => return Ok((None, None)),
                    };
                let Some(target) = rels
                    .iter()
                    .filter(|(kind, _)| *kind == RELATION_LABELLED_BY)
                    .flat_map(|(_, t)| t.iter())
                    .find_map(el_from_ref)
                else {
                    return Ok((None, None));
                };
                let t = Node::new(self.c, &target);
                let mut text = soft(t.name())?;
                if text.is_none() && soft(t.has(TEXT).map(Some))?.unwrap_or(false) {
                    text = non_empty(soft(t.text_content())?);
                }
                Ok((text, Some(target)))
            })
            .clone()
    }

    /// The whole text of a `Text` element, cut at [`MAX_TEXT`] characters.
    fn text_content(&self) -> Result<Option<String>, AxErr> {
        let count = self
            .prop(TEXT, "CharacterCount")
            .ok()
            .and_then(|v| v_i64(&v))
            .unwrap_or(-1);
        let end = if count < 0 {
            -1
        } else {
            count.min(MAX_TEXT as i64) as i32
        };
        let s: String = self.call(TEXT, "GetText", &(0i32, end))?;
        Ok(Some(s))
    }

    fn extents(&self) -> Result<Option<Rect>, AxErr> {
        *self.extents.get_or_init(|| {
            if self.is_root() || !self.has(COMPONENT)? {
                return Ok(None);
            }
            let (x, y, w, h): (i32, i32, i32, i32) =
                self.call(COMPONENT, "GetExtents", &(COORD_WINDOW,))?;
            if w < 0 || h < 0 {
                return Ok(None);
            }
            Ok(Some(Rect::new(x as f64, y as f64, w as f64, h as f64)))
        })
    }

    pub(crate) fn children(&self) -> Result<Vec<El>, AxErr> {
        self.children
            .get_or_init(|| {
                let refs: Vec<ObjRef> = self.call(ACCESSIBLE, "GetChildren", &())?;
                Ok(refs.iter().filter_map(el_from_ref).collect())
            })
            .clone()
    }

    fn text_selection(&self) -> Result<Option<(i32, i32)>, AxErr> {
        let n: i32 = self.call(TEXT, "GetNSelections", &())?;
        if n <= 0 {
            return Ok(None);
        }
        let (s, e): (i32, i32) = self.call(TEXT, "GetSelection", &(0i32,))?;
        Ok((e > s).then_some((s, e)))
    }

    fn value_prop(&self, name: &str) -> Result<Option<f64>, AxErr> {
        if !self.has(VALUE)? {
            return Ok(None);
        }
        Ok(v_f64(&*self.prop(VALUE, name)?))
    }

    /// The element's top-level window (itself when it is one).
    fn window(&self) -> Result<Option<El>, AxErr> {
        if self.is_root() {
            return Ok(None);
        }
        let mut cur = self.el.clone();
        for _ in 0..256 {
            let n = Node::new(self.c, &cur);
            let Some(p) = n.parent()? else {
                return Ok(None);
            };
            if p.bus == cur.bus && p.path.as_ref() == El::ROOT {
                return Ok(Some(cur));
            }
            cur = p;
        }
        Ok(None)
    }

    /// The first `menu bar` inside the app's windows, a few levels down
    /// (LibreOffice has one; GNOME apps have none).
    fn menu_bar(&self) -> Result<Option<El>, AxErr> {
        let mut level = self.children()?;
        for _ in 0..4 {
            let mut next = Vec::new();
            for el in &level {
                let n = Node::new(self.c, el);
                match soft(n.role_name().map(Some))? {
                    Some(name) if name == "menu bar" => return Ok(Some(el.clone())),
                    _ => {}
                }
                if next.len() < 400 {
                    next.extend(soft(n.children().map(Some))?.unwrap_or_default());
                }
            }
            level = next;
        }
        Ok(None)
    }

    fn attributes(&self) -> Result<HashMap<String, String>, AxErr> {
        self.call(ACCESSIBLE, "GetAttributes", &())
    }

    /// The AX value: on or off for toggles, the number for ranges, the
    /// text for text; never for a password field.
    fn ax_value(&self) -> Result<Option<AxValue<El>>, AxErr> {
        if self.is_root() || self.password()? {
            return Ok(None);
        }
        let name = self.role_name()?;
        if roles::checkable(&name) {
            return Ok(Some(AxValue::Int(states::check_value(self.states()?))));
        }
        let (role, _) = self.ax_role()?;
        // A container's text holds one U+FFFC per embedded child (Gecko web
        // areas, tabs, GTK labels with links): not text a person sees. An
        // editable field keeps its text as is, so offsets stay true.
        let shown = |t: Option<String>| -> Result<Option<String>, AxErr> {
            if self.states()?.contains(State::Editable) {
                return Ok(t);
            }
            Ok(t.and_then(|t| without_embedded(&t)))
        };
        if role == r::AXStaticText {
            if self.has(TEXT)?
                && let Some(t) = non_empty(shown(soft(self.text_content())?)?)
            {
                return Ok(Some(AxValue::Str(t)));
            }
            return Ok(self.label()?.0.map(AxValue::Str));
        }
        if self.has(VALUE)?
            && let Some(v) = soft(self.value_prop("CurrentValue"))?
        {
            return Ok(Some(AxValue::Float(v)));
        }
        if self.has(TEXT)? {
            return Ok(shown(soft(self.text_content())?)?.map(AxValue::Str));
        }
        Ok(None)
    }

    /// One attribute: `Err(AttributeUnsupported)` for a name this backend
    /// never answers, `Ok(None)` for one it answers without a value here.
    pub(crate) fn value(&self, name: &str) -> Result<Option<AxValue<El>>, AxErr> {
        if self.el.is_none() {
            return Err(AxErr::InvalidElement);
        }
        let root = self.is_root();
        let str_v = |s: Option<String>| s.map(AxValue::Str);
        let bool_v = |b: Option<bool>| b.map(AxValue::Bool);
        let els = |l: Vec<El>| AxValue::List(l.into_iter().map(AxValue::El).collect());
        Ok(match name {
            a::AXRole => Some(AxValue::Str(self.ax_role()?.0.to_string())),
            a::AXSubrole => self.ax_role()?.1.map(|s| AxValue::Str(s.to_string())),
            a::AXRoleDescription => {
                if root {
                    Some(AxValue::Str("application".into()))
                } else {
                    Some(AxValue::Str(self.role_name()?))
                }
            }
            a::AXTitle => {
                if self.ax_role()?.0 == r::AXStaticText {
                    None
                } else {
                    str_v(self.label()?.0)
                }
            }
            a::AXTitleUIElement => self.label()?.1.map(AxValue::El),
            a::AXDescription => str_v(non_empty(self.prop_str("Description")?)),
            a::AXHelp => str_v(non_empty(self.prop_str("HelpText")?)),
            a::AXIdentifier => str_v(non_empty(self.prop_str("AccessibleId")?)),
            a::AXPlaceholderValue => {
                if root || !self.states()?.contains(State::Editable) {
                    None
                } else {
                    soft(self.attributes().map(Some))?
                        .and_then(|m| non_empty(m.get("placeholder-text").cloned()))
                        .map(AxValue::Str)
                }
            }
            a::AXValue => self.ax_value()?,
            a::AXEnabled => {
                if root {
                    Some(AxValue::Bool(true))
                } else {
                    Some(AxValue::Bool(states::enabled(self.states()?)))
                }
            }
            a::AXFocused => {
                if root {
                    None
                } else {
                    Some(AxValue::Bool(self.states()?.contains(State::Focused)))
                }
            }
            a::AXSelected => {
                if root {
                    None
                } else {
                    bool_v(states::selected(self.states()?))
                }
            }
            a::AXExpanded => {
                if root {
                    None
                } else {
                    bool_v(states::expanded(self.states()?))
                }
            }
            a::AXDisclosing => {
                if root || self.ax_role()?.1 != Some(sr::AXOutlineRow) {
                    None
                } else {
                    bool_v(states::expanded(self.states()?))
                }
            }
            a::AXFrame => self.extents()?.map(AxValue::Rect),
            a::AXPosition => self.extents()?.map(|f| AxValue::Point(f.x, f.y)),
            a::AXSize => self.extents()?.map(|f| AxValue::Size(f.w, f.h)),
            a::AXChildren | a::AXVisibleChildren => Some(els(self.children()?)),
            a::AXParent => {
                if root {
                    return Err(AxErr::AttributeUnsupported);
                }
                self.parent()?.map(AxValue::El)
            }
            a::AXWindows => {
                if !root {
                    return Err(AxErr::AttributeUnsupported);
                }
                Some(els(self.children()?))
            }
            a::AXMenuBar => {
                if !root {
                    return Err(AxErr::AttributeUnsupported);
                }
                crate::menus::menu_bar(self.c, &self.el.bus, self.menu_bar()?).map(AxValue::El)
            }
            a::AXCloseButton | a::AXZoomButton | a::AXMinimizeButton => {
                if root || !self.top_level()? {
                    None
                } else {
                    soft(crate::menus::window_button(self.c, self.el, name))?.map(AxValue::El)
                }
            }
            a::AXWindow | a::AXTopLevelUIElement => self.window()?.map(AxValue::El),
            a::AXMinimized => {
                if root || !self.top_level()? {
                    None
                } else {
                    Some(AxValue::Bool(self.states()?.contains(State::Iconified)))
                }
            }
            a::AXModal => {
                if root || !self.top_level()? {
                    None
                } else {
                    Some(AxValue::Bool(self.states()?.contains(State::Modal)))
                }
            }
            a::AXNumberOfCharacters => {
                if root || self.password()? || !self.has(TEXT)? {
                    None
                } else {
                    v_i64(&*self.prop(TEXT, "CharacterCount")?).map(AxValue::Int)
                }
            }
            a::AXSelectedText => {
                if root || self.password()? || !self.has(TEXT)? {
                    None
                } else {
                    match self.text_selection()? {
                        Some((s, e)) => Some(AxValue::Str(self.call(TEXT, "GetText", &(s, e))?)),
                        None => Some(AxValue::Str(String::new())),
                    }
                }
            }
            a::AXSelectedTextRange => {
                if root || self.password()? || !self.has(TEXT)? {
                    None
                } else {
                    match self.text_selection()? {
                        Some((s, e)) => Some(AxValue::Range(s as i64, (e - s) as i64)),
                        None => v_i64(&*self.prop(TEXT, "CaretOffset")?)
                            .filter(|c| *c >= 0)
                            .map(|c| AxValue::Range(c, 0)),
                    }
                }
            }
            a::AXMinValue => self.value_prop("MinimumValue")?.map(AxValue::Float),
            a::AXMaxValue => self.value_prop("MaximumValue")?.map(AxValue::Float),
            a::AXValueIncrement => self.value_prop("MinimumIncrement")?.map(AxValue::Float),
            a::AXSelectedChildren => {
                if !self.has(SELECTION)? {
                    None
                } else {
                    let n = v_i64(&*self.prop(SELECTION, "NSelectedChildren")?).unwrap_or(0);
                    let mut out = Vec::new();
                    for i in 0..n.clamp(0, 1000) as i32 {
                        let r: ObjRef = self.call(SELECTION, "GetSelectedChild", &(i,))?;
                        out.extend(el_from_ref(&r));
                    }
                    Some(els(out))
                }
            }
            a::AXIndex => {
                if root {
                    None
                } else {
                    let i: i32 = self.call(ACCESSIBLE, "GetIndexInParent", &())?;
                    (i >= 0).then_some(AxValue::Int(i as i64))
                }
            }
            a::AXMenuItemMarkChar => {
                if root {
                    None
                } else {
                    let n = self.role_name()?;
                    (matches!(n.as_str(), "check menu item" | "radio menu item")
                        && self.states()?.contains(State::Checked))
                    .then(|| AxValue::Str(CHECK_MARK.into()))
                }
            }
            a::AXHidden => root.then_some(AxValue::Bool(false)),
            // Unknown unless proven (spike 2 finding 8), or not in AT-SPI.
            a::AXFocusedWindow
            | a::AXMainWindow
            | a::AXFrontmost
            | a::AXFocusedUIElement
            | a::AXMain
            | a::AXURL
            | a::AXDefaultButton
            | a::AXCancelButton
            | a::AXDisclosureLevel
            | a::AXRows
            | a::AXVisibleRows
            | a::AXSelectedRows
            | a::AXMenuItemCmdChar
            | a::AXMenuItemCmdModifiers
            | a::AXMenuItemCmdVirtualKey
            | a::AXMenuItemCmdGlyph
            | a::AXFullScreen
            | a::AXFullScreenButton => None,
            _ => return Err(AxErr::AttributeUnsupported),
        })
    }

    /// The names this element answers.
    fn names(&self) -> Result<Vec<String>, AxErr> {
        let mut out: Vec<&'static str> = vec![
            a::AXRole,
            a::AXSubrole,
            a::AXRoleDescription,
            a::AXTitle,
            a::AXDescription,
            a::AXHelp,
            a::AXIdentifier,
            a::AXEnabled,
            a::AXChildren,
        ];
        if self.is_root() {
            out.extend([a::AXWindows, a::AXMenuBar]);
            return Ok(out.into_iter().map(String::from).collect());
        }
        out.extend([
            a::AXParent,
            a::AXFocused,
            a::AXWindow,
            a::AXTopLevelUIElement,
        ]);
        let set = self.states()?;
        if states::selected(set).is_some() {
            out.push(a::AXSelected);
        }
        if states::expanded(set).is_some() {
            out.push(a::AXExpanded);
        }
        if self.top_level()? {
            out.extend([
                a::AXMinimized,
                a::AXModal,
                a::AXCloseButton,
                a::AXZoomButton,
                a::AXMinimizeButton,
            ]);
        }
        if self.has(COMPONENT)? {
            out.extend([a::AXFrame, a::AXPosition, a::AXSize]);
        }
        let name = self.role_name()?;
        if roles::checkable(&name) {
            out.push(a::AXValue);
        }
        if self.has(VALUE)? {
            out.extend([
                a::AXValue,
                a::AXMinValue,
                a::AXMaxValue,
                a::AXValueIncrement,
            ]);
        }
        if self.has(TEXT)? {
            out.push(a::AXValue);
            if !roles::is_password(&name) {
                out.extend([
                    a::AXNumberOfCharacters,
                    a::AXSelectedText,
                    a::AXSelectedTextRange,
                ]);
            }
            if set.contains(State::Editable) {
                out.push(a::AXPlaceholderValue);
            }
        }
        if self.has(SELECTION)? {
            out.push(a::AXSelectedChildren);
        }
        let mut seen = Vec::new();
        for n in out {
            if !seen.contains(&n) {
                seen.push(n);
            }
        }
        Ok(seen.into_iter().map(String::from).collect())
    }
}

/// Text without the object replacement characters (U+FFFC) that stand for
/// embedded children, trimmed; `None` when nothing else is left.
pub fn without_embedded(t: &str) -> Option<String> {
    if !t.contains('\u{FFFC}') {
        return Some(t.to_string());
    }
    let s: String = t.chars().filter(|c| *c != '\u{FFFC}').collect();
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// The accessibility bus is reachable (Linux has no grant; DESIGN's
/// `trusted` becomes "the bus answers"): the registry lists its apps.
pub fn trusted(c: &Conn) -> bool {
    apps(c).is_ok()
}

/// The application roots the registry lists.
pub fn apps(c: &Conn) -> Result<Vec<El>, AxErr> {
    let refs: Vec<ObjRef> = c.call(REGISTRY, El::ROOT, ACCESSIBLE, "GetChildren", &())?;
    Ok(refs.iter().filter_map(el_from_ref).collect())
}

/// The application root of `pid`, or [`El::none`] when no app on the bus
/// has that pid.
pub fn app_element(c: &Conn, pid: Pid) -> El {
    let Ok(list) = apps(c) else {
        return El::none();
    };
    list.into_iter()
        .find(|el| c.pid_of_bus(&el.bus) == Ok(pid))
        .unwrap_or_else(El::none)
}

pub fn pid_of(c: &Conn, el: &El) -> Result<Pid, AxErr> {
    if el.is_none() {
        return Err(AxErr::InvalidElement);
    }
    c.pid_of_bus(&el.bus)
}

pub fn attrs(c: &Conn, el: &El, names: &[&'static str]) -> Result<Vec<Option<AxValue<El>>>, AxErr> {
    if el.is_none() {
        return Err(AxErr::InvalidElement);
    }
    if crate::menus::is_synthetic(el) {
        return names
            .iter()
            .map(|n| crate::menus::value(c, el, n))
            .collect();
    }
    let node = Node::new(c, el);
    // The element must exist: its role is the first thing every read needs.
    if !node.is_root() {
        node.role_name()?;
    }
    let mut out = Vec::with_capacity(names.len());
    for n in names {
        out.push(match node.value(n) {
            Ok(v) => v,
            Err(e) if fatal(e) => return Err(e),
            Err(_) => None,
        });
    }
    Ok(out)
}

pub fn attr(c: &Conn, el: &El, name: &'static str) -> Result<Option<AxValue<El>>, AxErr> {
    if crate::menus::is_synthetic(el) {
        return crate::menus::value(c, el, name);
    }
    Node::new(c, el).value(name)
}

pub fn attr_names(c: &Conn, el: &El) -> Result<Vec<String>, AxErr> {
    if el.is_none() {
        return Err(AxErr::InvalidElement);
    }
    if crate::menus::is_synthetic(el) {
        return Ok(crate::menus::names(el));
    }
    Node::new(c, el).names()
}

/// The AX action for an AT-SPI action name, given the element's AX role
/// (`activate` on a text field confirms it; on anything else it presses).
/// `None` for names with no AX counterpart, which include every GTK app
/// action (`win.*`, `view.*`, `window.*`, `row.*`): those reach the engine
/// only through package 2's routes.
pub fn ax_action(atspi_name: &str, ax_role: &str) -> Option<&'static str> {
    let n = atspi_name.trim().to_ascii_lowercase();
    if n.contains('.') {
        return None;
    }
    Some(match n.as_str() {
        "activate" if matches!(ax_role, r::AXTextField | r::AXComboBox) => act::AXConfirm,
        "click" | "press" | "activate" | "jump" | "toggle" | "check" | "uncheck" | "push"
        | "open" | "expand or contract" | "expand or collapse" | "switch" => act::AXPress,
        "menu" | "popup" | "show menu" | "showmenu" | "context menu" | "showcontextmenu" => {
            act::AXShowMenu
        }
        "cancel" | "dismiss" => act::AXCancel,
        "confirm" => act::AXConfirm,
        _ => return None,
    })
}

/// The element's AT-SPI action names by `DoAction` index, as the toolkit
/// names them (package 2 performs them by these names): `GetName(i)` for
/// each action `GetActions` lists. The first field of `GetActions` is not
/// used as the name: GTK4 fills it with the translated word ("Klick" in a
/// German session for `click`), and lists only enabled actions, so its
/// positions can differ from the indices `DoAction` takes. An app without
/// `GetName` keeps the `GetActions` word.
pub fn atspi_actions(c: &Conn, el: &El) -> Result<Vec<String>, AxErr> {
    if el.is_none() {
        return Err(AxErr::InvalidElement);
    }
    let list: Vec<(String, String, String)> =
        c.call(&el.bus, &el.path, ACTION, "GetActions", &())?;
    let mut out = Vec::with_capacity(list.len());
    for (i, (shown, _, _)) in list.into_iter().enumerate() {
        let name = match c.call::<_, String>(&el.bus, &el.path, ACTION, "GetName", &(i as i32,)) {
            Ok(n) if !n.trim().is_empty() => n,
            Err(e) if fatal(e) => return Err(e),
            Ok(_) | Err(_) => shown,
        };
        out.push(name);
    }
    Ok(out)
}

/// The element's actions as AX action names where a mapping exists (package
/// 2's action table is the other direction), plus `AXIncrement` and
/// `AXDecrement` for range controls with a `Value`.
pub fn action_names(c: &Conn, el: &El) -> Result<Vec<String>, AxErr> {
    if el.is_none() {
        return Err(AxErr::InvalidElement);
    }
    if crate::menus::is_synthetic(el) {
        return Ok(crate::menus::actions(el));
    }
    let node = Node::new(c, el);
    if node.is_root() {
        return Ok(Vec::new());
    }
    let (role, _) = node.ax_role()?;
    let mut out: Vec<&'static str> = Vec::new();
    if node.has(ACTION)? {
        match atspi_actions(c, el) {
            Ok(list) => {
                for n in list {
                    let x = ax_action(&n, role).or_else(|| {
                        crate::act::ROW_OPEN
                            .contains(&n.trim())
                            .then_some(act::AXPress)
                    });
                    if let Some(x) = x
                        && !out.contains(&x)
                    {
                        out.push(x);
                    }
                }
            }
            Err(e) if fatal(e) => return Err(e),
            Err(_) => {}
        }
    }
    if node.has(VALUE)?
        && matches!(role, r::AXSlider | r::AXIncrementor | r::AXScrollBar)
        && states::enabled(node.states()?)
    {
        out.extend([act::AXIncrement, act::AXDecrement]);
    }
    Ok(out.into_iter().map(String::from).collect())
}

/// The stable id of a window: a 32-bit FNV-1a hash of the app's bus name
/// and the window's object path, never 0. The same id `platform::windows`
/// lists. Unique names are not reused while the bus lives, so the id holds
/// for the window's life.
pub fn window_id_of(el: &El) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in el.bus.bytes().chain([0u8]).chain(el.path.bytes()) {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    if h == 0 { 1 } else { h }
}

/// The stable id of a window element, the same one `platform::windows`
/// lists (derived from the app's bus name and the window's object path).
/// `None` for an element that is not a top-level window.
pub fn window_id(c: &Conn, window: &El) -> Result<Option<u32>, AxErr> {
    if window.is_none() {
        return Err(AxErr::InvalidElement);
    }
    if crate::menus::is_synthetic(window) {
        return Ok(None);
    }
    let node = Node::new(c, window);
    if node.is_root() || !node.top_level()? {
        return Ok(None);
    }
    Ok(Some(window_id_of(window)))
}

/// The window-relative extents of an element (`GetExtents` with the WINDOW
/// coordinate type), `None` without a `Component`.
pub fn extents(c: &Conn, el: &El) -> Result<Option<Rect>, AxErr> {
    if crate::menus::is_synthetic(el) {
        return Ok(None);
    }
    Node::new(c, el).extents()
}

/// An element's children.
pub fn children(c: &Conn, el: &El) -> Result<Vec<El>, AxErr> {
    if crate::menus::is_synthetic(el) {
        return Ok(match crate::menus::value(c, el, a::AXChildren)? {
            Some(AxValue::List(l)) => l.into_iter().filter_map(|v| v.as_el().cloned()).collect(),
            _ => Vec::new(),
        });
    }
    Node::new(c, el).children()
}

/// An element's own `Name` (no `labelled-by`), `None` when empty.
pub fn name(c: &Conn, el: &El) -> Result<Option<String>, AxErr> {
    Node::new(c, el).name()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_object_characters_are_not_shown() {
        assert_eq!(
            without_embedded("Familiar Fixture Page\u{FFFC}").as_deref(),
            Some("Familiar Fixture Page")
        );
        assert_eq!(without_embedded("\u{FFFC}\u{FFFC}\u{FFFC}"), None);
        assert_eq!(
            without_embedded("\u{FFFC} Check me").as_deref(),
            Some("Check me")
        );
        assert_eq!(without_embedded("plain ").as_deref(), Some("plain "));
    }

    #[test]
    fn null_references_are_no_element() {
        assert_eq!(el_from(":1.4", NULL_PATH), None);
        assert_eq!(el_from("", "/a"), None);
        assert_eq!(el_from(":1.4", "/a"), Some(El::new(":1.4", "/a")));
    }

    #[test]
    fn window_ids_are_stable_and_distinct() {
        let a = El::new(":1.42", "/org/a11y/atspi/accessible/3");
        let b = El::new(":1.42", "/org/a11y/atspi/accessible/4");
        let c = El::new(":1.43", "/org/a11y/atspi/accessible/3");
        assert_eq!(window_id_of(&a), window_id_of(&a.clone()));
        assert_ne!(window_id_of(&a), window_id_of(&b));
        assert_ne!(window_id_of(&a), window_id_of(&c));
        assert_ne!(window_id_of(&a), 0);
        // The separator keeps (":1.4", "2/x") apart from (":1.42", "/x").
        assert_ne!(
            window_id_of(&El::new(":1.4", "2/x")),
            window_id_of(&El::new(":1.42", "/x"))
        );
    }

    #[test]
    fn action_names_map_to_ax_words() {
        assert_eq!(ax_action("click", r::AXButton), Some(act::AXPress));
        assert_eq!(ax_action("press", r::AXButton), Some(act::AXPress));
        assert_eq!(ax_action("toggle", r::AXCheckBox), Some(act::AXPress));
        assert_eq!(ax_action("activate", r::AXButton), Some(act::AXPress));
        assert_eq!(ax_action("activate", r::AXTextField), Some(act::AXConfirm));
        assert_eq!(ax_action("show menu", r::AXButton), Some(act::AXShowMenu));
        assert_eq!(ax_action("win.show-preferences", r::AXWindow), None);
        assert_eq!(
            ax_action("view.delete-permanently-shortcut", r::AXGroup),
            None
        );
        assert_eq!(ax_action("window.close", r::AXWindow), None);
        assert_eq!(ax_action("select", r::AXRow), None);
    }

    #[test]
    fn variant_helpers() {
        let s = Value::from("Save");
        assert_eq!(v_str(&s).as_deref(), Some("Save"));
        assert_eq!(v_f64(&Value::from(2.5f64)), Some(2.5));
        assert_eq!(v_i64(&Value::from(7i32)), Some(7));
        assert_eq!(v_i64(&Value::from("x")), None);
        let p = zbus::zvariant::ObjectPath::try_from("/org/a11y/atspi/accessible/9").unwrap();
        let st = zbus::zvariant::StructureBuilder::new()
            .add_field(":1.7")
            .add_field(p)
            .build()
            .unwrap();
        assert_eq!(
            v_ref(&Value::from(st)),
            Some(El::new(":1.7", "/org/a11y/atspi/accessible/9"))
        );
    }
}
