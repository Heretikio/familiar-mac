//! The reading half of `AtspiAx` and `AtspiPlatform` against the fake
//! AT-SPI peer (LINUX-PACKAGES package 1 "Done when"): apps from the
//! registry, an app, its windows and nested elements (attributes, names,
//! children, extents, actions, window ids, pids), the spike rules (`filler`
//! top-levels, `labelled-by` names, password fields), errors, timeouts,
//! and a recording in the snapshot format. No accessibility bus is needed.

mod read_peer;

use std::sync::Arc;
use std::time::{Duration, Instant};

use fm_atspi_live::{AllowAllActions, AtspiAx, AtspiPlatform, El, ident, states, tree};
use fm_ax_api::fake::FakeAx;
use fm_ax_api::names::{action as act, attr as a, role as r, subrole as sr};
use fm_ax_api::record::{RecordLimits, record};
use fm_ax_api::snapshot::{SnapNode, Snapshot, SnapshotApp};
use fm_ax_api::{AxBackend, AxErr, AxValue, CoordSpace, Platform, Rect};
use read_peer::*;

fn setup() -> (Peer, AtspiAx, AtspiPlatform) {
    let peer = Peer::start(gtk_fixture());
    let ax = AtspiAx::new(peer.conn.clone(), Arc::new(AllowAllActions));
    let pf = AtspiPlatform::new(peer.conn.clone());
    (peer, ax, pf)
}

fn el(bus: &str, path: &str) -> El {
    El::new(bus, path)
}

fn s(v: Option<AxValue<El>>) -> Option<String> {
    v.and_then(|v| v.as_str().map(String::from))
}

fn get(ax: &AtspiAx, e: &El, name: &'static str) -> Option<AxValue<El>> {
    ax.attr(e, name)
        .unwrap_or_else(|err| panic!("{name}: {err}"))
}

#[test]
fn the_registry_lists_apps_with_pids_names_and_no_frontmost() {
    let (_peer, ax, pf) = setup();
    assert!(ax.trusted());
    let apps = pf.running_apps();
    let names: Vec<(i32, &str)> = apps.iter().map(|a| (a.pid, a.name.as_str())).collect();
    assert_eq!(
        names,
        vec![
            (PID as i32, "Familiar Fixture"),
            (OFFICE_PID as i32, "soffice")
        ]
    );
    assert!(apps.iter().all(|a| !a.frontmost));
    // Frontmost is unknown unless proven (spike 2 finding 8).
    assert_eq!(pf.frontmost_pid(), None);
    assert_eq!(ax.app_element(PID as i32), El::root(APP));
    assert!(ax.app_element(999).is_none());
    assert_eq!(ax.coord_space(), CoordSpace::WindowRelative);
}

#[test]
fn the_app_element_reads_as_an_application_with_windows() {
    let (_peer, ax, _) = setup();
    let app = ax.app_element(PID as i32);
    let v = ax
        .attrs(&app, &[a::AXRole, a::AXTitle, a::AXWindows, a::AXChildren])
        .unwrap();
    assert_eq!(s(v[0].clone()).as_deref(), Some(r::AXApplication));
    assert_eq!(s(v[1].clone()).as_deref(), Some("Familiar Fixture"));
    let wins = v[2].clone().unwrap();
    let wins: Vec<&El> = wins
        .as_list()
        .unwrap()
        .iter()
        .filter_map(|x| x.as_el())
        .collect();
    assert_eq!(wins, vec![&el(APP, WIN), &el(APP, DIALOG)]);
    assert_eq!(v[3], v[2]);
    assert_eq!(ax.pid_of(&app), Ok(PID as i32));
    // Not guessed: focus and frontmost are unknown in a headless session.
    assert_eq!(get(&ax, &app, a::AXFocusedWindow), None);
    assert_eq!(get(&ax, &app, a::AXFocusedUIElement), None);
    assert_eq!(get(&ax, &app, a::AXFrontmost), None);
    // The app element has no parent.
    assert_eq!(ax.attr(&app, a::AXParent), Err(AxErr::AttributeUnsupported));
    // GNOME apps have no menu bar: their app actions make a synthetic one
    // (provisional decision 7).
    let bar = get(&ax, &app, a::AXMenuBar).and_then(|v| v.as_el().cloned());
    assert!(
        bar.as_ref()
            .is_some_and(|b| b.path.as_ref() == fm_atspi_live::menus::BAR),
        "{bar:?}"
    );
    assert_eq!(
        ident::toolkit(&ax.conn, &app).as_deref(),
        Some("GTK"),
        "toolkit"
    );
}

#[test]
fn a_top_level_filler_is_a_window_and_a_dialog_is_a_dialog() {
    let (peer, ax, pf) = setup();
    let w = el(APP, WIN);
    let v = ax
        .attrs(
            &w,
            &[
                a::AXRole,
                a::AXSubrole,
                a::AXTitle,
                a::AXFrame,
                a::AXParent,
                a::AXMinimized,
            ],
        )
        .unwrap();
    assert_eq!(s(v[0].clone()).as_deref(), Some(r::AXWindow));
    assert_eq!(s(v[1].clone()).as_deref(), Some(sr::AXStandardWindow));
    assert_eq!(s(v[2].clone()).as_deref(), Some("Familiar Fixture"));
    assert_eq!(v[3], Some(AxValue::Rect(Rect::new(0.0, 0.0, 800.0, 600.0))));
    assert_eq!(v[4], Some(AxValue::El(El::root(APP))));
    assert_eq!(v[5], Some(AxValue::Bool(false)));
    // Extents are asked for in window coordinates.
    assert!(peer.with(|m| m.coord_types.iter().all(|c| *c == 1)));
    let d = el(APP, DIALOG);
    assert_eq!(s(get(&ax, &d, a::AXRole)).as_deref(), Some(r::AXWindow));
    assert_eq!(s(get(&ax, &d, a::AXSubrole)).as_deref(), Some(sr::AXDialog));
    assert_eq!(get(&ax, &d, a::AXModal), Some(AxValue::Bool(true)));
    // The same filler role inside a window is a group.
    assert_eq!(
        s(get(&ax, &el(APP, BOX), a::AXRole)).as_deref(),
        Some(r::AXGroup)
    );
    // Window ids: the backend and the platform agree, and they differ.
    let wid = ax.window_id(&w).unwrap().unwrap();
    let did = ax.window_id(&d).unwrap().unwrap();
    assert_ne!(wid, did);
    let listed = pf.windows();
    let ours: Vec<(u32, i32)> = listed
        .iter()
        .filter(|x| x.pid == PID as i32)
        .map(|x| (x.id, x.pid))
        .collect();
    assert_eq!(ours, vec![(wid, PID as i32), (did, PID as i32)]);
    assert!(listed.iter().all(|x| x.on_screen));
    assert_eq!(listed[0].bounds, Rect::new(0.0, 0.0, 800.0, 600.0));
    // A nested element is not a window.
    assert_eq!(ax.window_id(&el(APP, SAVE)), Ok(None));
    // Window actions are GTK app actions, not AX actions (package 2).
    assert_eq!(ax.action_names(&w), Ok(vec![]));
}

#[test]
fn a_nested_button_reads_in_full() {
    let (_peer, ax, _) = setup();
    let b = el(APP, SAVE);
    let v = ax
        .attrs(
            &b,
            &[
                a::AXRole,
                a::AXSubrole,
                a::AXRoleDescription,
                a::AXTitle,
                a::AXDescription,
                a::AXIdentifier,
                a::AXEnabled,
                a::AXFocused,
                a::AXFrame,
                a::AXPosition,
                a::AXSize,
                a::AXChildren,
                a::AXParent,
                a::AXWindow,
                a::AXHelp,
                a::AXURL,
            ],
        )
        .unwrap();
    assert_eq!(s(v[0].clone()).as_deref(), Some(r::AXButton));
    assert_eq!(v[1], None);
    assert_eq!(s(v[2].clone()).as_deref(), Some("button"));
    assert_eq!(s(v[3].clone()).as_deref(), Some("Save"));
    assert_eq!(s(v[4].clone()).as_deref(), Some("Saves the form"));
    assert_eq!(s(v[5].clone()).as_deref(), Some("save-button"));
    assert_eq!(v[6], Some(AxValue::Bool(true)));
    assert_eq!(v[7], Some(AxValue::Bool(false)));
    assert_eq!(v[8], Some(AxValue::Rect(Rect::new(20.0, 40.0, 80.0, 30.0))));
    assert_eq!(v[9], Some(AxValue::Point(20.0, 40.0)));
    assert_eq!(v[10], Some(AxValue::Size(80.0, 30.0)));
    assert_eq!(v[11], Some(AxValue::List(vec![])));
    assert_eq!(v[12], Some(AxValue::El(el(APP, BOX))));
    assert_eq!(v[13], Some(AxValue::El(el(APP, WIN))));
    assert_eq!(v[14], None);
    assert_eq!(v[15], None);
    assert_eq!(ax.action_names(&b), Ok(vec![act::AXPress.to_string()]));
    assert_eq!(ax.pid_of(&b), Ok(PID as i32));
    assert_eq!(ax.window_id(&b), Ok(None));
    let names = ax.attr_names(&b).unwrap();
    for n in [a::AXRole, a::AXTitle, a::AXFrame, a::AXParent, a::AXEnabled] {
        assert!(names.iter().any(|x| x == n), "{n} in {names:?}");
    }
    assert!(!names.iter().any(|x| x == a::AXValue), "{names:?}");
    // An unknown attribute is unsupported alone, empty in a batch.
    assert_eq!(ax.attr(&b, a::AXRows), Ok(None));
    assert_eq!(ax.attr(&b, a::AXEdited), Err(AxErr::AttributeUnsupported));
    assert_eq!(ax.attrs(&b, &[a::AXEdited]).unwrap(), vec![None]);
}

#[test]
fn nameless_menu_items_take_their_labelled_by_label() {
    let (_peer, ax, _) = setup();
    let item = el(APP, MENU_ITEM);
    assert_eq!(
        s(get(&ax, &item, a::AXRole)).as_deref(),
        Some(r::AXMenuItem)
    );
    assert_eq!(
        s(get(&ax, &item, a::AXTitle)).as_deref(),
        Some("Open\u{2026}")
    );
    assert_eq!(
        get(&ax, &item, a::AXTitleUIElement),
        Some(AxValue::El(el(APP, MENU_LABEL)))
    );
    // `app.open` is a GTK action name: not an AX action.
    assert_eq!(ax.action_names(&item), Ok(vec![act::AXPress.to_string()]));
    // The raw AT-SPI action list keeps it, for package 2.
    assert_eq!(
        tree::atspi_actions(&ax.conn, &item).unwrap(),
        vec!["click".to_string(), "app.open".to_string()]
    );
    // An element with a name of its own does not look for a label.
    let save = el(APP, SAVE);
    assert_eq!(get(&ax, &save, a::AXTitleUIElement), None);
}

#[test]
fn password_fields_never_give_their_text() {
    let (peer, ax, _) = setup();
    let p = el(APP, PASSWORD);
    let v = ax
        .attrs(
            &p,
            &[
                a::AXRole,
                a::AXSubrole,
                a::AXValue,
                a::AXSelectedText,
                a::AXSelectedTextRange,
                a::AXNumberOfCharacters,
                a::AXTitle,
            ],
        )
        .unwrap();
    assert_eq!(s(v[0].clone()).as_deref(), Some(r::AXTextField));
    assert_eq!(s(v[1].clone()).as_deref(), Some(sr::AXSecureTextField));
    assert_eq!(&v[2..6], &[None, None, None, None]);
    assert_eq!(s(v[6].clone()).as_deref(), Some("Password"));
    // No text call was even made on it.
    let text_calls: Vec<String> = peer
        .calls()
        .into_iter()
        .filter(|c| c.contains(PASSWORD) && c.contains("Text"))
        .collect();
    assert!(text_calls.is_empty(), "{text_calls:?}");
    let names = ax.attr_names(&p).unwrap();
    assert!(!names.iter().any(|n| n == a::AXSelectedText), "{names:?}");
}

#[test]
fn text_fields_read_value_selection_and_placeholder() {
    let (_peer, ax, _) = setup();
    let e = el(APP, ENTRY);
    let v = ax
        .attrs(
            &e,
            &[
                a::AXRole,
                a::AXValue,
                a::AXSelectedText,
                a::AXSelectedTextRange,
                a::AXNumberOfCharacters,
                a::AXPlaceholderValue,
                a::AXFocused,
            ],
        )
        .unwrap();
    assert_eq!(s(v[0].clone()).as_deref(), Some(r::AXTextField));
    assert_eq!(s(v[1].clone()).as_deref(), Some("hello"));
    assert_eq!(s(v[2].clone()).as_deref(), Some("el"));
    assert_eq!(v[3], Some(AxValue::Range(1, 2)));
    assert_eq!(v[4], Some(AxValue::Int(5)));
    assert_eq!(s(v[5].clone()).as_deref(), Some("Your name"));
    assert_eq!(v[6], Some(AxValue::Bool(true)));
    // `activate` on a text field confirms it.
    assert_eq!(ax.action_names(&e), Ok(vec![act::AXConfirm.to_string()]));
    // A multi-line editable text is a text area; with no selection the
    // range is the caret.
    let t = el(APP, TEXT_VIEW);
    assert_eq!(s(get(&ax, &t, a::AXRole)).as_deref(), Some(r::AXTextArea));
    assert_eq!(
        s(get(&ax, &t, a::AXValue)).as_deref(),
        Some("line one\nline two")
    );
    assert_eq!(
        get(&ax, &t, a::AXSelectedTextRange),
        Some(AxValue::Range(0, 0))
    );
    assert_eq!(s(get(&ax, &t, a::AXSelectedText)).as_deref(), Some(""));
}

#[test]
fn toggles_ranges_labels_and_lists() {
    let (_peer, ax, _) = setup();
    let c = el(APP, CHECK);
    assert_eq!(s(get(&ax, &c, a::AXRole)).as_deref(), Some(r::AXCheckBox));
    assert_eq!(get(&ax, &c, a::AXValue), Some(AxValue::Int(1)));
    let sw = el(APP, SWITCH);
    assert_eq!(s(get(&ax, &sw, a::AXRole)).as_deref(), Some(r::AXCheckBox));
    assert_eq!(
        s(get(&ax, &sw, a::AXSubrole)).as_deref(),
        Some(sr::AXToggle)
    );
    assert_eq!(get(&ax, &sw, a::AXValue), Some(AxValue::Int(0)));
    let sl = el(APP, SLIDER);
    assert_eq!(s(get(&ax, &sl, a::AXRole)).as_deref(), Some(r::AXSlider));
    assert_eq!(get(&ax, &sl, a::AXValue), Some(AxValue::Float(40.0)));
    assert_eq!(get(&ax, &sl, a::AXMinValue), Some(AxValue::Float(0.0)));
    assert_eq!(get(&ax, &sl, a::AXMaxValue), Some(AxValue::Float(100.0)));
    assert_eq!(
        ax.action_names(&sl),
        Ok(vec![
            act::AXIncrement.to_string(),
            act::AXDecrement.to_string()
        ])
    );
    // A label is static text: its text is its value, it has no title.
    let l = el(APP, LABEL);
    assert_eq!(s(get(&ax, &l, a::AXRole)).as_deref(), Some(r::AXStaticText));
    assert_eq!(
        s(get(&ax, &l, a::AXValue)).as_deref(),
        Some("Welcome to the fixture")
    );
    assert_eq!(get(&ax, &l, a::AXTitle), None);
    // GTK4's drop-down is a pop-up button.
    let dd = el(APP, DROP_DOWN);
    assert_eq!(
        s(get(&ax, &dd, a::AXRole)).as_deref(),
        Some(r::AXPopUpButton)
    );
    // Lists: rows, selection, and the selected children.
    let list = el(APP, LIST);
    assert_eq!(s(get(&ax, &list, a::AXRole)).as_deref(), Some(r::AXList));
    assert_eq!(
        get(&ax, &list, a::AXSelectedChildren),
        Some(AxValue::List(vec![AxValue::El(el(APP, ROW_B))]))
    );
    let ra = el(APP, ROW_A);
    assert_eq!(s(get(&ax, &ra, a::AXRole)).as_deref(), Some(r::AXRow));
    assert_eq!(get(&ax, &ra, a::AXSelected), Some(AxValue::Bool(false)));
    assert_eq!(
        get(&ax, &el(APP, ROW_B), a::AXSelected),
        Some(AxValue::Bool(true))
    );
    assert_eq!(get(&ax, &el(APP, ROW_B), a::AXIndex), Some(AxValue::Int(1)));
    // A button cannot be selected: no AXSelected at all.
    assert_eq!(get(&ax, &el(APP, SAVE), a::AXSelected), None);
}

#[test]
fn a_menu_bar_is_found_inside_the_frame() {
    let (_peer, ax, _) = setup();
    let app = ax.app_element(OFFICE_PID as i32);
    assert_eq!(app, El::root(OFFICE));
    assert_eq!(
        get(&ax, &app, a::AXMenuBar),
        Some(AxValue::El(el(OFFICE, OFFICE_BAR)))
    );
    assert_eq!(
        s(get(&ax, &el(OFFICE, OFFICE_BAR), a::AXRole)).as_deref(),
        Some(r::AXMenuBar)
    );
    // A menu in the menu bar is a menu bar item.
    let file = el(OFFICE, OFFICE_FILE);
    assert_eq!(
        s(get(&ax, &file, a::AXRole)).as_deref(),
        Some(r::AXMenuBarItem)
    );
    assert_eq!(s(get(&ax, &file, a::AXTitle)).as_deref(), Some("File"));
    // The frame is a standard window.
    let f = el(OFFICE, OFFICE_FRAME);
    assert_eq!(
        s(get(&ax, &f, a::AXSubrole)).as_deref(),
        Some(sr::AXStandardWindow)
    );
    assert_eq!(
        ident::toolkit(&ax.conn, &app).as_deref(),
        Some("LibreOffice")
    );
}

#[test]
fn gone_and_defunct_elements_are_invalid() {
    let (peer, ax, _) = setup();
    let b = el(APP, SAVE);
    peer.with(|m| m.remove(APP, SAVE));
    assert_eq!(ax.attrs(&b, &[a::AXRole]), Err(AxErr::InvalidElement));
    assert_eq!(ax.attr(&b, a::AXTitle), Err(AxErr::InvalidElement));
    assert_eq!(ax.action_names(&b), Err(AxErr::InvalidElement));
    let e = el(APP, ENTRY);
    peer.with(|m| m.get_mut(APP, ENTRY).states.push(atspi::State::Defunct));
    assert_eq!(ax.attrs(&e, &[a::AXRole]), Err(AxErr::InvalidElement));
    assert_eq!(
        states::state_names(&ax.conn, &e),
        Err(AxErr::InvalidElement)
    );
    assert_eq!(
        ax.attrs(&El::none(), &[a::AXRole]),
        Err(AxErr::InvalidElement)
    );
    assert_eq!(ax.pid_of(&El::none()), Err(AxErr::InvalidElement));
    // A vanished app's pid is unknown.
    assert_eq!(ax.pid_of(&El::root(":1.999")), Err(AxErr::InvalidElement));
}

#[test]
fn an_app_that_does_not_answer_times_out() {
    let (peer, ax, _) = setup();
    peer.with(|m| m.get_mut(APP, SAVE).hang = true);
    ax.set_timeout(0.1);
    assert_eq!(peer.conn.timeout(), Duration::from_millis(100));
    let start = Instant::now();
    assert_eq!(
        ax.attrs(&el(APP, SAVE), &[a::AXRole, a::AXTitle]),
        Err(AxErr::CannotComplete)
    );
    let took = start.elapsed();
    assert!(took >= Duration::from_millis(100), "{took:?}");
    assert!(took < Duration::from_secs(2), "{took:?}");
    // Other elements still answer.
    assert_eq!(
        s(get(&ax, &el(APP, ENTRY), a::AXRole)).as_deref(),
        Some(r::AXTextField)
    );
}

#[test]
fn apps_without_get_all_are_read_property_by_property() {
    let (peer, ax, _) = setup();
    peer.with(|m| m.get_mut(APP, SAVE).no_get_all = true);
    let b = el(APP, SAVE);
    assert_eq!(s(get(&ax, &b, a::AXTitle)).as_deref(), Some("Save"));
    assert_eq!(get(&ax, &b, a::AXParent), Some(AxValue::El(el(APP, BOX))));
}

#[test]
fn state_names_are_lower_case_words() {
    let (_peer, ax, _) = setup();
    let n = states::state_names(&ax.conn, &el(APP, CHECK)).unwrap();
    for w in ["enabled", "sensitive", "checked", "checkable"] {
        assert!(n.iter().any(|x| x == w), "{w} in {n:?}");
    }
}

fn shape(n: &SnapNode, depth: usize, out: &mut Vec<String>) {
    let title = n
        .attrs
        .get("AXTitle")
        .or_else(|| n.attrs.get("AXValue"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    out.push(format!("{}{} {}", "  ".repeat(depth), n.role, title));
    for c in &n.children {
        shape(c, depth + 1, out);
    }
}

fn record_fixture(ax: &AtspiAx) -> Snapshot {
    let app = SnapshotApp {
        pid: PID as i32,
        bundle_id: Some("org.familiar.Fixture".into()),
        name: "Familiar Fixture".into(),
    };
    let rec = record(ax, app, RecordLimits::default()).unwrap();
    assert!(!rec.truncated);
    rec.snapshot
}

#[test]
fn a_recording_is_a_snapshot_fake_ax_loads() {
    let (_peer, ax, _) = setup();
    let snap = record_fixture(&ax);
    let json = snap.to_json_pretty();
    assert!(!json.contains("hunter2"), "{json}");
    assert!(json.contains(sr::AXSecureTextField));
    let mut lines = Vec::new();
    shape(&snap.root, 0, &mut lines);
    let want = [
        "AXApplication Familiar Fixture",
        "  AXWindow Familiar Fixture",
        "    AXGroup ",
        "      AXButton Save",
        "      AXTextField Name",
        "      AXTextField Password",
        "      AXCheckBox Subscribe",
        "      AXCheckBox Dark mode",
        "      AXSlider Volume",
        "      AXStaticText Welcome to the fixture",
        "      AXPopUpButton Colour",
        "      AXCheckBox Main Menu",
        "        AXMenu ",
        "          AXMenuItem Open\u{2026}",
        "      AXList Places",
        "        AXRow Home",
        "        AXRow Documents",
        "      AXTextArea Notes",
        "  AXWindow Preferences",
    ];
    assert_eq!(lines, want, "{}", lines.join("\n"));
    // FakeAx loads it and answers the same tree.
    let fake = FakeAx::from_snapshot(Snapshot::from_json(&json).unwrap()).unwrap();
    let root = fake.app_element(PID as i32);
    assert_eq!(
        fake.attr(&root, a::AXRole).unwrap(),
        Some(AxValue::Str(r::AXApplication.into()))
    );
    let wins = fake.attr(&root, a::AXWindows).unwrap().unwrap();
    assert_eq!(wins.as_list().unwrap().len(), 2);
}

/// The committed synthetic snapshot is exactly what the recorder writes
/// for the fake fixture. `UPDATE_SNAPSHOTS=1` rewrites it. Real snapshots
/// recorded on the test machine (package 5) sit beside it and are checked by
/// `read_snapshots.rs`.
#[test]
fn the_synthetic_snapshot_is_current() {
    let (_peer, ax, _) = setup();
    let json = record_fixture(&ax).to_json_pretty() + "\n";
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots/synthetic-gtk-fixture.json");
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
        std::fs::write(&path, &json).unwrap();
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == json,
        "{} is out of date; rerun with UPDATE_SNAPSHOTS=1 and review the diff",
        path.display()
    );
}

#[test]
fn app_ids_come_from_the_session_bus_and_the_lock_state_is_read() {
    let mut m = gtk_fixture();
    m.session_names = vec![
        ("org.freedesktop.portal.Desktop".into(), 77),
        ("org.familiar.Fixture.Helper".into(), PID),
        ("org.familiar.Fixture".into(), PID),
        ("org.libreoffice.LibreOffice".into(), OFFICE_PID),
    ];
    m.locked = Some(false);
    let peer = Peer::start_with_session(m);
    let pf = AtspiPlatform::new(peer.conn.clone());
    let apps = pf.running_apps();
    let ids: Vec<Option<&str>> = apps.iter().map(|a| a.app_id()).collect();
    // The shortest name a pid owns is its app id; shared services are not.
    assert_eq!(
        ids,
        vec![
            Some("org.familiar.Fixture"),
            Some("org.libreoffice.LibreOffice")
        ]
    );
    assert_eq!(pf.screen_locked(), Some(false));
    peer.with(|m| m.locked = Some(true));
    assert_eq!(pf.screen_locked(), Some(true));
    peer.with(|m| m.locked = None);
    assert_eq!(pf.screen_locked(), None);
    // Without a session bus there are no such ids and no lock state.
    let (_p2, _, pf2) = setup();
    assert!(pf2.running_apps().iter().all(|a| a.app_id().is_none()));
    assert_eq!(pf2.screen_locked(), None);
}

#[test]
fn actions_are_named_by_get_name_not_by_the_translated_word() {
    // GTK4 in a German session: GetActions shows "Klick", GetName says "click".
    let (peer, ax, _) = setup();
    peer.with(|m| {
        let o = m.get_mut(APP, SAVE);
        o.actions.clear();
        o.shown_actions.clear();
        *o = std::mem::replace(o, read_peer::Obj::new(atspi::Role::Button))
            .translated_action("click", "Klick");
    });
    let save = el(APP, SAVE);
    assert_eq!(
        tree::atspi_actions(&ax.conn, &save).unwrap(),
        vec!["click".to_string()]
    );
    assert_eq!(ax.action_names(&save), Ok(vec![act::AXPress.to_string()]));
    assert!(
        peer.calls()
            .iter()
            .any(|c| c.ends_with("org.a11y.atspi.Action.GetName")),
        "{:?}",
        peer.calls()
    );
}
