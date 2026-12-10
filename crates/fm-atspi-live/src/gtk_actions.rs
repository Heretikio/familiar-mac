//! `org.gtk.Actions` and `org.freedesktop.Application` on the session bus
//! (package 2, LINUX-SPIKES spike 4): `DescribeAll` for the menu list (it
//! gives enabled state, parameter type and current state without opening
//! anything) and `Activate` for the menu route (b). Only apps that own their
//! well-known bus name answer. Every activation passes the action policy
//! first (`quit` and `kill` are listed by every app).
//!
//! GNOME apps have no menu bar; provisional decision 7 presents their app
//! actions to the engine as menu items. Such an item, and a title bar
//! button that stands for a GTK window action (`window.close`,
//! `window.toggle-maximized`), is a synthetic [`El`]: an [`ActionRef`]
//! encoded in the element's path. Its path never starts with `/`, so it can
//! never name a real object, and pressing it runs the action through its
//! route: (a) the AT-SPI action of that name on the element that lists it,
//! or (b) `org.gtk.Actions.Activate` on the session bus. Package 1 builds
//! the menu from [`window_actions`] and [`list`] and asks [`ActionRef`] for
//! titles; this module and `act.rs` press them.

use std::collections::HashMap;

use fm_ax_api::AxErr;
use fm_ax_api::names::action;
use zbus::zvariant::{OwnedValue, Signature, Value};

use crate::act;
use crate::{ActionPolicy, Conn, El};

/// One exported action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GtkAction {
    /// `app.quit`, `win.new-tab` (group prefix included).
    pub name: String,
    pub enabled: bool,
    /// The GVariant type of its parameter, empty when it takes none.
    pub param: String,
}

/// The prefix of every synthetic element path.
const PREFIX: &str = "familiar-action:";

/// The window action that cannot be undone without take-over (no route
/// back from minimize, LINUX-SPIKES spike 5): refused in the first version
/// (provisional decision 8).
pub const MINIMIZE: &str = "window.minimize";
/// GTK4 top-level window actions (LINUX-SPIKES spike 5).
pub const CLOSE: &str = "window.close";
pub const TOGGLE_MAXIMIZED: &str = "window.toggle-maximized";

/// How an app action is reached.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Route {
    /// Route (a): the AT-SPI action named like the GTK action, on the
    /// element at `path` of the same app (the window or an ancestor).
    Atspi { path: String },
    /// Route (b): `org.gtk.Actions` exported by `bus_name` (the app's
    /// well-known name on the session bus) at `path`.
    Bus { bus_name: String, path: String },
}

/// An app action as an element.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ActionRef {
    /// The app's unique name on the accessibility bus (the `El`'s bus, so
    /// the element belongs to that app for pids and policy).
    pub owner: String,
    pub route: Route,
    /// The full action name with its group (`win.show-preferences`,
    /// `app.new-window`).
    pub action: String,
}

impl ActionRef {
    /// Whether `el` is a synthetic app-action element.
    pub fn is_synthetic(el: &El) -> bool {
        el.path.starts_with(PREFIX)
    }

    /// The element that stands for this action.
    pub fn to_el(&self) -> El {
        let path = match &self.route {
            Route::Atspi { path } => format!("{PREFIX}atspi:{path}#{}", self.action),
            Route::Bus { bus_name, path } => {
                format!("{PREFIX}gtk:{bus_name}|{path}#{}", self.action)
            }
        };
        El::new(self.owner.as_str(), path)
    }

    /// The action an element stands for, when it is synthetic.
    pub fn from_el(el: &El) -> Option<ActionRef> {
        let rest = el.path.strip_prefix(PREFIX)?;
        let (target, name) = rest.rsplit_once('#')?;
        if name.is_empty() {
            return None;
        }
        let route = if let Some(path) = target.strip_prefix("atspi:") {
            Route::Atspi {
                path: path.to_string(),
            }
        } else {
            let (bus_name, path) = target.strip_prefix("gtk:")?.split_once('|')?;
            Route::Bus {
                bus_name: bus_name.to_string(),
                path: path.to_string(),
            }
        };
        Some(ActionRef {
            owner: el.bus.to_string(),
            route,
            action: name.to_string(),
        })
    }

    /// The AX actions such an element answers: a menu item is pressed or
    /// picked.
    pub fn ax_actions(&self) -> &'static [&'static str] {
        &[action::AXPress, action::AXPick]
    }

    /// A title for the menu item: the action name without its group,
    /// words separated by spaces, first letter upper case (`win.new-tab`
    /// reads "New tab"). Package 1 shows it as `AXTitle`.
    pub fn title(&self) -> String {
        title_of(&self.action)
    }
}

/// "New tab" for `win.new-tab`.
pub fn title_of(action: &str) -> String {
    let bare = action.split_once('.').map_or(action, |(_, b)| b);
    let words = bare.replace(['-', '_'], " ");
    let mut cs = words.chars();
    match cs.next() {
        Some(f) => f.to_uppercase().chain(cs).collect(),
        None => String::new(),
    }
}

/// The well-known name and object path a GApplication with desktop app id
/// `app_id` exports its actions at (`org.gnome.Nautilus` at
/// `/org/gnome/Nautilus`). Only apps that own that name answer there.
pub fn app_object(app_id: &str) -> (String, String) {
    let path = format!("/{}", app_id.replace(['.', '-'], "/"));
    (app_id.to_string(), path)
}

/// The actions the app that owns `bus_name` exports at `path`.
pub fn list(c: &Conn, bus_name: &str, path: &str) -> Result<Vec<GtkAction>, AxErr> {
    let all: HashMap<String, (bool, Signature, Vec<OwnedValue>)> =
        act::session_call(c, bus_name, path, "org.gtk.Actions", "DescribeAll", &())?;
    let group = if path.contains("/window/") {
        "win"
    } else {
        "app"
    };
    let mut out: Vec<GtkAction> = all
        .into_iter()
        .map(|(name, (enabled, sig, _state))| GtkAction {
            name: format!("{group}.{name}"),
            enabled,
            param: sig.to_string(),
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// The GTK app actions (`win.*`, `view.*`, `window.*`, `row.*`) that the
/// AT-SPI element `el` lists, each as a synthetic element (route (a)).
pub fn window_actions(c: &Conn, el: &El) -> Result<Vec<(El, String)>, AxErr> {
    let names = act::action_names_raw(c, el)?;
    Ok(names
        .into_iter()
        .filter(|n| is_app_action(n))
        .map(|n| {
            let r = ActionRef {
                owner: el.bus.to_string(),
                route: Route::Atspi {
                    path: el.path.to_string(),
                },
                action: n.clone(),
            };
            (r.to_el(), n)
        })
        .collect())
}

/// The synthetic title bar button of `window` for GTK window action `name`
/// ([`CLOSE`], [`TOGGLE_MAXIMIZED`], [`MINIMIZE`]), when the window lists
/// it. LibreOffice and Firefox frames list none: close goes through their
/// own Close button or menu.
pub fn window_button(c: &Conn, window: &El, name: &str) -> Result<Option<El>, AxErr> {
    Ok(window_actions(c, window)?
        .into_iter()
        .find(|(_, n)| n == name)
        .map(|(el, _)| el))
}

/// A GTK app action name: a group, a dot, a name (`win.close`).
pub fn is_app_action(name: &str) -> bool {
    name.split_once('.')
        .is_some_and(|(g, n)| !g.is_empty() && !n.is_empty() && !g.contains(' '))
}

/// Presses the action `r` stands for, after the policy.
pub fn press(c: &Conn, policy: &dyn ActionPolicy, r: &ActionRef) -> Result<(), AxErr> {
    if r.action == MINIMIZE {
        return Err(AxErr::Refused);
    }
    let owner = El::root(r.owner.as_str());
    match &r.route {
        Route::Atspi { path } => {
            let el = El::new(r.owner.as_str(), path.as_str());
            let names = act::action_names_raw(c, &el)?;
            let Some(index) = names.iter().position(|n| *n == r.action) else {
                return Err(AxErr::ActionUnsupported);
            };
            act::do_action(c, policy, &el, index, &r.action)
        }
        Route::Bus { bus_name, path } => {
            let app_id = act::app_id_of(c, &owner);
            activate(
                c,
                policy,
                app_id.as_deref(),
                bus_name,
                path,
                &r.action,
                None,
            )
        }
    }
}

/// Activates `action` (with or without its group prefix) through
/// `org.gtk.Actions.Activate` with an optional parameter (Settings
/// `launch-panel` takes `('background', [<''>])`), after the policy. The
/// policy sees the GAction detailed name ([`detailed_name`]), so a rule can
/// read the target (package 3: `launch-panel` to a refused panel).
pub fn activate(
    c: &Conn,
    policy: &dyn ActionPolicy,
    app_id: Option<&str>,
    bus_name: &str,
    path: &str,
    action: &str,
    param: Option<Value<'_>>,
) -> Result<(), AxErr> {
    if policy.refused(app_id, &detailed_name(action, param.as_ref())) {
        return Err(AxErr::Refused);
    }
    let bare = match action.split_once('.') {
        Some(("app" | "win", b)) => b,
        _ => action,
    };
    let params: Vec<Value<'_>> = param.into_iter().collect();
    let platform: HashMap<&str, Value<'_>> = HashMap::new();
    act::session_call::<_, ()>(
        c,
        bus_name,
        path,
        "org.gtk.Actions",
        "Activate",
        &(bare, params, platform),
    )
}

/// The GAction detailed name of `action` with `param`: `name(<GVariant
/// text>)`, for example `app.launch-panel(("privacy", @av []))`; the name
/// alone when there is no parameter.
pub fn detailed_name(action: &str, param: Option<&Value<'_>>) -> String {
    match param {
        Some(p) => format!("{action}({p})"),
        None => action.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_refs_round_trip_through_elements() {
        for r in [
            ActionRef {
                owner: ":1.42".into(),
                route: Route::Atspi {
                    path: "/org/a11y/atspi/accessible/7".into(),
                },
                action: "win.show-preferences".into(),
            },
            ActionRef {
                owner: ":1.42".into(),
                route: Route::Bus {
                    bus_name: "org.gnome.Nautilus".into(),
                    path: "/org/gnome/Nautilus/window/1".into(),
                },
                action: "win.go-home".into(),
            },
        ] {
            let el = r.to_el();
            assert!(ActionRef::is_synthetic(&el));
            assert!(!el.path.starts_with('/'));
            assert_eq!(el.bus.as_ref(), ":1.42");
            assert_eq!(ActionRef::from_el(&el), Some(r));
        }
        assert_eq!(
            ActionRef::from_el(&El::new(":1.4", "/org/a11y/atspi/accessible/1")),
            None
        );
        assert_eq!(
            ActionRef::from_el(&El::new(":1.4", "familiar-action:atspi:/x#")),
            None
        );
    }

    #[test]
    fn titles_and_objects() {
        assert_eq!(title_of("win.new-tab"), "New tab");
        assert_eq!(title_of("show-preferences"), "Show preferences");
        assert_eq!(title_of("app."), "");
        assert_eq!(
            app_object("org.gnome.Nautilus"),
            (
                "org.gnome.Nautilus".to_string(),
                "/org/gnome/Nautilus".to_string()
            )
        );
        assert!(is_app_action("win.close"));
        assert!(is_app_action("row.empty-trash"));
        assert!(!is_app_action("click"));
        assert!(!is_app_action(".x"));
    }

    #[test]
    fn detailed_names_carry_the_target_as_gvariant_text() {
        assert_eq!(detailed_name("app.quit", None), "app.quit");
        let p = Value::from(("privacy", Vec::<Value<'_>>::new()));
        assert_eq!(
            detailed_name("app.launch-panel", Some(&p)),
            "app.launch-panel((\"privacy\", @av []))"
        );
    }
}
