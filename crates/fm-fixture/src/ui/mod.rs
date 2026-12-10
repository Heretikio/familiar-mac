//! The fixture's AppKit side (DESIGN 15.2, 19.7). Everything here runs on
//! the main thread. Controls are plain AppKit controls; one target object
//! receives every action and logs it, and a 100 ms poller logs every value
//! change however it happened (typing, AX writes, code), so the log is the
//! test oracle independent of AX.
//!
//! Every control has an id (`form.name`, `dialogs.sheet.ok`, ...) set both as
//! its NSView identifier and its accessibility identifier, so AX sees it as
//! `AXIdentifier` and the log names it the same way.

pub mod canvas;
pub mod classes;
pub mod dialogs;
pub mod extras;
pub mod form;
pub mod list;
pub mod menus;
pub mod timing;

use std::cell::RefCell;
use std::collections::HashMap;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSBackingStoreType, NSButton, NSComboBox,
    NSControlStateValueOn, NSDatePicker, NSEvent, NSEventModifierFlags, NSEventType,
    NSLayoutAttribute, NSOutlineView, NSPopUpButton, NSScreen, NSSlider, NSStackView, NSStepper,
    NSSwitch, NSTableView, NSTextField, NSTextView, NSUserInterfaceLayoutOrientation, NSView,
    NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{
    NSArray, NSEdgeInsets, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSString,
    NSTimer,
};
use serde_json::{Value, json};

use crate::log::Logger;
use classes::Target;

/// A control whose value the poller watches.
pub enum Watched {
    Text(Retained<NSTextField>),
    Secure(Retained<NSTextField>),
    TextView(Retained<NSTextView>),
    Toggle(Retained<NSButton>),
    Switch(Retained<NSSwitch>),
    Popup(Retained<NSPopUpButton>),
    Combo(Retained<NSComboBox>),
    Slider(Retained<NSSlider>),
    Stepper(Retained<NSStepper>),
    Date(Retained<NSDatePicker>),
    Table(Retained<NSTableView>),
    Outline(Retained<NSOutlineView>),
}

impl Watched {
    /// The event a change is logged as.
    fn event(&self) -> &'static str {
        match self {
            Watched::Table(_) | Watched::Outline(_) => "select",
            _ => "value",
        }
    }

    /// The current value, as logged.
    pub fn value(&self) -> Value {
        match self {
            Watched::Text(t) => json!(t.stringValue().to_string()),
            Watched::Secure(t) => json!({ "len": t.stringValue().to_string().chars().count() }),
            Watched::TextView(t) => json!(t.string().to_string()),
            Watched::Toggle(b) => json!(b.state() == NSControlStateValueOn),
            Watched::Switch(s) => json!(s.state() == NSControlStateValueOn),
            Watched::Popup(p) => json!(p.titleOfSelectedItem().map(|s| s.to_string())),
            Watched::Combo(c) => json!(c.stringValue().to_string()),
            Watched::Slider(s) => json!((s.doubleValue() * 100.0).round() / 100.0),
            Watched::Stepper(s) => json!(s.integerValue()),
            Watched::Date(d) => {
                let secs = d.dateValue().timeIntervalSince1970();
                json!(secs.round() as i64)
            }
            Watched::Table(t) => json!(t.selectedRow()),
            Watched::Outline(o) => {
                let row = o.selectedRow();
                if row < 0 {
                    Value::Null
                } else {
                    let item = o.itemAtRow(row);
                    json!(item.map(|i| describe(&i)))
                }
            }
        }
    }
}

/// A short text for an outline item (our items are NSStrings).
pub fn describe(o: &AnyObject) -> String {
    let s: Retained<NSString> = unsafe { msg_send![o, description] };
    s.to_string()
}

/// Everything the fixture keeps on the main thread.
pub struct State {
    pub log: Logger,
    pub target: Retained<Target>,
    pub slow_ms: u64,
    /// `--selftest`: windows and dialogs are transparent.
    pub quiet: bool,
    pub watched: Vec<(String, Watched)>,
    pub last: HashMap<String, Value>,
    pub windows: Vec<(String, Retained<NSWindow>)>,
    pub buttons: HashMap<String, Retained<NSButton>>,
    pub labels: HashMap<String, Retained<NSTextField>>,
    /// Objects that must stay alive (delegates, menus, timers, popovers).
    pub keep: Vec<Retained<AnyObject>>,
    pub list: list::ListState,
    pub dialogs: dialogs::DialogState,
    pub timing: timing::TimingState,
    pub menus: menus::MenuState,
    pub web: extras::WebState,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Runs `f` with the state. Never call AppKit from inside `f` in a way that
/// can call back into the fixture (actions, modal loops): take what you need
/// out, return, then act.
pub fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| {
        let mut b = s.borrow_mut();
        f(b.as_mut().expect("fixture state is set up"))
    })
}

pub fn install(state: State) {
    STATE.with(|s| *s.borrow_mut() = Some(state));
}

/// Logs one line.
pub fn log(event: &str, control: Option<&str>, value: Option<Value>) {
    with(|s| {
        s.log.log(event, control, value);
    });
}

/// Sets a view's id: NSView identifier and accessibility identifier.
pub fn set_id(view: &NSView, id: &str) {
    let s = NSString::from_str(id);
    unsafe {
        let _: () = msg_send![view, setIdentifier: &*s];
    }
    view.setAccessibilityIdentifier(Some(&s));
}

/// The id of an action's sender (a view or a menu item).
pub fn sender_id(sender: Option<&AnyObject>) -> Option<String> {
    let sender = sender?;
    let id: Option<Retained<NSString>> = unsafe { msg_send![sender, identifier] };
    id.map(|s| s.to_string())
}

/// Registers a control for value polling, remembering its current value so
/// only changes are logged.
pub fn watch(id: &str, w: Watched) {
    with(|s| {
        s.last.insert(id.to_string(), w.value());
        s.watched.push((id.to_string(), w));
    });
}

pub fn unwatch(id: &str) {
    with(|s| {
        s.watched.retain(|(i, _)| i != id);
        s.last.remove(id);
    });
}

/// Compares every watched control with its last logged value and logs changes.
pub fn poll() {
    with(|s| {
        let mut changes = Vec::new();
        for (id, w) in &s.watched {
            let v = w.value();
            if s.last.get(id) != Some(&v) {
                changes.push((id.clone(), w.event(), v));
            }
        }
        for (id, event, v) in changes {
            s.log.log(event, Some(&id), Some(v.clone()));
            s.last.insert(id, v);
        }
    });
}

/// Runs `f` once after `secs` on the main run loop, in the common modes, so it
/// also fires while a modal panel or alert runs.
pub fn after(secs: f64, f: impl FnOnce() + 'static) {
    let cell = RefCell::new(Some(f));
    let block = RcBlock::new(move |_t: std::ptr::NonNull<NSTimer>| {
        if let Some(f) = cell.borrow_mut().take() {
            f();
        }
    });
    let timer = unsafe { NSTimer::timerWithTimeInterval_repeats_block(secs, false, &block) };
    unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
}

/// Runs `f` every `secs` in the common modes, for the life of the process.
pub fn every(secs: f64, f: impl Fn() + 'static) -> Retained<NSTimer> {
    let block = RcBlock::new(move |_t: std::ptr::NonNull<NSTimer>| f());
    let timer = unsafe { NSTimer::timerWithTimeInterval_repeats_block(secs, true, &block) };
    unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
    timer
}

/// Wakes the main event loop after a modal session was stopped from a timer
/// or an AX action: `stopModal` takes effect only when the next event arrives,
/// so this posts an application-defined event to our own queue. It never
/// leaves this process.
pub fn wake(mtm: MainThreadMarker) {
    let ev = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
        NSEventType::ApplicationDefined,
        NSPoint::new(0.0, 0.0),
        NSEventModifierFlags::empty(),
        0.0,
        0,
        None,
        0,
        0,
        0,
    );
    if let Some(ev) = ev {
        NSApplication::sharedApplication(mtm).postEvent_atStart(&ev, false);
    }
}

/// A titled, closable window that is never released on close (objc2 owns it).
pub fn window(mtm: MainThreadMarker, title: &str, id: &str, w: f64, h: f64) -> Retained<NSWindow> {
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, h));
    let win = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            rect,
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { win.setReleasedWhenClosed(false) };
    win.setTitle(&NSString::from_str(title));
    let ident = NSString::from_str(id);
    unsafe {
        let _: () = msg_send![&*win, setIdentifier: &*ident];
    }
    win
}

/// The primary display's height in points. Cocoa global frames start at the
/// primary display's bottom-left and AX and CG positions at its top-left, so
/// this (not `mainScreen`, the screen with the key window, which can be a
/// secondary display) is the height that converts one into the other.
pub fn primary_screen_height(mtm: MainThreadMarker) -> f64 {
    NSScreen::screens(mtm)
        .firstObject()
        .map(|s| s.frame().size.height)
        .unwrap_or(900.0)
}

/// Places a window by its top-left corner, in points from the primary
/// display's top-left (the AX and CG origin).
pub fn place(mtm: MainThreadMarker, win: &NSWindow, x: f64, y: f64) {
    let h = primary_screen_height(mtm);
    win.setFrameTopLeftPoint(NSPoint::new(x, h - y));
}

pub fn label(mtm: MainThreadMarker, text: &str) -> Retained<NSTextField> {
    NSTextField::labelWithString(&NSString::from_str(text), mtm)
}

/// A button with an id whose action goes to the target.
pub fn button(mtm: MainThreadMarker, title: &str, id: &str) -> Retained<NSButton> {
    let target = with(|s| s.target.clone());
    let b = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str(title),
            Some(&target),
            Some(sel!(fmAction:)),
            mtm,
        )
    };
    set_id(&b, id);
    with(|s| s.buttons.insert(id.to_string(), b.clone()));
    b
}

pub fn stack(
    mtm: MainThreadMarker,
    views: &[&NSView],
    orientation: NSUserInterfaceLayoutOrientation,
) -> Retained<NSStackView> {
    let arr = NSArray::from_slice(views);
    let s = NSStackView::stackViewWithViews(&arr, mtm);
    s.setOrientation(orientation);
    s.setSpacing(8.0);
    if orientation == NSUserInterfaceLayoutOrientation::Vertical {
        s.setAlignment(NSLayoutAttribute::Leading);
    } else {
        s.setAlignment(NSLayoutAttribute::CenterY);
    }
    s
}

pub fn vstack(mtm: MainThreadMarker, views: &[&NSView]) -> Retained<NSStackView> {
    let s = stack(mtm, views, NSUserInterfaceLayoutOrientation::Vertical);
    s.setEdgeInsets(NSEdgeInsets {
        top: 16.0,
        left: 16.0,
        bottom: 16.0,
        right: 16.0,
    });
    s
}

pub fn hstack(mtm: MainThreadMarker, views: &[&NSView]) -> Retained<NSStackView> {
    stack(mtm, views, NSUserInterfaceLayoutOrientation::Horizontal)
}

/// A row: a label, then the control.
pub fn row(mtm: MainThreadMarker, text: &str, control: &NSView) -> Retained<NSStackView> {
    let l = label(mtm, text);
    hstack(mtm, &[&l, control])
}

/// Keeps an object alive for the life of the fixture.
pub fn keep<T: objc2::Message>(o: &Retained<T>) {
    let any: Retained<AnyObject> = unsafe { Retained::cast_unchecked(o.clone()) };
    with(|s| s.keep.push(any));
}

pub fn window_named(name: &str) -> Option<Retained<NSWindow>> {
    with(|s| {
        s.windows
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, w)| w.clone())
    })
}

pub fn button_named(id: &str) -> Option<Retained<NSButton>> {
    with(|s| s.buttons.get(id).cloned())
}

/// Presses a button in process the way a click ends: a toggle (checkbox,
/// radio button) moves to its next state, then the action is sent. Unlike
/// `performClick:`, this runs no tracking loop, so a press that opens a modal
/// dialog returns first and the dialog runs from its own run loop turn.
pub fn press(id: &str, mtm: MainThreadMarker) -> bool {
    match button_named(id) {
        Some(b) => {
            if b.allowsMixedState() || is_toggle(&b) {
                b.setNextState();
            }
            send_action(&b, mtm);
            true
        }
        None => false,
    }
}

/// Checkboxes and radio buttons (their ids say so in this fixture).
fn is_toggle(b: &NSButton) -> bool {
    sender_id(Some(b)).is_some_and(|id| id == "form.agree" || id.starts_with("form.size."))
}

/// Sends a control's action to its target, as AppKit does after a change.
pub fn send_action(control: &objc2_app_kit::NSControl, mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    if let Some(action) = control.action() {
        let target = control.target();
        unsafe {
            app.sendAction_to_from(action, target.as_deref(), Some(control));
        }
    }
}

/// Routes an action by its control id.
pub fn dispatch(id: &str, mtm: MainThreadMarker) {
    match id.split('.').next().unwrap_or_default() {
        "form" => form::on_action(id),
        "list" => list::on_action(id),
        "dialogs" => dialogs::on_action(id, mtm),
        "timing" => timing::on_action(id),
        "menu" => menus::on_action(id),
        _ => log("action", Some(id), None),
    }
}

/// Logs every move, resize, minimize, deminiaturize and close of the
/// fixture's windows as `window` lines (M2, for `mac_window` checks). Call
/// once, after the windows are placed.
pub fn observe_windows(mtm: MainThreadMarker) {
    use objc2_app_kit::{
        NSWindowDidDeminiaturizeNotification, NSWindowDidMiniaturizeNotification,
        NSWindowDidMoveNotification, NSWindowDidResizeNotification, NSWindowWillCloseNotification,
    };
    use objc2_foundation::{NSNotification, NSNotificationCenter};
    let wins: Vec<(String, Retained<NSWindow>)> = with(|s| s.windows.clone());
    let center = NSNotificationCenter::defaultCenter();
    for (name, win) in wins {
        // SAFETY: the statics are AppKit's notification names.
        let names = unsafe {
            [
                (NSWindowDidMoveNotification, "moved"),
                (NSWindowDidResizeNotification, "resized"),
                (NSWindowDidMiniaturizeNotification, "minimized"),
                (NSWindowDidDeminiaturizeNotification, "deminiaturized"),
                (NSWindowWillCloseNotification, "closed"),
            ]
        };
        for (note, change) in names {
            let name = name.clone();
            let block = RcBlock::new(move |_n: std::ptr::NonNull<NSNotification>| {
                let Some(w) = window_named(&name) else {
                    return;
                };
                let f = w.frame();
                // Read now: displays can be added or rearranged while it runs.
                let screen_h = primary_screen_height(mtm);
                let (x, y) = crate::log::top_left(screen_h, f.origin.x, f.origin.y, f.size.height);
                log(
                    "window",
                    Some(&name),
                    Some(crate::log::window_value(
                        change,
                        x,
                        y,
                        f.size.width,
                        f.size.height,
                    )),
                );
            });
            // SAFETY: window notifications are posted on the main thread,
            // where the block runs (no queue given).
            let token = unsafe {
                center.addObserverForName_object_queue_usingBlock(
                    Some(note),
                    Some(&win),
                    None,
                    &block,
                )
            };
            keep(&token);
        }
    }
}

/// True while `--selftest` runs: its windows and dialogs are made fully
/// transparent so nothing shows on screen.
pub fn quiet() -> bool {
    with(|s| s.quiet)
}
