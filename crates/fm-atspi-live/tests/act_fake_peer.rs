//! Package 2 against a fake AT-SPI peer (LINUX-PACKAGES package 2, "Done
//! when"): every mapping drives the fake over D-Bus through `AtspiAx`, every
//! "not supported" answer is the right error, never a silent success, and a
//! refused action name sends nothing.

mod act_fake;

use std::sync::Arc;
use std::time::{Duration, Instant};

use act_fake::*;
use fm_atspi_live::gtk_actions::{self, ActionRef, Route};
use fm_atspi_live::{AllowAllActions, AtspiAx, events};
use fm_ax_api::names::{action, attr, notification as n, param};
use fm_ax_api::observe::SETTLE_NOTIFICATIONS;
use fm_ax_api::{AxBackend, AxErr, AxValue, Rect, ax_err_to_code};
use fm_proto::errors::ErrorCode;
use zbus::zvariant::{ObjectPath, Value};

fn backend(f: &Fake) -> AtspiAx {
    AtspiAx::new(f.conn.clone(), Arc::new(AllowAllActions))
}

fn gtk_form() -> (Fake, Form) {
    let (m, form) = form("GTK");
    (serve(m, None), form)
}

#[test]
fn press_sends_the_toolkit_action_and_nothing_else() {
    let (f, ids) = gtk_form();
    let ax = backend(&f);
    ax.perform(&el(ids.button), action::AXPress).unwrap();
    assert_eq!(f.log(), vec![format!("DoAction {} click", ids.button)]);
    // No such AT-SPI action: the right error, nothing sent.
    assert_eq!(
        ax.perform(&el(ids.button), action::AXOpen),
        Err(AxErr::ActionUnsupported)
    );
    assert_eq!(
        ax_err_to_code(AxErr::ActionUnsupported),
        ErrorCode::NotSettable
    );
    // No raising on Wayland.
    assert_eq!(
        ax.perform(&el(ids.window), action::AXRaise),
        Err(AxErr::ActionUnsupported)
    );
    assert_eq!(f.log().len(), 1);
}

#[test]
fn a_translated_session_still_presses_and_toggles() {
    // GTK4 in a German session: GetActions shows "Klick", GetName "click".
    let (mut m, ids) = form("GTK");
    m.nodes[ids.button].shown_actions = vec!["Klick".into()];
    m.nodes[ids.check].shown_actions = vec!["Klick".into()];
    let f = serve(m, None);
    let ax = backend(&f);
    ax.perform(&el(ids.button), action::AXPress).unwrap();
    assert_eq!(f.log(), vec![format!("DoAction {} click", ids.button)]);
    ax.set_attr(&el(ids.check), attr::AXValue, AxValue::Int(1))
        .unwrap();
    assert!(f.node(ids.check).states & bit(CHECKED) != 0);
}

#[test]
fn gecko_buttons_press_with_press() {
    let (mut m, ids) = form("Gecko");
    m.nodes[ids.button].actions = vec!["click".into(), "press".into()];
    let f = serve(m, None);
    backend(&f)
        .perform(&el(ids.button), action::AXPress)
        .unwrap();
    assert_eq!(f.log(), vec![format!("DoAction {} press", ids.button)]);
}

#[test]
fn a_toggle_is_set_through_its_action_only_when_it_differs() {
    let (f, ids) = gtk_form();
    let ax = backend(&f);
    let c = el(ids.check);
    assert!(ax.settable(&c, attr::AXValue).unwrap());
    ax.set_attr(&c, attr::AXValue, AxValue::Int(1)).unwrap();
    assert!(f.node(ids.check).states & bit(CHECKED) != 0);
    // Already checked: nothing is sent.
    ax.set_attr(&c, attr::AXValue, AxValue::Bool(true)).unwrap();
    assert_eq!(f.log().len(), 1);
    ax.set_attr(&c, attr::AXValue, AxValue::Str("0".into()))
        .unwrap();
    assert!(f.node(ids.check).states & bit(CHECKED) == 0);
    assert_eq!(
        ax.set_attr(&c, attr::AXValue, AxValue::Str("maybe".into())),
        Err(AxErr::IllegalArgument)
    );
}

#[test]
fn text_is_set_inserted_and_selected_in_characters() {
    let (f, ids) = gtk_form();
    let ax = backend(&f);
    let e = el(ids.entry);
    for name in [
        attr::AXValue,
        attr::AXSelectedText,
        attr::AXSelectedTextRange,
        attr::AXFocused,
    ] {
        assert!(ax.settable(&e, name).unwrap(), "{name}");
    }
    ax.set_attr(
        &e,
        attr::AXValue,
        AxValue::Str("caf\u{e9} \u{1F600}".into()),
    )
    .unwrap();
    assert_eq!(f.node(ids.entry).text, "caf\u{e9} \u{1F600}");
    // Insert at the caret (end of the text): UTF-16 offsets become
    // character offsets (the emoji is two UTF-16 units, one character).
    f.update(|m| m.nodes[ids.entry].caret = 6);
    ax.set_attr(&e, attr::AXSelectedText, AxValue::Str("!".into()))
        .unwrap();
    assert_eq!(f.node(ids.entry).text, "caf\u{e9} \u{1F600}!");
    // Select "caf\u{e9}" (UTF-16 0..4) and replace it.
    ax.set_attr(&e, attr::AXSelectedTextRange, AxValue::Range(0, 4))
        .unwrap();
    assert_eq!(f.node(ids.entry).selection, Some((0, 4)));
    ax.set_attr(&e, attr::AXSelectedText, AxValue::Str("tea".into()))
        .unwrap();
    assert_eq!(f.node(ids.entry).text, "tea \u{1F600}!");
    // An empty range places the caret; inside the emoji is no offset.
    ax.set_attr(&e, attr::AXSelectedTextRange, AxValue::Range(4, 0))
        .unwrap();
    assert_eq!(f.node(ids.entry).caret, 4);
    assert_eq!(
        ax.set_attr(&e, attr::AXSelectedTextRange, AxValue::Range(5, 0)),
        Err(AxErr::IllegalArgument)
    );
}

#[test]
fn focusing_a_gtk4_field_places_the_caret_when_grab_focus_fails() {
    let (f, ids) = gtk_form();
    let ax = backend(&f);
    ax.set_attr(&el(ids.entry), attr::AXFocused, AxValue::Bool(true))
        .unwrap();
    let log = f.log();
    assert_eq!(log[0], format!("GrabFocus {}", ids.entry));
    assert_eq!(log[1], format!("SetCaretOffset {} 5", ids.entry));
    // A button focuses through GrabFocus alone.
    f.update(|m| m.nodes[ids.button].states |= bit(FOCUSABLE));
    ax.set_attr(&el(ids.button), attr::AXFocused, AxValue::Bool(true))
        .unwrap();
    assert!(f.node(ids.button).states & bit(FOCUSED) != 0);
}

#[test]
fn password_fields_are_never_written_or_read() {
    let (f, ids) = gtk_form();
    let ax = backend(&f);
    let p = el(ids.password);
    for name in [
        attr::AXValue,
        attr::AXSelectedText,
        attr::AXSelectedTextRange,
    ] {
        assert!(!ax.settable(&p, name).unwrap(), "{name}");
    }
    for (name, v) in [
        (attr::AXValue, AxValue::Str("hunter2".into())),
        (attr::AXSelectedText, AxValue::Str("x".into())),
        (attr::AXSelectedTextRange, AxValue::Range(0, 1)),
    ] {
        assert_eq!(ax.set_attr(&p, name, v), Err(AxErr::Refused), "{name}");
    }
    assert_eq!(
        ax.param_attr(&p, param::AXStringForRange, AxValue::Range(0, 1)),
        Err(AxErr::Refused)
    );
    assert!(f.log().is_empty(), "{:?}", f.log());
}

#[test]
fn gecko_text_is_not_settable_so_the_engine_needs_takeover() {
    let (mut m, ids) = form("Gecko");
    m.nodes[ids.entry].dead_editable = true;
    let f = serve(m, None);
    let ax = backend(&f);
    let e = el(ids.entry);
    assert!(!ax.settable(&e, attr::AXValue).unwrap());
    assert!(!ax.settable(&e, attr::AXSelectedText).unwrap());
    assert_eq!(
        ax.set_attr(&e, attr::AXValue, AxValue::Str("x".into())),
        Err(AxErr::AttributeUnsupported)
    );
    assert!(f.log().is_empty(), "{:?}", f.log());
}

#[test]
fn a_range_value_is_set_and_stepped_within_bounds() {
    let (f, ids) = gtk_form();
    let ax = backend(&f);
    let s = el(ids.slider);
    assert!(ax.settable(&s, attr::AXValue).unwrap());
    ax.set_attr(&s, attr::AXValue, AxValue::Float(7.5)).unwrap();
    assert_eq!(f.node(ids.slider).value, 7.5);
    assert_eq!(
        ax.set_attr(&s, attr::AXValue, AxValue::Float(11.0)),
        Err(AxErr::IllegalArgument)
    );
    ax.perform(&s, action::AXIncrement).unwrap();
    assert_eq!(f.node(ids.slider).value, 8.5);
    ax.perform(&s, action::AXDecrement).unwrap();
    ax.perform(&s, action::AXDecrement).unwrap();
    assert_eq!(f.node(ids.slider).value, 6.5);
    f.update(|m| m.nodes[ids.slider].value = 10.0);
    let before = f.log().len();
    // At the top: nothing to do, nothing sent.
    ax.perform(&s, action::AXIncrement).unwrap();
    assert_eq!(f.log().len(), before);
}

#[test]
fn rows_are_selected_in_their_container() {
    let (f, ids) = gtk_form();
    let ax = backend(&f);
    let row = el(ids.rows[1]);
    assert!(ax.settable(&row, attr::AXSelected).unwrap());
    // GTK4 rows have no action: press is not supported, select is.
    assert_eq!(
        ax.perform(&row, action::AXPress),
        Err(AxErr::ActionUnsupported)
    );
    ax.set_attr(&row, attr::AXSelected, AxValue::Bool(true))
        .unwrap();
    assert!(f.node(ids.rows[1]).states & bit(SELECTED) != 0);
    assert!(f.log().contains(&format!("SelectChild {} 1", ids.list)));
    let list = el(ids.list);
    assert!(ax.settable(&list, attr::AXSelectedChildren).unwrap());
    ax.set_attr(
        &list,
        attr::AXSelectedChildren,
        AxValue::List(vec![AxValue::El(el(ids.rows[2]))]),
    )
    .unwrap();
    assert!(f.node(ids.rows[1]).states & bit(SELECTED) == 0);
    assert!(f.node(ids.rows[2]).states & bit(SELECTED) != 0);
    // A child of another container is not part of this selection.
    assert_eq!(
        ax.set_attr(
            &list,
            attr::AXSelectedRows,
            AxValue::List(vec![AxValue::El(el(ids.button))])
        ),
        Err(AxErr::IllegalArgument)
    );
    // Something that is in no selection container.
    assert!(!ax.settable(&el(ids.button), attr::AXSelected).unwrap());
}

#[test]
fn a_selection_the_app_moved_elsewhere_reads_back_unselected() {
    let (mut m, ids) = form("GTK");
    m.nodes[ids.list].selects_wrong_row = true;
    let f = serve(m, None);
    let ax = backend(&f);
    // The app says yes; the engine's read back of AXSelected finds the
    // asked row unselected and calls it unverifiable.
    ax.set_attr(&el(ids.rows[0]), attr::AXSelected, AxValue::Bool(true))
        .unwrap();
    assert!(f.node(ids.rows[0]).states & bit(SELECTED) == 0);
    assert!(f.node(ids.rows[1]).states & bit(SELECTED) != 0);
}

#[test]
fn hit_testing_is_window_relative_and_goes_deep() {
    let (f, ids) = gtk_form();
    let ax = backend(&f);
    let app = el(0);
    let w = el(ids.window);
    assert_eq!(ax.element_at(&app, 20.0, 20.0), Err(AxErr::IllegalArgument));
    assert_eq!(
        ax.element_at_in(&app, &w, 20.0, 20.0).unwrap(),
        Some(el(ids.button))
    );
    // Through the list into its second row.
    assert_eq!(
        ax.element_at_in(&app, &w, 50.0, 250.0).unwrap(),
        Some(el(ids.rows[1]))
    );
    assert_eq!(ax.element_at_in(&app, &w, 700.0, 500.0).unwrap(), None);
    assert_eq!(
        ax.element_at_in(&app, &w, f64::NAN, 1.0),
        Err(AxErr::IllegalArgument)
    );
}

#[test]
fn text_ranges_read_strings_and_bounds_with_embedded_objects() {
    let (f, ids) = gtk_form();
    let ax = backend(&f);
    let e = el(ids.entry);
    assert_eq!(
        ax.param_attr(&e, param::AXStringForRange, AxValue::Range(1, 3))
            .unwrap(),
        Some(AxValue::Str("ell".into()))
    );
    assert_eq!(
        ax.param_attr(&e, param::AXBoundsForRange, AxValue::Range(1, 2))
            .unwrap(),
        Some(AxValue::Rect(Rect::new(18.0, 90.0, 16.0, 30.0)))
    );
    assert_eq!(
        ax.param_attr(&e, param::AXStringForRange, AxValue::Range(4, 9)),
        Err(AxErr::IllegalArgument)
    );
    assert_eq!(
        ax.param_attr(&e, param::AXRangeForLine, AxValue::Int(0)),
        Err(AxErr::AttributeUnsupported)
    );
    // "Go to \u{FFFC} now": the embedded link reads as its text.
    let d = el(ids.doc);
    assert_eq!(
        ax.param_attr(&d, param::AXStringForRange, AxValue::Range(0, 11))
            .unwrap(),
        Some(AxValue::Str("Go to the page now".into()))
    );
    assert_eq!(
        ax.param_attr(
            &el(ids.button),
            param::AXStringForRange,
            AxValue::Range(0, 1)
        ),
        Err(AxErr::AttributeUnsupported)
    );
}

#[test]
fn a_destructive_window_action_is_refused_with_nothing_sent() {
    let (f, ids) = gtk_form();
    let policy = Arc::new(Patterns::default());
    let ax = AtspiAx::new(f.conn.clone(), policy.clone());
    let actions = gtk_actions::window_actions(&f.conn, &el(ids.window)).unwrap();
    let names: Vec<&str> = actions.iter().map(|(_, n)| n.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "window.close",
            "window.minimize",
            "window.toggle-maximized",
            "win.show-preferences",
            "view.move-to-trash"
        ]
    );
    let trash = &actions[4].0;
    assert_eq!(ax.perform(trash, action::AXPress), Err(AxErr::Refused));
    assert_eq!(ax_err_to_code(AxErr::Refused), ErrorCode::RefusedApp);
    assert!(f.log().is_empty(), "{:?}", f.log());
    assert_eq!(*policy.asked.lock().unwrap(), vec!["view.move-to-trash"]);
    // An allowed app action goes through route (a) on the window.
    ax.perform(&actions[3].0, action::AXPress).unwrap();
    assert_eq!(
        f.log(),
        vec![format!("DoAction {} win.show-preferences", ids.window)]
    );
    // A synthetic element never reaches the bus as an object.
    assert!(!ax.settable(&actions[3].0, attr::AXValue).unwrap());
    assert_eq!(
        ax.perform(&actions[3].0, action::AXShowMenu),
        Err(AxErr::ActionUnsupported)
    );
}

#[test]
fn window_buttons_close_and_zoom_but_minimize_is_refused() {
    let (f, ids) = gtk_form();
    let ax = backend(&f);
    let w = el(ids.window);
    let close = gtk_actions::window_button(&f.conn, &w, gtk_actions::CLOSE)
        .unwrap()
        .unwrap();
    let zoom = gtk_actions::window_button(&f.conn, &w, gtk_actions::TOGGLE_MAXIMIZED)
        .unwrap()
        .unwrap();
    ax.perform(&close, action::AXPress).unwrap();
    ax.perform(&zoom, action::AXPress).unwrap();
    assert_eq!(
        f.log(),
        vec![
            format!("DoAction {} window.close", ids.window),
            format!("DoAction {} window.toggle-maximized", ids.window)
        ]
    );
    // Minimize: settable so the engine asks, and refused (decision 8).
    assert!(ax.settable(&w, attr::AXMinimized).unwrap());
    assert_eq!(
        ax.set_attr(&w, attr::AXMinimized, AxValue::Bool(true)),
        Err(AxErr::Refused)
    );
    let min = gtk_actions::window_button(&f.conn, &w, gtk_actions::MINIMIZE)
        .unwrap()
        .unwrap();
    assert_eq!(ax.perform(&min, action::AXPress), Err(AxErr::Refused));
    assert_eq!(f.log().len(), 2);
    // A frame with no window actions (Firefox, LibreOffice) has no buttons.
    assert_eq!(
        gtk_actions::window_button(&f.conn, &el(ids.button), gtk_actions::CLOSE).unwrap(),
        None
    );
}

#[test]
fn gtk_actions_on_the_session_bus_are_listed_and_activated_after_the_policy() {
    let (m, _ids) = form("GTK");
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let actions = GtkActions {
        actions: vec![
            ("new-window".into(), true, "".into()),
            ("quit".into(), true, "".into()),
            ("launch-panel".into(), true, "(sav)".into()),
            ("search".into(), false, "s".into()),
        ],
        log: log.clone(),
    };
    let f = serve(m, Some(("/org/gnome/Settings", actions)));
    let list = gtk_actions::list(&f.conn, "org.gnome.Settings", "/org/gnome/Settings").unwrap();
    let names: Vec<_> = list
        .iter()
        .map(|a| (a.name.as_str(), a.enabled, a.param.as_str()))
        .collect();
    assert_eq!(
        names,
        vec![
            ("app.launch-panel", true, "(sav)"),
            ("app.new-window", true, ""),
            ("app.quit", true, ""),
            ("app.search", false, "s"),
        ]
    );
    let policy = Patterns::default();
    // Route (b) through a synthetic menu item.
    let item = ActionRef {
        owner: BUS.into(),
        route: Route::Bus {
            bus_name: "org.gnome.Settings".into(),
            path: "/org/gnome/Settings".into(),
        },
        action: "app.new-window".into(),
    };
    fm_atspi_live::act::perform(&f.conn, &policy, &item.to_el(), action::AXPress).unwrap();
    // quit is refused and nothing reaches the app.
    let quit = ActionRef {
        action: "app.quit".into(),
        ..item.clone()
    };
    assert_eq!(
        fm_atspi_live::act::perform(&f.conn, &policy, &quit.to_el(), action::AXPress),
        Err(AxErr::Refused)
    );
    // An action with a parameter (Settings launch-panel).
    let param = Value::from(("background", Vec::<Value<'_>>::new()));
    gtk_actions::activate(
        &f.conn,
        &policy,
        Some("org.gnome.Settings"),
        "org.gnome.Settings",
        "/org/gnome/Settings",
        "app.launch-panel",
        Some(param),
    )
    .unwrap();
    assert_eq!(
        *log.lock().unwrap(),
        vec!["Activate new-window 0", "Activate launch-panel 1"]
    );
    // No session bus: the route is not there.
    let (m, _) = form("GTK");
    let bare = serve(m, None);
    assert_eq!(
        gtk_actions::list(&bare.conn, "org.gnome.Settings", "/org/gnome/Settings"),
        Err(AxErr::ActionUnsupported)
    );
}

/// Drains `sub` until `want` events arrived or a second passed.
fn collect(
    sub: &fm_ax_api::observe::Subscription<fm_atspi_live::El>,
    want: usize,
) -> Vec<&'static str> {
    let start = Instant::now();
    let mut got = Vec::new();
    while got.len() < want && start.elapsed() < Duration::from_secs(2) {
        got.extend(sub.drain().into_iter().map(|e| e.notification));
        std::thread::sleep(Duration::from_millis(10));
    }
    got
}

#[test]
fn events_arrive_as_engine_notifications_and_stop_when_dropped() {
    let (f, ids) = gtk_form();
    let sub = events::subscribe_from(&f.conn, 4242, BUS, SETTLE_NOTIFICATIONS).unwrap();
    let row0 = path_of(ids.rows[0]);
    let child = Value::from((BUS, ObjectPath::try_from(row0.as_str()).unwrap()));
    f.emit(
        ids.window,
        "org.a11y.atspi.Event.Window",
        "Create",
        "",
        0,
        Value::from(0i32),
    );
    f.emit(
        ids.entry,
        "org.a11y.atspi.Event.Object",
        "StateChanged",
        "focused",
        1,
        Value::from(0i32),
    );
    f.emit(
        ids.list,
        "org.a11y.atspi.Event.Object",
        "ChildrenChanged",
        "add",
        0,
        child,
    );
    f.emit(
        ids.entry,
        "org.a11y.atspi.Event.Object",
        "TextChanged",
        "insert",
        0,
        Value::from("x"),
    );
    f.emit(
        ids.button,
        "org.a11y.atspi.Event.Object",
        "PropertyChange",
        "accessible-name",
        0,
        Value::from(""),
    );
    // Not asked for by the engine (lost focus): never delivered.
    f.emit(
        ids.entry,
        "org.a11y.atspi.Event.Object",
        "StateChanged",
        "focused",
        0,
        Value::from(0i32),
    );
    let got = collect(&sub, 5);
    assert_eq!(
        got,
        vec![
            n::AXWindowCreated,
            n::AXFocusedUIElementChanged,
            n::AXCreated,
            n::AXValueChanged,
            n::AXTitleChanged
        ]
    );
    // The element of a ChildrenChanged event is the child.
    let row2 = path_of(ids.rows[2]);
    let child = Value::from((BUS, ObjectPath::try_from(row2.as_str()).unwrap()));
    f.emit(
        ids.list,
        "org.a11y.atspi.Event.Object",
        "ChildrenChanged",
        "add",
        0,
        child,
    );
    let start = Instant::now();
    let ev = loop {
        if let Some(e) = sub.try_next() {
            break e;
        }
        assert!(start.elapsed() < Duration::from_secs(2), "no event");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(ev.pid, 4242);
    assert_eq!(ev.element, Some(el(ids.rows[2])));
    drop(sub);
    // The emitter does not fail once nobody listens.
    f.emit(
        ids.window,
        "org.a11y.atspi.Event.Window",
        "Create",
        "",
        0,
        Value::from(0i32),
    );
}

#[test]
fn a_subscription_delivers_only_what_was_asked() {
    let (f, ids) = gtk_form();
    let sub = events::subscribe_from(&f.conn, 1, BUS, &[n::AXWindowCreated]).unwrap();
    f.emit(
        ids.entry,
        "org.a11y.atspi.Event.Object",
        "TextChanged",
        "insert",
        0,
        Value::from("x"),
    );
    f.emit(
        ids.window,
        "org.a11y.atspi.Event.Window",
        "Create",
        "",
        0,
        Value::from(0i32),
    );
    assert_eq!(collect(&sub, 1), vec![n::AXWindowCreated]);
    std::thread::sleep(Duration::from_millis(50));
    assert!(sub.drain().is_empty());
}

#[test]
fn unknown_elements_and_synthetic_ones_never_reach_the_bus() {
    let (f, _ids) = gtk_form();
    let ax = backend(&f);
    let none = fm_atspi_live::El::none();
    assert_eq!(
        ax.perform(&none, action::AXPress),
        Err(AxErr::InvalidElement)
    );
    assert_eq!(
        ax.set_attr(&none, attr::AXValue, AxValue::Str("x".into())),
        Err(AxErr::InvalidElement)
    );
    // An object the app does not have.
    let gone = fm_atspi_live::El::new(BUS, "/org/a11y/atspi/accessible/999");
    assert_eq!(
        ax.perform(&gone, action::AXPress),
        Err(AxErr::InvalidElement)
    );
    assert!(f.log().is_empty());
}
