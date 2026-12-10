//! GNOME app actions as the app's menu, and GTK window actions as title bar
//! buttons (provisional decision 7, LINUX-SPIKES spikes 4 and 5). Integrator
//! file: it joins package 1's reading to package 2's [`gtk_actions`].
//!
//! GNOME apps have no menu bar. When an app shows none through AT-SPI, its
//! `AXMenuBar` is a synthetic element whose children are menu items, one per
//! app action:
//!
//! - route (a): the GTK actions each top-level window lists as AT-SPI
//!   actions (`win.*`, `page.*`, `view.*`, ...), the window that reports the
//!   ACTIVE state first;
//! - route (b): the `app.*` actions the app exports through `org.gtk.Actions`
//!   on the session bus (only apps that own their well-known name), without
//!   the ones that take a parameter.
//!
//! The window actions (`window.close`, `window.toggle-maximized`,
//! `window.minimize`) are not menu items: they answer `AXCloseButton`,
//! `AXZoomButton` and `AXMinimizeButton` on the window instead. Pressing any
//! of these runs the action through its route after the action policy
//! (act.rs and [`gtk_actions::press`]).
//!
//! Every synthetic element's path starts with `familiar-action:`, so the bus
//! helpers refuse it and only this module answers its attributes.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use atspi::State;
use fm_ax_api::names::{action as act, attr as a, role as r, subrole as sr};
use fm_ax_api::{AxErr, AxValue};

use crate::gtk_actions::{self, ActionRef, Route};
use crate::{Conn, El, tree};

/// The path of an app's synthetic menu bar. It starts like every synthetic
/// path (so bus helpers refuse it) and is not an [`ActionRef`] (no `#`).
pub const BAR: &str = "familiar-action:menubar";

/// How long one app's item list is reused: the engine reads each item's
/// attributes separately, and each read would otherwise ask every window.
const KEEP: Duration = Duration::from_secs(2);

/// Window actions shown as title bar buttons, with their attribute and
/// subrole.
pub const WINDOW_BUTTONS: &[(&str, &str, &str)] = &[
    (gtk_actions::CLOSE, a::AXCloseButton, sr::AXCloseButton),
    (
        gtk_actions::TOGGLE_MAXIMIZED,
        a::AXZoomButton,
        sr::AXZoomButton,
    ),
    (
        gtk_actions::MINIMIZE,
        a::AXMinimizeButton,
        sr::AXMinimizeButton,
    ),
];

/// Actions never shown as menu items: the default widget's activation and
/// GTK's own context menu trigger.
fn hidden(action: &str) -> bool {
    action.starts_with("window.")
        || action == "default.activate"
        || action.ends_with(".popup-menu")
        || action == "menu.popup"
}

/// One menu item: its element, title and enabled state.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub el: El,
    pub title: String,
    pub enabled: bool,
}

type Cache = HashMap<String, (Instant, Vec<Item>)>;

fn cache() -> &'static Mutex<Cache> {
    static C: std::sync::OnceLock<Mutex<Cache>> = std::sync::OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Whether `el` is a synthetic menu bar.
pub fn is_bar(el: &El) -> bool {
    el.path.as_ref() == BAR
}

/// The synthetic menu bar of the app on `bus`.
pub fn bar_of(bus: &str) -> El {
    El::new(bus, BAR)
}

/// Whether the element is answered here rather than over the bus.
pub fn is_synthetic(el: &El) -> bool {
    ActionRef::is_synthetic(el)
}

/// The window button attribute and subrole for a window action.
fn button_of(action: &str) -> Option<(&'static str, &'static str)> {
    WINDOW_BUTTONS
        .iter()
        .find(|(n, _, _)| *n == action)
        .map(|(_, at, s)| (*at, *s))
}

/// The app's desktop id: from its cgroup or Flatpak info, else from the
/// well-known names its process owns on the session bus.
fn app_id(c: &Conn, bus: &str) -> Option<String> {
    let pid = c.pid_of_bus(bus).ok()?;
    crate::ident::app_id(pid)
        .or_else(|| crate::open::scope_app_id(pid))
        .or_else(|| crate::ident::app_ids_on_bus(c).get(&pid).cloned())
}

/// The menu items of the app on `bus` (see the module documentation).
pub fn items(c: &Conn, bus: &str) -> Vec<Item> {
    if let Ok(m) = cache().lock()
        && let Some((t, v)) = m.get(bus)
        && t.elapsed() < KEEP
    {
        return v.clone();
    }
    let v = build(c, bus);
    if let Ok(mut m) = cache().lock() {
        m.retain(|_, (t, _)| t.elapsed() < KEEP);
        m.insert(bus.to_string(), (Instant::now(), v.clone()));
    }
    v
}

fn build(c: &Conn, bus: &str) -> Vec<Item> {
    let root = El::root(bus);
    let mut windows = tree::children(c, &root).unwrap_or_default();
    // The active window first (when any window says so).
    windows.sort_by_key(|w| {
        !crate::tree::Node::new(c, w)
            .states()
            .is_ok_and(|s| s.contains(State::Active))
    });
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for w in &windows {
        let Ok(list) = gtk_actions::window_actions(c, w) else {
            continue;
        };
        for (el, name) in list {
            if hidden(&name) || seen.contains(&name) {
                continue;
            }
            seen.push(name.clone());
            out.push(Item {
                el,
                title: gtk_actions::title_of(&name),
                enabled: true,
            });
        }
    }
    if let Some(id) = app_id(c, bus) {
        let (name, path) = gtk_actions::app_object(&id);
        if let Ok(list) = gtk_actions::list(c, &name, &path) {
            for g in list {
                if !g.param.is_empty() || hidden(&g.name) || seen.contains(&g.name) {
                    continue;
                }
                seen.push(g.name.clone());
                let r = ActionRef {
                    owner: bus.to_string(),
                    route: Route::Bus {
                        bus_name: name.clone(),
                        path: path.clone(),
                    },
                    action: g.name.clone(),
                };
                out.push(Item {
                    el: r.to_el(),
                    title: r.title(),
                    enabled: g.enabled,
                });
            }
        }
    }
    out
}

/// The menu bar the app shows: its own (LibreOffice), else the synthetic one
/// when it has any app action, else none.
pub fn menu_bar(c: &Conn, bus: &str, own: Option<El>) -> Option<El> {
    if own.is_some() {
        return own;
    }
    (!items(c, bus).is_empty()).then(|| bar_of(bus))
}

/// The synthetic button of a top-level window for the button attribute
/// `name` (`AXCloseButton`, `AXZoomButton`, `AXMinimizeButton`), when the
/// window lists the matching GTK window action.
pub fn window_button(c: &Conn, window: &El, name: &str) -> Result<Option<El>, AxErr> {
    let Some((action, _, _)) = WINDOW_BUTTONS.iter().find(|(_, at, _)| *at == name) else {
        return Ok(None);
    };
    gtk_actions::window_button(c, window, action)
}

/// One attribute of a synthetic element.
pub fn value(c: &Conn, el: &El, name: &str) -> Result<Option<AxValue<El>>, AxErr> {
    let s = |v: &str| Some(AxValue::Str(v.to_string()));
    if is_bar(el) {
        return Ok(match name {
            a::AXRole => s(r::AXMenuBar),
            a::AXRoleDescription => s("menu bar"),
            a::AXEnabled => Some(AxValue::Bool(true)),
            a::AXChildren | a::AXVisibleChildren => Some(AxValue::List(
                items(c, &el.bus)
                    .into_iter()
                    .map(|i| AxValue::El(i.el))
                    .collect(),
            )),
            a::AXParent => Some(AxValue::El(El::root(el.bus.as_ref()))),
            _ => None,
        });
    }
    let Some(rf) = ActionRef::from_el(el) else {
        return Err(AxErr::InvalidElement);
    };
    if let Some((_, sub)) = button_of(&rf.action) {
        let window = match &rf.route {
            Route::Atspi { path } => Some(El::new(el.bus.as_ref(), path.as_str())),
            Route::Bus { .. } => None,
        };
        return Ok(match name {
            a::AXRole => s(r::AXButton),
            a::AXSubrole => s(sub),
            a::AXRoleDescription => s("button"),
            a::AXTitle => Some(AxValue::Str(rf.title())),
            a::AXEnabled => Some(AxValue::Bool(rf.action != gtk_actions::MINIMIZE)),
            a::AXChildren | a::AXVisibleChildren => Some(AxValue::List(Vec::new())),
            a::AXParent | a::AXWindow | a::AXTopLevelUIElement => window.map(AxValue::El),
            _ => None,
        });
    }
    let item = items(c, &el.bus).into_iter().find(|i| i.el == *el);
    Ok(match name {
        a::AXRole => s(r::AXMenuItem),
        a::AXRoleDescription => s("menu item"),
        a::AXTitle => Some(AxValue::Str(rf.title())),
        a::AXEnabled => Some(AxValue::Bool(item.as_ref().is_none_or(|i| i.enabled))),
        a::AXChildren | a::AXVisibleChildren => Some(AxValue::List(Vec::new())),
        a::AXParent => Some(AxValue::El(bar_of(&el.bus))),
        _ => None,
    })
}

/// The attribute names a synthetic element answers.
pub fn names(el: &El) -> Vec<String> {
    let mut v = vec![
        a::AXRole,
        a::AXRoleDescription,
        a::AXEnabled,
        a::AXChildren,
        a::AXParent,
    ];
    if !is_bar(el) {
        v.extend([a::AXTitle, a::AXSubrole]);
    }
    v.into_iter().map(String::from).collect()
}

/// The AX actions a synthetic element answers.
pub fn actions(el: &El) -> Vec<String> {
    if is_bar(el) {
        return Vec::new();
    }
    match ActionRef::from_el(el) {
        Some(rf) if button_of(&rf.action).is_some() => vec![act::AXPress.to_string()],
        Some(rf) => rf.ax_actions().iter().map(|x| x.to_string()).collect(),
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_is_synthetic_and_not_an_action() {
        let b = bar_of(":1.42");
        assert!(is_bar(&b));
        assert!(is_synthetic(&b));
        assert!(ActionRef::from_el(&b).is_none());
        assert!(actions(&b).is_empty());
        assert!(!names(&b).contains(&a::AXTitle.to_string()));
    }

    #[test]
    fn window_actions_are_buttons_and_not_menu_items() {
        assert!(hidden("window.close"));
        assert!(hidden("default.activate"));
        assert!(hidden("view.popup-menu"));
        assert!(!hidden("page.save"));
        assert!(!hidden("app.hello"));
        assert_eq!(
            button_of("window.close"),
            Some((a::AXCloseButton, sr::AXCloseButton))
        );
        assert_eq!(
            button_of("window.toggle-maximized"),
            Some((a::AXZoomButton, sr::AXZoomButton))
        );
        assert_eq!(button_of("page.save"), None);
        let close = ActionRef {
            owner: ":1.9".into(),
            route: Route::Atspi {
                path: "/org/a11y/atspi/accessible/3".into(),
            },
            action: "window.close".into(),
        }
        .to_el();
        assert_eq!(actions(&close), vec![act::AXPress.to_string()]);
    }
}
