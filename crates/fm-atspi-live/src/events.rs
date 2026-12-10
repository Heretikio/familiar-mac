//! Events (package 2): AT-SPI signals on the accessibility bus
//! (`Object:StateChanged`, `ChildrenChanged`, `TextChanged`,
//! `PropertyChange`, `Window:Create`) mapped onto the names in
//! `fm_ax_api::names::notification` and delivered through the same bounded
//! [`Subscription`] the Mac uses (DESIGN 19.2 "Observer"). Events arrive in
//! the test session with `toolkit-accessibility` off (LINUX-SPIKES spike 2
//! finding 10).
//!
//! One match rule per subscription (signals from the app's unique name),
//! read by a task on zbus's own executor thread (no async runtime of ours,
//! DESIGN 19.2). Dropping the subscription drops the task, which removes
//! the match rule, and tells the registry the events are no longer wanted.

use std::future::poll_fn;

use fm_ax_api::names::notification as n;
use fm_ax_api::observe::{self, AxEvent, Subscription};
use fm_ax_api::{AxErr, Pid};
use zbus::export::futures_core::Stream;
use zbus::message::Type as MsgType;
use zbus::zvariant::{ObjectPath, Structure, Value};
use zbus::{MatchRule, Message, MessageStream};

use crate::act;
use crate::conn::map_err;
use crate::{Conn, El};

const OBJECT: &str = "org.a11y.atspi.Event.Object";
const WINDOW: &str = "org.a11y.atspi.Event.Window";
const FOCUS: &str = "org.a11y.atspi.Event.Focus";

/// The event classes registered with the registry while subscribed (so
/// toolkits that send only what someone listens for send them).
const REGISTERED: &[&str] = &["object:", "window:", "focus:"];

/// Starts delivering `notifications` from app `pid` (`AxBackend::subscribe`).
pub fn subscribe(
    c: &Conn,
    pid: Pid,
    notifications: &[&'static str],
) -> Result<Subscription<El>, AxErr> {
    let root = act::app_root_of_pid(c, pid).ok_or(AxErr::InvalidElement)?;
    subscribe_from(c, pid, &root.bus, notifications)
}

/// Starts delivering `notifications` from the app whose unique name on the
/// accessibility bus is `app_bus`, tagged with `pid`. On a peer-to-peer
/// connection (the tests' fake peer) messages carry no sender, so every
/// event signal counts.
pub fn subscribe_from(
    c: &Conn,
    pid: Pid,
    app_bus: &str,
    notifications: &[&'static str],
) -> Result<Subscription<El>, AxErr> {
    let wanted: Vec<&'static str> = notifications
        .iter()
        .copied()
        .filter(|x| n::ALL.contains(x))
        .collect();
    let conn = c.a11y().inner().clone();
    let on_bus = conn.is_bus();
    let mut rule = MatchRule::builder().msg_type(MsgType::Signal);
    if on_bus {
        rule = rule.sender(app_bus.to_string()).map_err(map_err)?;
    }
    let rule = rule.build();
    let stream = zbus::block_on(MessageStream::for_match_rule(
        rule,
        &conn,
        Some(observe::QUEUE_CAP),
    ))
    .map_err(map_err)?;
    let registered = if on_bus {
        REGISTERED
            .iter()
            .filter(|e| registry_call(c, "RegisterEvent", e).is_ok())
            .copied()
            .collect()
    } else {
        Vec::new()
    };
    let (tx, rx) = observe::queue::<El>();
    let bus: std::sync::Arc<str> = app_bus.into();
    let mut stream = Box::pin(stream);
    let task = conn.executor().spawn(
        async move {
            loop {
                let next = poll_fn(|cx| stream.as_mut().poll_next(cx)).await;
                let msg = match next {
                    Some(Ok(m)) => m,
                    Some(Err(_)) => continue,
                    None => return,
                };
                let Some((names, el)) = decode(&msg, &bus) else {
                    continue;
                };
                for name in names.iter().filter(|x| wanted.contains(x)) {
                    let ev = AxEvent {
                        pid,
                        element: el.clone(),
                        notification: name,
                    };
                    if !tx.send(ev) {
                        return;
                    }
                }
            }
        },
        "fm-atspi-events",
    );
    let guard = Guard {
        _task: task,
        conn: c.a11y().clone(),
        registered,
    };
    Ok(Subscription::new(rx, Box::new(guard)))
}

/// Undoes a subscription: the task (and with it the match rule) goes, and
/// the registry hears that the events are no longer wanted.
struct Guard {
    _task: zbus::Task<()>,
    conn: zbus::blocking::Connection,
    registered: Vec<&'static str>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        for e in &self.registered {
            let _ = self.conn.call_method(
                Some("org.a11y.atspi.Registry"),
                "/org/a11y/atspi/registry",
                Some("org.a11y.atspi.Registry"),
                "DeregisterEvent",
                &(*e,),
            );
        }
    }
}

fn registry_call(c: &Conn, method: &str, event: &str) -> Result<(), AxErr> {
    act::call_to(
        c,
        "org.a11y.atspi.Registry",
        "/org/a11y/atspi/registry",
        "org.a11y.atspi.Registry",
        method,
        &(event,),
    )
}

/// The notifications one AT-SPI event signal stands for, and the element
/// it is about (`bus` names the app when the message carries no sender).
fn decode(msg: &Message, bus: &std::sync::Arc<str>) -> Option<(Vec<&'static str>, Option<El>)> {
    let h = msg.header();
    let iface = h.interface()?.to_string();
    let member = h.member()?.to_string();
    let path = h.path()?.to_string();
    let body = msg.body();
    let fields: Option<Structure<'_>> = body.deserialize().ok();
    let fields = fields.as_ref().map(|s| s.fields()).unwrap_or(&[]);
    let detail = match fields.first() {
        Some(Value::Str(s)) => s.as_str().to_string(),
        _ => String::new(),
    };
    let detail1 = match fields.get(1) {
        Some(Value::I32(i)) => *i,
        _ => 0,
    };
    let names = notifications_for(&iface, &member, &detail, detail1);
    if names.is_empty() {
        return None;
    }
    let owner = El::new(bus.clone(), path.as_str());
    // ChildrenChanged carries the child as `(so)` in its any-data field.
    let child = (member == "ChildrenChanged")
        .then(|| fields.get(3))
        .flatten()
        .and_then(child_ref)
        .and_then(|(b, p)| {
            let b = if b.is_empty() { bus.to_string() } else { b };
            (p != act::NULL_PATH).then(|| El::new(b, p))
        });
    Some((names, Some(child.unwrap_or(owner))))
}

fn child_ref(v: &Value<'_>) -> Option<(String, String)> {
    let v = match v {
        Value::Value(inner) => inner.as_ref(),
        other => other,
    };
    let Value::Structure(s) = v else {
        return None;
    };
    match s.fields() {
        [Value::Str(b), Value::ObjectPath(p)] => Some((b.to_string(), p.to_string())),
        [Value::Str(b), Value::Str(p)] => ObjectPath::try_from(p.as_str())
            .ok()
            .map(|op| (b.to_string(), op.to_string())),
        _ => None,
    }
}

/// The `names::notification` names an AT-SPI event stands for: interface
/// (`org.a11y.atspi.Event.Object`), member (`StateChanged`), the event's
/// detail string (`focused`, `add`, `accessible-name`) and its first
/// number (1 when a state turned on). Empty for events the engine has no
/// use for (a lost focus, an unknown kind).
pub fn notifications_for(
    iface: &str,
    member: &str,
    detail: &str,
    detail1: i32,
) -> Vec<&'static str> {
    // State names may carry a suffix (`checked:indeterminate`).
    let kind = detail.split(':').next().unwrap_or("");
    match (iface, member) {
        (OBJECT, "StateChanged") => match kind {
            "focused" if detail1 != 0 => vec![n::AXFocusedUIElementChanged],
            "focused" => vec![],
            "checked" | "pressed" | "indeterminate" | "expanded" | "collapsed" => {
                vec![n::AXValueChanged]
            }
            "selected" => vec![n::AXSelectedChildrenChanged, n::AXSelectedRowsChanged],
            "active" if detail1 != 0 => vec![n::AXFocusedWindowChanged, n::AXMainWindowChanged],
            "active" => vec![],
            "iconified" if detail1 != 0 => vec![n::AXWindowMiniaturized],
            "iconified" => vec![n::AXWindowDeminiaturized],
            "defunct" if detail1 != 0 => vec![n::AXUIElementDestroyed],
            "" => vec![],
            _ => vec![n::AXLayoutChanged],
        },
        (OBJECT, "ChildrenChanged") => match kind {
            "add" => vec![n::AXCreated],
            "remove" => vec![n::AXUIElementDestroyed],
            _ => vec![n::AXLayoutChanged],
        },
        (OBJECT, "PropertyChange") => match kind {
            "accessible-name" => vec![n::AXTitleChanged],
            "accessible-value" => vec![n::AXValueChanged],
            _ => vec![n::AXLayoutChanged],
        },
        (OBJECT, "TextChanged" | "ValueChanged") => vec![n::AXValueChanged],
        (OBJECT, "TextCaretMoved" | "TextSelectionChanged") => vec![n::AXSelectedTextChanged],
        (OBJECT, "SelectionChanged") => {
            vec![n::AXSelectedChildrenChanged, n::AXSelectedRowsChanged]
        }
        (OBJECT, "ActiveDescendantChanged") => vec![n::AXFocusedUIElementChanged],
        (OBJECT, "BoundsChanged") => vec![n::AXResized],
        (OBJECT, "RowInserted" | "RowDeleted" | "RowReordered") => vec![n::AXRowCountChanged],
        (OBJECT, "VisibleDataChanged" | "ModelChanged" | "AttributesChanged") => {
            vec![n::AXLayoutChanged]
        }
        (WINDOW, "Create") => vec![n::AXWindowCreated],
        (WINDOW, "Destroy" | "Close") => vec![n::AXUIElementDestroyed],
        (WINDOW, "Minimize") => vec![n::AXWindowMiniaturized],
        (WINDOW, "Restore") => vec![n::AXWindowDeminiaturized],
        (WINDOW, "Activate") => vec![n::AXFocusedWindowChanged, n::AXMainWindowChanged],
        (WINDOW, "Move") => vec![n::AXWindowMoved],
        (WINDOW, "Resize" | "Maximize" | "Unmaximize") => vec![n::AXWindowResized],
        (FOCUS, "Focus") => vec![n::AXFocusedUIElementChanged],
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mapped_name_is_a_known_notification() {
        let cases = [
            (OBJECT, "StateChanged", "focused", 1),
            (OBJECT, "StateChanged", "checked", 1),
            (OBJECT, "StateChanged", "selected", 1),
            (OBJECT, "StateChanged", "active", 1),
            (OBJECT, "StateChanged", "iconified", 0),
            (OBJECT, "StateChanged", "showing", 1),
            (OBJECT, "ChildrenChanged", "add", 3),
            (OBJECT, "ChildrenChanged", "remove", 3),
            (OBJECT, "PropertyChange", "accessible-name", 0),
            (OBJECT, "TextChanged", "insert", 0),
            (OBJECT, "TextCaretMoved", "", 0),
            (OBJECT, "SelectionChanged", "", 0),
            (WINDOW, "Create", "", 0),
            (WINDOW, "Activate", "", 0),
            (FOCUS, "Focus", "", 0),
        ];
        for (i, m, d, d1) in cases {
            let got = notifications_for(i, m, d, d1);
            assert!(!got.is_empty(), "{m} {d}");
            assert!(got.iter().all(|x| n::ALL.contains(x)), "{m} {d}");
        }
    }

    #[test]
    fn the_spike_events_map_to_the_engine_names() {
        assert_eq!(
            notifications_for(WINDOW, "Create", "", 0),
            vec![n::AXWindowCreated]
        );
        assert_eq!(
            notifications_for(OBJECT, "StateChanged", "focused", 1),
            vec![n::AXFocusedUIElementChanged]
        );
        assert!(notifications_for(OBJECT, "StateChanged", "focused", 0).is_empty());
        assert_eq!(
            notifications_for(OBJECT, "ChildrenChanged", "add:system", 2),
            vec![n::AXCreated]
        );
        assert_eq!(
            notifications_for(OBJECT, "TextChanged", "insert", 0),
            vec![n::AXValueChanged]
        );
        assert_eq!(
            notifications_for(OBJECT, "PropertyChange", "accessible-name", 0),
            vec![n::AXTitleChanged]
        );
        assert!(notifications_for("org.example.Other", "Create", "", 0).is_empty());
    }
}
