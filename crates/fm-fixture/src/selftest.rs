//! `familiar-fixture --selftest` (DESIGN 19.8): drives every control in
//! process, the way AppKit would after a click or an edit (performClick,
//! value setters plus the control's action, menu item actions), then checks
//! that the log holds what each control received. No event is posted to any
//! other process, nothing is clicked or typed, and the windows are
//! transparent. Exit 0 when everything was logged, 1 otherwise.

use std::cell::RefCell;
use std::collections::VecDeque;

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSAccessibility, NSComboBox, NSControl, NSControlStateValueOn, NSDatePicker, NSPopUpButton,
    NSSlider, NSStepper, NSSwitch, NSTextField, NSTextView,
};
use objc2_foundation::{NSDate, NSIndexSet, NSString};
use serde_json::json;

use crate::expect::{Expect, check};
use crate::ui::{self, Watched, after, press, wake, with};

type StepFn = Box<dyn FnOnce(MainThreadMarker)>;

thread_local! {
    static STEPS: RefCell<VecDeque<(f64, StepFn)>> = RefCell::new(VecDeque::new());
    static CHECKS: RefCell<Vec<(String, bool)>> = const { RefCell::new(Vec::new()) };
}

fn step(delay: f64, f: impl FnOnce(MainThreadMarker) + 'static) {
    STEPS.with(|s| s.borrow_mut().push_back((delay, Box::new(f))));
}

fn note(what: &str, ok: bool) {
    CHECKS.with(|c| c.borrow_mut().push((what.to_string(), ok)));
}

fn run_next(mtm: MainThreadMarker) {
    let next = STEPS.with(|s| s.borrow_mut().pop_front());
    if let Some((delay, f)) = next {
        after(delay, move || {
            if std::env::var_os("FM_FIXTURE_DEBUG").is_some() {
                eprintln!("selftest: step after {delay} s");
            }
            f(mtm);
            ui::poll();
            run_next(mtm);
        });
    }
}

fn watched<T>(id: &str, pick: impl Fn(&Watched) -> Option<Retained<T>>) -> Option<Retained<T>> {
    with(|s| {
        s.watched
            .iter()
            .find(|(i, _)| i == id)
            .and_then(|(_, w)| pick(w))
    })
}

fn text(id: &str) -> Option<Retained<NSTextField>> {
    watched(id, |w| match w {
        Watched::Text(t) | Watched::Secure(t) => Some(t.clone()),
        _ => None,
    })
}

fn set_text(id: &str, v: &str) {
    if let Some(t) = text(id) {
        t.setStringValue(&NSString::from_str(v));
    }
}

fn act(c: &NSControl, mtm: MainThreadMarker) {
    ui::send_action(c, mtm);
}

/// The expectations for the windows that were opened.
pub fn expectations(windows: &[String]) -> Vec<Expect> {
    let has = |w: &str| windows.iter().any(|x| x == w);
    let mut e = Vec::new();
    if has("form") {
        e.extend([
            Expect::new("form", "value", "form.name").with(json!("Ada")),
            Expect::new("form", "value", "form.password").with(json!({"len": 7})),
            Expect::new("form", "value", "form.search").with(json!("invoice")),
            Expect::new("form", "value", "form.notes").with(json!("Hello notes")),
            Expect::new("form", "action", "form.agree").with(json!(true)),
            Expect::new("form", "value", "form.agree").with(json!(true)),
            Expect::new("form", "action", "form.notify").with(json!(true)),
            Expect::new("form", "action", "form.size").with(json!("large")),
            Expect::new("form", "value", "form.size.large").with(json!(true)),
            Expect::new("form", "value", "form.size.medium").with(json!(false)),
            Expect::new("form", "action", "form.color").with(json!("Blue")),
            Expect::new("form", "value", "form.city").with(json!("Lisbon")),
            Expect::new("form", "action", "form.volume").with(json!(75.0)),
            Expect::new("form", "action", "form.count").with(json!(5)),
            Expect::new("form", "value", "form.date"),
            Expect::new("form", "action", "form.submit"),
            Expect::new("form", "action", "form.cancel"),
        ]);
    }
    if has("list") {
        e.extend([
            Expect::new("list", "select", "list.table").with(json!(249)),
            Expect::new("list", "select", "list.outline").with(json!("Apple")),
            Expect::new("list", "action", "list.live.add").with(json!(6)),
            Expect::new("list", "reload", "list.live").with(json!({"reloads": 1, "rows": 6})),
            Expect::new("list", "select", "list.live").with(json!(5)),
        ]);
    }
    if has("dialogs") {
        e.extend([
            Expect::new("dialogs", "open", "dialogs.sheet"),
            Expect::new("dialogs", "value", "dialogs.sheet.field").with(json!("Renamed")),
            Expect::new("dialogs", "close", "dialogs.sheet")
                .with(json!({"result": "ok", "field": "Renamed"})),
            Expect::new("dialogs", "open", "dialogs.alert"),
            Expect::new("dialogs", "close", "dialogs.alert").with(json!("delete")),
            Expect::new("dialogs", "open", "dialogs.popover"),
            Expect::new("dialogs", "action", "dialogs.popover.action"),
            Expect::new("dialogs", "close", "dialogs.popover").with(json!("action")),
            Expect::new("dialogs", "menu", "dialogs.context.copy"),
            Expect::new("dialogs", "open", "dialogs.panel"),
            Expect::new("dialogs", "close", "dialogs.panel").with(json!("confirm")),
        ]);
    }
    if has("timing") {
        e.extend([
            Expect::new("timing", "action", "timing.later.open"),
            Expect::new("timing", "appear", "timing.later.button"),
            Expect::new("timing", "label", "timing.label").with(json!("Changed 1")),
            Expect::new("timing", "slow_start", "timing.slow"),
            Expect::new("timing", "slow_end", "timing.slow"),
            Expect::new("timing", "ignored", "timing.keyonly"),
        ]);
    }
    if has("canvas") {
        e.extend([
            Expect::new("canvas", "click", "canvas")
                .with(json!({"x": 60.0, "y": 90.0, "button": "left", "clicks": 1})),
            Expect::new("canvas", "drag", "canvas")
                .with(json!({"from": [40.0, 50.0], "to": [140.0, 120.0]})),
            Expect::new("canvas", "click", "canvas")
                .with(json!({"x": 200.0, "y": 150.0, "button": "right", "clicks": 1})),
            Expect::new("canvas", "scroll", "canvas")
                .with(json!({"x": 100.0, "y": 100.0, "dy": -3.0, "dx": 0.0})),
        ]);
    }
    e.extend([
        Expect::new("menus", "menu", "menu.hello"),
        Expect::new("menus", "menu", "menu.leaf"),
        Expect::new("menus", "menu", "menu.shortcut"),
        Expect::new("menus", "menu", "menu.dynamic.2"),
    ]);
    if has("web") {
        e.extend([
            Expect::new("web", "web", "web.page").with(json!({"kind": "loaded"})),
            Expect::new("web", "web", "web.input")
                .with(json!({"control": "web.input", "kind": "reverted", "value": "ghost"})),
            Expect::new("web", "web", "web.input")
                .with(json!({"control": "web.input", "kind": "input", "value": "typed"})),
            Expect::new("web", "web", "web.input")
                .with(json!({"control": "web.input", "kind": "submit", "value": "typed"})),
        ]);
    }
    e
}

/// Controls that must never log anything but value lines.
pub const FORBIDDEN: &[&str] = &["menu.disabled"];

/// Queues every step and starts them; the last one exits the process.
pub fn start(mtm: MainThreadMarker, windows: Vec<String>) {
    let has = |w: &str| windows.iter().any(|x| x == w);

    if has("form") {
        step(0.2, |_| {
            set_text("form.name", "Ada");
            set_text("form.password", "hunter2");
            set_text("form.search", "invoice");
            if let Some(t) = watched("form.notes", |w| match w {
                Watched::TextView(t) => Some(t.clone()),
                _ => None,
            }) {
                let t: Retained<NSTextView> = t;
                t.setString(&NSString::from_str("Hello notes"));
            }
        });
        step(0.1, |mtm| {
            press("form.agree", mtm);
            if let Some(s) = watched("form.notify", |w| match w {
                Watched::Switch(s) => Some(s.clone()),
                _ => None,
            }) {
                let s: Retained<NSSwitch> = s;
                s.setState(NSControlStateValueOn);
                act(&s, mtm);
            }
            press("form.size.large", mtm);
            if let Some(p) = watched("form.color", |w| match w {
                Watched::Popup(p) => Some(p.clone()),
                _ => None,
            }) {
                let p: Retained<NSPopUpButton> = p;
                p.selectItemWithTitle(&NSString::from_str("Blue"));
                act(&p, mtm);
            }
            if let Some(c) = watched("form.city", |w| match w {
                Watched::Combo(c) => Some(c.clone()),
                _ => None,
            }) {
                let c: Retained<NSComboBox> = c;
                c.setStringValue(&NSString::from_str("Lisbon"));
            }
            if let Some(s) = watched("form.volume", |w| match w {
                Watched::Slider(s) => Some(s.clone()),
                _ => None,
            }) {
                let s: Retained<NSSlider> = s;
                s.setDoubleValue(75.0);
                act(&s, mtm);
            }
            if let Some(s) = watched("form.count", |w| match w {
                Watched::Stepper(s) => Some(s.clone()),
                _ => None,
            }) {
                let s: Retained<NSStepper> = s;
                s.setIntegerValue(5);
                act(&s, mtm);
            }
            if let Some(d) = watched("form.date", |w| match w {
                Watched::Date(d) => Some(d.clone()),
                _ => None,
            }) {
                let d: Retained<NSDatePicker> = d;
                d.setDateValue(&NSDate::dateWithTimeIntervalSince1970(1_780_000_000.0));
            }
        });
        step(0.1, |mtm| {
            press("form.submit", mtm);
            press("form.cancel", mtm);
        });
    }

    if has("list") {
        step(0.1, |mtm| {
            let (table, outline, live) = with(|s| {
                (
                    s.list.table.clone(),
                    s.list.outline_view.clone(),
                    s.list.live_table.clone(),
                )
            });
            if let Some(t) = table {
                t.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(249), false);
            }
            if let Some(o) = outline {
                let first = o.itemAtRow(0);
                if let Some(f) = first {
                    unsafe { o.expandItem(Some(&f)) };
                }
                o.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(1), false);
            }
            press("list.live.add", mtm);
            if let Some(l) = live {
                note("the recreating table has 6 rows", l.numberOfRows() == 6);
                l.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(5), false);
            }
        });
    }

    if has("dialogs") {
        step(0.1, |mtm| {
            press("dialogs.sheet.open", mtm);
        });
        step(0.4, |mtm| {
            set_text("dialogs.sheet.field", "Renamed");
            ui::poll();
            press("dialogs.sheet.ok", mtm);
        });
        step(0.3, |mtm| {
            press("dialogs.alert.open", mtm);
        });
        step(0.4, |mtm| {
            let alert = with(|s| s.dialogs.alert.clone());
            note("the alert is up", alert.is_some());
            if let Some(a) = alert {
                let buttons = a.buttons();
                if let Some(b) = buttons.firstObject() {
                    unsafe { b.performClick(None) };
                }
                wake(mtm);
            }
        });
        step(0.3, |mtm| {
            press("dialogs.popover.open", mtm);
        });
        step(0.4, |mtm| {
            press("dialogs.popover.action", mtm);
        });
        step(0.2, |_| {
            let menu = with(|s| s.dialogs.context_menu.clone());
            if let Some(m) = menu {
                m.performActionForItemAtIndex(0);
            }
        });
        step(0.2, |mtm| {
            press("dialogs.panel.open", mtm);
        });
        step(0.4, |mtm| {
            note("the modal panel is up", with(|s| s.dialogs.panel.is_some()));
            press("dialogs.panel.confirm", mtm);
        });
    }

    if has("timing") {
        step(0.3, |mtm| {
            press("timing.later.open", mtm);
            press("timing.change", mtm);
            press("timing.keyonly", mtm);
        });
        step(crate::ui::timing::LATE_SECS + 0.4, |mtm| {
            press("timing.slow", mtm);
        });
    }

    step(0.1, |mtm| {
        let actions = with(|s| s.menus.actions.clone());
        let dynamic = with(|s| s.menus.dynamic.clone());
        if let Some(a) = actions {
            let index = |title: &str| a.indexOfItemWithTitle(&NSString::from_str(title));
            a.performActionForItemAtIndex(index("Say Hello"));
            a.performActionForItemAtIndex(index("Shortcut Item"));
            let disabled = a.itemWithTitle(&NSString::from_str("Disabled Item"));
            note(
                "the disabled menu item is disabled",
                disabled.is_some_and(|d| !d.isEnabled()),
            );
            let leaf = a
                .itemWithTitle(&NSString::from_str("Nested"))
                .and_then(|n| n.submenu())
                .and_then(|n| n.itemWithTitle(&NSString::from_str("Deeper")))
                .and_then(|d| d.submenu());
            if let Some(l) = leaf {
                l.performActionForItemAtIndex(0);
            }
        }
        if let Some(d) = dynamic {
            crate::ui::menus::rebuild_dynamic(&d, mtm);
            note("the dynamic menu grew to 2 items", d.numberOfItems() == 2);
            d.performActionForItemAtIndex(1);
        }
    });

    if has("canvas") {
        step(0.1, |_| {
            let w = ui::window_named("canvas");
            let canvas_hidden = w
                .and_then(|w| w.contentView())
                .is_some_and(|v| !v.isAccessibilityElement());
            note("the canvas exposes no accessibility element", canvas_hidden);
            // What the view's event handlers log, in window points (M3).
            ui::canvas::pressed(60.0, 90.0, 1);
            ui::canvas::released(60.0, 90.0);
            ui::canvas::pressed(40.0, 50.0, 1);
            ui::canvas::released(140.0, 120.0);
            ui::canvas::clicked(200.0, 150.0, "right", 1);
            ui::canvas::scrolled(100.0, 100.0, -3.0, 0.0);
        });
    }

    if has("web") {
        // The page loads in its own process; wait for it, then type into the
        // controlled input from inside the page.
        step(0.1, |mtm| wait_for_web(mtm, 50));
    }

    step(0.5, move |_| finish(windows));
    run_next(mtm);
}

fn wait_for_web(mtm: MainThreadMarker, tries: u32) {
    if with(|s| s.web.loaded) {
        crate::ui::extras::eval("fixtureSelftest()");
        // Leave time for the page's 300 ms step; timers of a page nobody
        // sees may be throttled to about a second.
        STEPS.with(|s| s.borrow_mut().push_front((2.5, Box::new(|_| {}) as StepFn)));
        return;
    }
    if tries == 0 {
        note("the web form loaded", false);
        return;
    }
    // Not loaded yet: put a retry in front of the queue.
    STEPS.with(|s| {
        s.borrow_mut().push_front((
            0.1,
            Box::new(move |mtm| wait_for_web(mtm, tries - 1)) as StepFn,
        ))
    });
    let _ = mtm;
}

fn finish(windows: Vec<String>) {
    ui::poll();
    let path = with(|s| s.log.path().to_path_buf());
    let lines = crate::log::read(&path);
    let report = check(&lines, &expectations(&windows), FORBIDDEN);
    let mut out = report.render();
    let checks = CHECKS.with(|c| c.borrow().clone());
    let mut checks_ok = true;
    for (what, ok) in &checks {
        out.push_str(&format!(
            "{}  {what}\n",
            if *ok { "ok    " } else { "FAILED" }
        ));
        checks_ok &= ok;
    }
    out.push_str(&format!("log: {}\n", path.display()));
    print!("{out}");
    let ok = report.ok() && checks_ok;
    crate::ui::log("quit", None, Some(json!({ "selftest": ok })));
    std::process::exit(if ok { 0 } else { 1 });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expectations_follow_the_windows() {
        let all: Vec<String> = crate::args::WINDOWS.iter().map(|s| s.to_string()).collect();
        let full = expectations(&all);
        let form_only = expectations(&["form".to_string()]);
        assert!(full.len() > form_only.len());
        // Menus are always there.
        assert!(form_only.iter().any(|e| e.control == "menu.leaf"));
        assert!(!form_only.iter().any(|e| e.group == "dialogs"));
        // Every M1-needed group is covered by the full list.
        for g in ["form", "list", "dialogs", "timing", "menus"] {
            assert!(full.iter().any(|e| e.group == g), "{g}");
        }
        // Every form control id appears at least once.
        for id in crate::ui::form::IDS {
            let base = id.trim_end_matches(".small").trim_end_matches(".medium");
            assert!(
                full.iter().any(|e| e.control.starts_with(base)),
                "{id} has no expectation"
            );
        }
    }
}
