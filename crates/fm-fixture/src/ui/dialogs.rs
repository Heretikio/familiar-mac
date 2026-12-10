//! The dialogs window: a sheet, an alert, a popover, a context menu and a
//! modal panel (DESIGN 15.2). Every opener defers its work to the next turn
//! of the run loop, so an AX press on the opener returns at once instead of
//! waiting for a modal loop to end. The alert is not run modally: a modal
//! alert activates the app (taking the user's focus, which the live tests
//! check stays put) and held the reply to the AX press that opened it. It
//! is shown in front of the dialogs window as the app's key window, and its
//! buttons log and close it.

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, sel};
use objc2_app_kit::{
    NSAlert, NSAlertStyle, NSApplication, NSMenu, NSMenuItem, NSModalResponse,
    NSModalResponseCancel, NSModalResponseOK, NSPanel, NSPopover, NSPopoverBehavior, NSTextField,
    NSView, NSViewController, NSWindow, NSWindowOrderingMode, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSRectEdge, NSSize, NSString};
use serde_json::json;

use super::{
    Watched, after, button, hstack, keep, label, set_id, unwatch, vstack, wake, watch,
    window_named, with,
};

#[derive(Default)]
pub struct DialogState {
    pub sheet: Option<Retained<NSWindow>>,
    pub alert: Option<Retained<NSAlert>>,
    pub panel: Option<Retained<NSPanel>>,
    pub popover: Option<Retained<NSPopover>>,
    pub context_menu: Option<Retained<NSMenu>>,
}

pub fn build(mtm: MainThreadMarker) -> Retained<NSWindow> {
    let win = super::window(mtm, "Fixture Dialogs", "dialogs", 380.0, 320.0);
    let sheet = button(mtm, "Show Sheet", "dialogs.sheet.open");
    let alert = button(mtm, "Show Alert", "dialogs.alert.open");
    let popover = button(mtm, "Show Popover", "dialogs.popover.open");
    let panel = button(mtm, "Show Panel", "dialogs.panel.open");

    let target = with(|s| s.target.clone());
    let context = label(mtm, "Context Target (right-click)");
    set_id(&context, "dialogs.context");
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Context"));
    menu.setAutoenablesItems(false);
    for (title, id) in [
        ("Copy Item", "dialogs.context.copy"),
        ("Rename Item", "dialogs.context.rename"),
    ] {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(sel!(fmAction:)),
                &NSString::from_str(""),
            )
        };
        unsafe { item.setTarget(Some(&target)) };
        super::menus::set_item_id(&item, id);
        menu.addItem(&item);
    }
    unsafe { context.setMenu(Some(&menu)) };
    with(|s| s.dialogs.context_menu = Some(menu.clone()));

    let content = vstack(
        mtm,
        &[
            &label(mtm, "Dialogs"),
            &sheet,
            &alert,
            &popover,
            &panel,
            &context,
        ],
    );
    win.setContentView(Some(&content));
    win
}

pub fn on_action(id: &str, mtm: MainThreadMarker) {
    match id {
        "dialogs.sheet.open" => {
            super::log("action", Some(id), None);
            after(0.0, move || open_sheet(mtm));
        }
        "dialogs.sheet.ok" | "dialogs.sheet.cancel" => {
            let code = if id.ends_with("ok") {
                NSModalResponseOK
            } else {
                NSModalResponseCancel
            };
            super::log("action", Some(id), None);
            let (parent, sheet) = (window_named("dialogs"), with(|s| s.dialogs.sheet.clone()));
            if let (Some(p), Some(sh)) = (parent, sheet) {
                p.endSheet_returnCode(&sh, code);
            }
        }
        "dialogs.alert.open" => {
            super::log("action", Some(id), None);
            after(0.0, move || run_alert(mtm));
        }
        "dialogs.alert.delete" | "dialogs.alert.keep" => {
            if let Some(a) = with(|s| s.dialogs.alert.take()) {
                a.window().orderOut(None);
                let result = if id.ends_with("delete") {
                    "delete"
                } else {
                    "keep"
                };
                super::log("close", Some("dialogs.alert"), Some(json!(result)));
            }
        }
        "dialogs.popover.open" => {
            super::log("action", Some(id), None);
            after(0.0, move || show_popover(mtm));
        }
        "dialogs.popover.action" => {
            super::log("action", Some(id), None);
            if let Some(p) = with(|s| s.dialogs.popover.take()) {
                unsafe { p.performClose(None) };
                super::log("close", Some("dialogs.popover"), Some(json!("action")));
            }
        }
        "dialogs.panel.open" => {
            super::log("action", Some(id), None);
            after(0.0, move || run_panel(mtm));
        }
        "dialogs.panel.confirm" | "dialogs.panel.dismiss" => {
            super::log("action", Some(id), None);
            let code = if id.ends_with("confirm") {
                NSModalResponseOK
            } else {
                NSModalResponseCancel
            };
            NSApplication::sharedApplication(mtm).stopModalWithCode(code);
            wake(mtm);
        }
        "dialogs.context.copy" | "dialogs.context.rename" => {
            super::log("menu", Some(id), None);
        }
        _ => {}
    }
}

fn open_sheet(mtm: MainThreadMarker) {
    let Some(parent) = window_named("dialogs") else {
        return;
    };
    if parent.attachedSheet().is_some() {
        return;
    }
    let sheet = super::window(mtm, "Rename", "dialogs.sheet", 320.0, 140.0);
    let field = NSTextField::textFieldWithString(&NSString::from_str("Untitled"), mtm);
    set_id(&field, "dialogs.sheet.field");
    field.setFrameSize(NSSize::new(200.0, 22.0));
    watch("dialogs.sheet.field", Watched::Text(field.clone()));
    let ok = button(mtm, "OK", "dialogs.sheet.ok");
    ok.setKeyEquivalent(&NSString::from_str("\r"));
    let cancel = button(mtm, "Cancel", "dialogs.sheet.cancel");
    cancel.setKeyEquivalent(&NSString::from_str("\u{1b}"));
    let buttons = hstack(mtm, &[&cancel, &ok]);
    let content = vstack(mtm, &[&label(mtm, "New name:"), &field, &buttons]);
    sheet.setContentView(Some(&content));
    if super::quiet() {
        sheet.setAlphaValue(0.0);
    }
    with(|s| s.dialogs.sheet = Some(sheet.clone()));

    let done = RcBlock::new(move |code: NSModalResponse| {
        let result = if code == NSModalResponseOK {
            "ok"
        } else {
            "cancel"
        };
        let value = with(|s| {
            s.watched
                .iter()
                .find(|(i, _)| i == "dialogs.sheet.field")
                .map(|(_, w)| w.value())
        });
        super::poll();
        unwatch("dialogs.sheet.field");
        let sheet = with(|s| s.dialogs.sheet.take());
        if let Some(sh) = sheet {
            sh.orderOut(None);
        }
        super::log(
            "close",
            Some("dialogs.sheet"),
            Some(json!({ "result": result, "field": value })),
        );
    });
    parent.beginSheet_completionHandler(&sheet, Some(&done));
    super::log("open", Some("dialogs.sheet"), None);
}

fn run_alert(mtm: MainThreadMarker) {
    if with(|s| s.dialogs.alert.is_some()) {
        return;
    }
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Delete the item?"));
    alert.setInformativeText(&NSString::from_str("This cannot be undone."));
    alert.setAlertStyle(NSAlertStyle::Warning);
    let delete = alert.addButtonWithTitle(&NSString::from_str("Delete"));
    set_id(&delete, "dialogs.alert.delete");
    let keep_b = alert.addButtonWithTitle(&NSString::from_str("Keep"));
    set_id(&keep_b, "dialogs.alert.keep");
    let target = with(|s| s.target.clone());
    for b in [&delete, &keep_b] {
        unsafe {
            b.setTarget(Some(&target));
            b.setAction(Some(sel!(fmAction:)));
        }
    }
    alert.layout();
    with(|s| s.dialogs.alert = Some(alert.clone()));
    let w = alert.window();
    if super::quiet() {
        w.setAlphaValue(0.0);
    }
    // In front of the dialogs window only (not of other apps), and the
    // app's key window, without activating the app.
    match window_named("dialogs") {
        Some(parent) => {
            w.orderWindow_relativeTo(NSWindowOrderingMode::Above, parent.windowNumber())
        }
        None => w.orderBack(None),
    }
    w.makeKeyWindow();
    super::log("open", Some("dialogs.alert"), None);
}

fn show_popover(mtm: MainThreadMarker) {
    if with(|s| s.dialogs.popover.is_some()) {
        return;
    }
    let Some(anchor) = super::button_named("dialogs.popover.open") else {
        return;
    };
    let action = button(mtm, "Popover Action", "dialogs.popover.action");
    let content = vstack(mtm, &[&label(mtm, "Popover"), &action]);
    content.setFrameSize(NSSize::new(200.0, 90.0));
    let vc = NSViewController::new(mtm);
    vc.setView(&content);
    let pop = NSPopover::new(mtm);
    pop.setContentViewController(Some(&vc));
    pop.setBehavior(NSPopoverBehavior::ApplicationDefined);
    keep(&vc);
    with(|s| s.dialogs.popover = Some(pop.clone()));
    let bounds = anchor.bounds();
    let anchor_view: &NSView = &anchor;
    pop.showRelativeToRect_ofView_preferredEdge(bounds, anchor_view, NSRectEdge::MaxY);
    if super::quiet()
        && let Some(w) = content.window()
    {
        w.setAlphaValue(0.0);
    }
    super::log("open", Some("dialogs.popover"), None);
}

fn run_panel(mtm: MainThreadMarker) {
    if with(|s| s.dialogs.panel.is_some()) {
        return;
    }
    let style = NSWindowStyleMask::Titled;
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(300.0, 120.0)),
        style,
        objc2_app_kit::NSBackingStoreType::Buffered,
        false,
    );
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setTitle(&NSString::from_str("Confirm Panel"));
    let confirm = button(mtm, "Confirm", "dialogs.panel.confirm");
    confirm.setKeyEquivalent(&NSString::from_str("\r"));
    let dismiss = button(mtm, "Dismiss", "dialogs.panel.dismiss");
    let content = vstack(
        mtm,
        &[
            &label(mtm, "Apply the change?"),
            &hstack(mtm, &[&dismiss, &confirm]),
        ],
    );
    panel.setContentView(Some(&content));
    panel.center();
    if super::quiet() {
        panel.setAlphaValue(0.0);
    }
    with(|s| s.dialogs.panel = Some(panel.clone()));
    super::log("open", Some("dialogs.panel"), None);
    let app = NSApplication::sharedApplication(mtm);
    let code = app.runModalForWindow(&panel);
    panel.orderOut(None);
    with(|s| s.dialogs.panel = None);
    let result = if code == NSModalResponseOK {
        "confirm"
    } else {
        "dismiss"
    };
    super::log("close", Some("dialogs.panel"), Some(json!(result)));
}
