//! Actions (package 2): AX action names to AT-SPI `Action.DoAction` names per
//! toolkit (GTK4 `click`, `toggle`, `activate`, `select`; Gecko `press`),
//! `Value` steps for increment and decrement, and the routes for app
//! actions, tried in order (LINUX-SPIKES spikes 2, 4, 6): (a) the GTK action
//! on the window or an ancestor over AT-SPI (`win.*`, `view.*`, `window.*`),
//! (b) `org.gtk.Actions` on the session bus ([`crate::gtk_actions`]),
//! (c) a popover, marked "may have taken focus". Every write is read back:
//! many calls return success and do nothing (Firefox text, Firefox menu
//! items, `window.minimize`). Before any action is sent, `policy.refused` is
//! asked with the action's own name, and a refused action answers
//! [`AxErr::Refused`] with nothing sent.
//!
//! The second half of this file holds the small D-Bus helpers package 2's
//! modules share (one call, one property, interfaces, states, parents). They
//! talk to the bus directly, so this package's tests run against the fake
//! peer before package 1's reads land; the integrator may fold them into
//! package 1's `tree.rs` later.

use fm_ax_api::AxErr;
use fm_ax_api::names::action;
use serde::Serialize;
use serde::de::DeserializeOwned;
use zbus::zvariant::{DynamicType, OwnedObjectPath, OwnedValue, Type, Value};

use crate::gtk_actions;
use crate::{ActionPolicy, Conn, El};

/// The AT-SPI action names that carry out each AX action, most likely first
/// (compared trimmed and in lower case). It is the inverse of package 1's
/// `tree::ax_action`, so every element that lists an AX action there finds
/// its AT-SPI action here; `check` and `uncheck` (Gecko check boxes) and
/// the pick, open and step words are extra. A name that holds a dot is a
/// GTK app action (`win.close`) and never stands for a plain AX action:
/// those go through [`crate::gtk_actions`].
pub const ACTION_TABLE: &[(&str, &[&str])] = &[
    (
        action::AXPress,
        &[
            "click",
            "press",
            "activate",
            "jump",
            "toggle",
            "push",
            "open",
            "expand or contract",
            "expand or collapse",
            "switch",
            "check",
            "uncheck",
        ],
    ),
    (action::AXConfirm, &["confirm", "activate"]),
    (action::AXPick, &["select", "click", "press", "activate"]),
    (action::AXOpen, &["open"]),
    (
        action::AXShowMenu,
        &[
            "showmenu",
            "show menu",
            "menu",
            "popup",
            "context menu",
            "showcontextmenu",
        ],
    ),
    (action::AXCancel, &["cancel", "dismiss"]),
    (action::AXIncrement, &["increment", "increase"]),
    (action::AXDecrement, &["decrement", "decrease"]),
];

/// GTK actions a GTK4 list row lists for opening itself (the fixture's
/// `row.open`). A row has no plain AT-SPI action (LINUX-SPIKES spike 2
/// finding 4), so a press on a row that lists one of these runs it (route
/// (a), after the action policy); a row without one can only be selected.
pub const ROW_OPEN: &[&str] = &["row.open", "row.activate"];

/// The toolkit whose `press` comes before `click` (Firefox, Thunderbird).
pub(crate) const GECKO: &str = "Gecko";

/// The AT-SPI names for `ax` on an app of `toolkit`, in the order to try.
pub fn atspi_names_for(ax: &str, toolkit: Option<&str>) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = ACTION_TABLE
        .iter()
        .find(|(a, _)| *a == ax)
        .map(|(_, n)| n.to_vec())
        .unwrap_or_default();
    if ax == action::AXPress && toolkit == Some(GECKO) {
        names.retain(|n| *n != "press");
        names.insert(0, "press");
    }
    names
}

/// Performs `ax_action` on `el` (`AxBackend::perform`).
pub fn perform(
    c: &Conn,
    policy: &dyn ActionPolicy,
    el: &El,
    ax_action: &'static str,
) -> Result<(), AxErr> {
    if el.is_none() {
        return Err(AxErr::InvalidElement);
    }
    // A menu item or title bar button that stands for an app action.
    if let Some(r) = gtk_actions::ActionRef::from_el(el) {
        if !r.ax_actions().contains(&ax_action) {
            return Err(AxErr::ActionUnsupported);
        }
        return gtk_actions::press(c, policy, &r);
    }
    match ax_action {
        // No raising on Wayland: a window comes forward only by take-over.
        action::AXRaise => return Err(AxErr::ActionUnsupported),
        action::AXScrollToVisible => {
            // ScrollType ANYWHERE.
            let ok: bool = call(c, el, COMPONENT, "ScrollTo", &(6u32,))?;
            return if ok {
                Ok(())
            } else {
                Err(AxErr::ActionUnsupported)
            };
        }
        action::AXIncrement | action::AXDecrement if has_interface(c, el, VALUE)? => {
            return step_value(c, el, ax_action == action::AXIncrement);
        }
        _ => {}
    }
    let names = action_names_raw(c, el)?;
    let tk = toolkit(c, el);
    let row_open = || {
        (ax_action == action::AXPress)
            .then(|| {
                names
                    .iter()
                    .position(|n| ROW_OPEN.contains(&n.trim()))
                    .map(|i| (i, names[i].clone()))
            })
            .flatten()
    };
    let Some((index, name)) = atspi_names_for(ax_action, tk.as_deref())
        .into_iter()
        .find_map(|want| {
            names
                .iter()
                .position(|n| n.trim().eq_ignore_ascii_case(want))
                .map(|i| (i, names[i].clone()))
        })
        .or_else(row_open)
    else {
        return Err(AxErr::ActionUnsupported);
    };
    do_action(c, policy, el, index, &name)
}

/// Sends AT-SPI action `index` (named `name`) on `el` after the policy
/// allowed `name`. `DoAction` answering false is `ActionUnsupported`.
pub(crate) fn do_action(
    c: &Conn,
    policy: &dyn ActionPolicy,
    el: &El,
    index: usize,
    name: &str,
) -> Result<(), AxErr> {
    if policy.refused(app_id_of(c, el).as_deref(), name) {
        return Err(AxErr::Refused);
    }
    let ok: bool = call(c, el, ACTION, "DoAction", &(index as i32,))?;
    if ok {
        Ok(())
    } else {
        Err(AxErr::ActionUnsupported)
    }
}

/// The policy for writes that get none (`set_attr` toggles a check box
/// through its widget action): every app action is refused, so only the
/// table's widget actions can be sent.
pub(crate) struct WidgetOnly;

impl ActionPolicy for WidgetOnly {
    fn refused(&self, _app_id: Option<&str>, action: &str) -> bool {
        gtk_actions::is_app_action(action)
    }
}

/// One `Value` step: the minimum increment (1 when the app gives none),
/// clamped to the range, then read back. A value that did not move while
/// it could have is `ActionUnsupported`, never a silent success.
fn step_value(c: &Conn, el: &El, up: bool) -> Result<(), AxErr> {
    let cur: f64 = prop(c, el, VALUE, "CurrentValue")?;
    let min: f64 = prop(c, el, VALUE, "MinimumValue").unwrap_or(f64::MIN);
    let max: f64 = prop(c, el, VALUE, "MaximumValue").unwrap_or(f64::MAX);
    let inc: f64 = prop(c, el, VALUE, "MinimumIncrement").unwrap_or(0.0);
    let inc = if inc > 0.0 && inc.is_finite() {
        inc
    } else {
        1.0
    };
    let want = if up { cur + inc } else { cur - inc };
    let want = if max >= min {
        want.clamp(min, max)
    } else {
        want
    };
    if (want - cur).abs() < f64::EPSILON {
        // Already at the end of the range: nothing to do, and nothing done.
        return Ok(());
    }
    set_prop(c, el, VALUE, "CurrentValue", Value::from(want))?;
    let after: f64 = prop(c, el, VALUE, "CurrentValue")?;
    if (after - cur).abs() < f64::EPSILON {
        return Err(AxErr::ActionUnsupported);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// D-Bus helpers shared by package 2's modules.

pub(crate) const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
pub(crate) const ACTION: &str = "org.a11y.atspi.Action";
pub(crate) const APPLICATION: &str = "org.a11y.atspi.Application";
pub(crate) const COMPONENT: &str = "org.a11y.atspi.Component";
pub(crate) const EDITABLE_TEXT: &str = "org.a11y.atspi.EditableText";
pub(crate) const HYPERLINK: &str = "org.a11y.atspi.Hyperlink";
pub(crate) const HYPERTEXT: &str = "org.a11y.atspi.Hypertext";
pub(crate) const SELECTION: &str = "org.a11y.atspi.Selection";
pub(crate) const TEXT: &str = "org.a11y.atspi.Text";
pub(crate) const VALUE: &str = "org.a11y.atspi.Value";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// The path AT-SPI uses for "no object".
pub(crate) const NULL_PATH: &str = "/org/a11y/atspi/null";

/// AT-SPI's WINDOW coordinate type (`CoordType::Window`).
pub(crate) const COORD_WINDOW: u32 = 1;

/// AT-SPI state bits (`atspi::State`, an index into the 64-bit set).
pub(crate) mod state {
    pub const CHECKED: u32 = 4;
    pub const EDITABLE: u32 = 7;
    pub const FOCUSABLE: u32 = 11;
    pub const CHECKABLE: u32 = 41;
    pub const READ_ONLY: u32 = 43;
}

/// One method call on the accessibility bus to the object `el`. Synthetic
/// elements (app actions) and [`El::none`] never reach the bus.
pub(crate) fn call<B, R>(c: &Conn, el: &El, iface: &str, method: &str, body: &B) -> Result<R, AxErr>
where
    B: Serialize + DynamicType,
    R: DeserializeOwned + Type,
{
    if el.is_none() || gtk_actions::ActionRef::is_synthetic(el) {
        return Err(AxErr::InvalidElement);
    }
    call_to(c, &el.bus, &el.path, iface, method, body)
}

/// Every accessibility-bus call package 2 makes goes through here (and
/// every session-bus call through [`session_call`]), so the per-call
/// deadline on `Conn` (`AxBackend::set_timeout`) applies to all of them.
pub(crate) fn call_to<B, R>(
    c: &Conn,
    dest: &str,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> Result<R, AxErr>
where
    B: Serialize + DynamicType,
    R: DeserializeOwned + Type,
{
    c.call(dest, path, iface, method, body)
}

/// One method call on the session bus; `ActionUnsupported` when the
/// backend has none (the `org.gtk.Actions` route is not there).
pub(crate) fn session_call<B, R>(
    c: &Conn,
    dest: &str,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> Result<R, AxErr>
where
    B: Serialize + DynamicType,
    R: DeserializeOwned + Type,
{
    c.session().ok_or(AxErr::ActionUnsupported)?;
    c.call_session(dest, path, iface, method, body)
}

/// One property.
pub(crate) fn prop<T>(c: &Conn, el: &El, iface: &str, name: &str) -> Result<T, AxErr>
where
    T: TryFrom<OwnedValue>,
{
    let v: OwnedValue = call(c, el, PROPERTIES, "Get", &(iface, name))?;
    T::try_from(v).map_err(|_| AxErr::Failure(-1))
}

/// Writes one property.
pub(crate) fn set_prop(
    c: &Conn,
    el: &El,
    iface: &str,
    name: &str,
    v: Value<'_>,
) -> Result<(), AxErr> {
    call::<_, ()>(c, el, PROPERTIES, "Set", &(iface, name, v))
}

/// The D-Bus interfaces `el` implements (`GetInterfaces`).
pub(crate) fn interfaces(c: &Conn, el: &El) -> Result<Vec<String>, AxErr> {
    call(c, el, ACCESSIBLE, "GetInterfaces", &())
}

pub(crate) fn has_interface(c: &Conn, el: &El, iface: &str) -> Result<bool, AxErr> {
    Ok(interfaces(c, el)?.iter().any(|i| i == iface))
}

/// The element's state set as one 64-bit field (`GetState`).
pub(crate) fn states(c: &Conn, el: &El) -> Result<u64, AxErr> {
    let words: Vec<u32> = call(c, el, ACCESSIBLE, "GetState", &())?;
    Ok(words
        .iter()
        .take(2)
        .enumerate()
        .fold(0u64, |acc, (i, w)| acc | (u64::from(*w) << (32 * i))))
}

pub(crate) fn has_state(bits: u64, s: u32) -> bool {
    bits & (1u64 << s) != 0
}

/// The AT-SPI role name (`GetRoleName`, for example "push button").
pub(crate) fn role_name(c: &Conn, el: &El) -> Result<String, AxErr> {
    call(c, el, ACCESSIBLE, "GetRoleName", &())
}

/// The names of the element's AT-SPI actions, by `DoAction` index, never
/// translated (`GetName`, see [`crate::tree::atspi_actions`]): the table,
/// [`ROW_OPEN`] and the action policy all match these.
pub(crate) fn action_names_raw(c: &Conn, el: &El) -> Result<Vec<String>, AxErr> {
    if el.is_none() || gtk_actions::ActionRef::is_synthetic(el) {
        return Err(AxErr::InvalidElement);
    }
    if !has_interface(c, el, ACTION)? {
        return Ok(Vec::new());
    }
    crate::tree::atspi_actions(c, el)
}

/// An object reference `(bus, path)` as an element: an empty bus means the
/// same app as `owner`; the null path is `None`.
pub(crate) fn el_from_ref(owner: &El, bus: &str, path: &OwnedObjectPath) -> Option<El> {
    let p = path.as_str();
    if p == NULL_PATH || p.is_empty() {
        return None;
    }
    let bus = if bus.is_empty() {
        owner.bus.clone()
    } else {
        bus.into()
    };
    Some(El::new(bus, p))
}

/// The element's parent (`Parent` property), `None` at the top.
pub(crate) fn parent(c: &Conn, el: &El) -> Result<Option<El>, AxErr> {
    let v: OwnedValue = call(c, el, PROPERTIES, "Get", &(ACCESSIBLE, "Parent"))?;
    let (bus, path): (String, OwnedObjectPath) = v.try_into().map_err(|_| AxErr::Failure(-1))?;
    Ok(el_from_ref(el, &bus, &path))
}

/// The element's index among its parent's children.
pub(crate) fn index_in_parent(c: &Conn, el: &El) -> Result<i32, AxErr> {
    call(c, el, ACCESSIBLE, "GetIndexInParent", &())
}

/// Whether `el` is a password field: never read, never typed into, under
/// any setting (LINUX-VIABILITY 4.7).
pub(crate) fn is_password(c: &Conn, el: &El) -> Result<bool, AxErr> {
    let role = role_name(c, el)?;
    Ok(role == "password text"
        || crate::roles::ax_role(&role)
            .is_some_and(|(_, sub)| sub == Some(fm_ax_api::names::subrole::AXSecureTextField)))
}

/// The toolkit of the app that owns `el`: package 1's answer, else the
/// app root's `ToolkitName`.
pub(crate) fn toolkit(c: &Conn, el: &El) -> Option<String> {
    let root = El::root(el.bus.clone());
    crate::ident::toolkit(c, &root)
        .or_else(|| prop::<String>(c, &root, APPLICATION, "ToolkitName").ok())
}

pub(crate) fn is_gecko(c: &Conn, el: &El) -> bool {
    toolkit(c, el).as_deref() == Some(GECKO)
}

/// The pid of the app on `bus`: package 1's answer for its root, else the
/// bus daemon's.
pub(crate) fn pid_of_bus(c: &Conn, bus: &str) -> Option<i32> {
    if let Ok(pid) = crate::tree::pid_of(c, &El::root(bus)) {
        return Some(pid);
    }
    let pid: u32 = call_to(
        c,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "GetConnectionUnixProcessID",
        &(bus,),
    )
    .ok()?;
    i32::try_from(pid).ok()
}

/// The desktop app id of the app that owns `el`, for the action policy.
pub(crate) fn app_id_of(c: &Conn, el: &El) -> Option<String> {
    let pid = pid_of_bus(c, &el.bus)?;
    crate::ident::app_id(pid).or_else(|| crate::open::scope_app_id(pid))
}

/// The application root on the accessibility bus of process `pid`:
/// package 1's answer, else the registry's children asked one by one.
pub(crate) fn app_root_of_pid(c: &Conn, pid: i32) -> Option<El> {
    let el = crate::tree::app_element(c, pid);
    if !el.is_none() {
        return Some(el);
    }
    let registry = El::new("org.a11y.atspi.Registry", El::ROOT);
    let kids: Vec<(String, OwnedObjectPath)> =
        call(c, &registry, ACCESSIBLE, "GetChildren", &()).ok()?;
    kids.into_iter()
        .find(|(bus, _)| pid_of_bus(c, bus) == Some(pid))
        .map(|(bus, _)| El::root(bus))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_has_every_ax_action_once_and_no_app_actions() {
        let mut seen = std::collections::HashSet::new();
        for (ax, names) in ACTION_TABLE {
            assert!(action::ALL.contains(ax), "{ax}");
            assert!(seen.insert(*ax), "{ax} twice");
            assert!(!names.is_empty());
            assert!(
                names
                    .iter()
                    .all(|n| !n.contains('.') && *n == n.to_ascii_lowercase()),
                "{ax}"
            );
        }
    }

    #[test]
    fn gecko_presses_before_it_clicks() {
        let gtk = atspi_names_for(action::AXPress, Some("GTK"));
        assert_eq!(gtk[0], "click");
        let gecko = atspi_names_for(action::AXPress, Some(GECKO));
        assert_eq!(gecko[0], "press");
        assert_eq!(gecko.iter().filter(|n| **n == "press").count(), 1);
        assert!(atspi_names_for(action::AXRaise, None).is_empty());
    }

    #[test]
    fn state_bits_read_both_words() {
        assert!(has_state(1 << state::CHECKED, state::CHECKED));
        assert!(has_state(1u64 << state::READ_ONLY, state::READ_ONLY));
        assert!(!has_state(0, state::EDITABLE));
    }
}
