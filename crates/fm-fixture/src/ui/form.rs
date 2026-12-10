//! The form window: text, password, search and long text fields, checkbox,
//! switch, radio group, pop-up, combo box, slider, stepper, date picker, and
//! the default and cancel buttons (DESIGN 15.2). M2: the Key Log, a text
//! view that logs every keyDown it receives, for `mac_key` and `mac_type
//! keys`. It sits here because pid-targeted keys go to this window, the one
//! in front of the fixture's others (the fixture never makes a window key).

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, sel};
use objc2_app_kit::{
    NSAccessibility, NSButton, NSComboBox, NSDatePicker, NSDatePickerElementFlags, NSPopUpButton,
    NSSearchField, NSSecureTextField, NSSlider, NSStepper, NSSwitch, NSTextField, NSTextView,
    NSView, NSWindow,
};
use objc2_foundation::{NSArray, NSDate, NSPoint, NSRect, NSSize, NSString};
use serde_json::json;

use super::{Watched, button, hstack, label, row, set_id, vstack, watch, with};

#[cfg(test)]
pub const IDS: &[&str] = &[
    "form.name",
    "form.password",
    "form.search",
    "form.notes",
    "form.agree",
    "form.notify",
    "form.size.small",
    "form.size.medium",
    "form.size.large",
    "form.color",
    "form.city",
    "form.volume",
    "form.count",
    "form.date",
    "form.submit",
    "form.cancel",
];

/// The Key Log's id.
pub const KEYS: &str = "form.keys";

/// Logs one keyDown the Key Log received.
pub fn key_down(event: &objc2_app_kit::NSEvent) {
    let chars = event
        .characters()
        .map(|c| c.to_string())
        .unwrap_or_default();
    let flags = event.modifierFlags().0 as u64;
    super::log(
        "key",
        Some(KEYS),
        Some(crate::log::key_value(event.keyCode(), &chars, flags)),
    );
}

fn named(v: &NSView, id: &str, name: &str) {
    set_id(v, id);
    v.setAccessibilityLabel(Some(&NSString::from_str(name)));
}

fn field(mtm: MainThreadMarker, id: &str, name: &str, placeholder: &str) -> Retained<NSTextField> {
    let f = NSTextField::textFieldWithString(&NSString::from_str(""), mtm);
    f.setPlaceholderString(Some(&NSString::from_str(placeholder)));
    named(&f, id, name);
    f.setFrameSize(NSSize::new(240.0, 22.0));
    f
}

pub fn build(mtm: MainThreadMarker) -> Retained<NSWindow> {
    let win = super::window(mtm, "Fixture Form", "form", 480.0, 720.0);
    let target = with(|s| s.target.clone());

    let name = field(mtm, "form.name", "Name", "Your name");
    watch("form.name", Watched::Text(name.clone()));

    let password = NSSecureTextField::new(mtm);
    named(&password, "form.password", "Password");
    let password: Retained<NSTextField> = Retained::into_super(password);
    watch("form.password", Watched::Secure(password.clone()));

    let search = NSSearchField::new(mtm);
    search.setPlaceholderString(Some(&NSString::from_str("Search items")));
    named(&search, "form.search", "Search");
    let search: Retained<NSTextField> = Retained::into_super(search);
    watch("form.search", Watched::Text(search.clone()));

    let notes_scroll = NSTextView::scrollableTextView(mtm);
    notes_scroll.setFrameSize(NSSize::new(300.0, 90.0));
    let notes: Retained<NSTextView> = notes_scroll
        .documentView()
        .and_then(|v| v.downcast::<NSTextView>().ok())
        .expect("scrollableTextView holds a text view");
    let long = "Dear Sam, thanks for the letter. ".repeat(40);
    notes.setString(&NSString::from_str(long.trim_end()));
    named(&notes, "form.notes", "Notes");
    watch("form.notes", Watched::TextView(notes.clone()));

    let agree = unsafe {
        NSButton::checkboxWithTitle_target_action(
            &NSString::from_str("I agree"),
            Some(&target),
            Some(sel!(fmAction:)),
            mtm,
        )
    };
    set_id(&agree, "form.agree");
    with(|s| s.buttons.insert("form.agree".into(), agree.clone()));
    watch("form.agree", Watched::Toggle(agree.clone()));

    let notify = NSSwitch::new(mtm);
    named(&notify, "form.notify", "Notifications");
    unsafe {
        notify.setTarget(Some(&target));
        notify.setAction(Some(sel!(fmAction:)));
    }
    watch("form.notify", Watched::Switch(notify.clone()));

    let mut radios: Vec<Retained<NSButton>> = Vec::new();
    for (i, size) in ["Small", "Medium", "Large"].iter().enumerate() {
        let r = unsafe {
            NSButton::radioButtonWithTitle_target_action(
                &NSString::from_str(size),
                Some(&target),
                Some(sel!(fmAction:)),
                mtm,
            )
        };
        let id = format!("form.size.{}", size.to_lowercase());
        set_id(&r, &id);
        with(|s| s.buttons.insert(id.clone(), r.clone()));
        if i == 1 {
            r.setState(objc2_app_kit::NSControlStateValueOn);
        }
        watch(&id, Watched::Toggle(r.clone()));
        radios.push(r);
    }
    let radio_views: Vec<&NSView> = radios.iter().map(|r| &****r).collect();
    let radio_group = hstack(mtm, &radio_views);
    radio_group.setAccessibilityLabel(Some(&NSString::from_str("Size")));

    let color = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(140.0, 26.0)),
        false,
    );
    let colors = ["Red", "Green", "Blue"].map(NSString::from_str);
    let refs: Vec<&NSString> = colors.iter().map(|s| &**s).collect();
    color.addItemsWithTitles(&NSArray::from_slice(&refs));
    named(&color, "form.color", "Color");
    unsafe {
        color.setTarget(Some(&target));
        color.setAction(Some(sel!(fmAction:)));
    }
    watch("form.color", Watched::Popup(color.clone()));

    let city = NSComboBox::new(mtm);
    let cities = ["Paris", "Lisbon", "Oslo"].map(NSString::from_str);
    for c in &cities {
        unsafe { city.addItemWithObjectValue(c) };
    }
    city.setFrameSize(NSSize::new(180.0, 26.0));
    named(&city, "form.city", "City");
    watch("form.city", Watched::Combo(city.clone()));

    let volume = unsafe {
        NSSlider::sliderWithValue_minValue_maxValue_target_action(
            50.0,
            0.0,
            100.0,
            Some(&target),
            Some(sel!(fmAction:)),
            mtm,
        )
    };
    named(&volume, "form.volume", "Volume");
    volume.setFrameSize(NSSize::new(200.0, 22.0));
    watch("form.volume", Watched::Slider(volume.clone()));

    let count = NSStepper::new(mtm);
    count.setMinValue(0.0);
    count.setMaxValue(10.0);
    count.setIncrement(1.0);
    count.setIntegerValue(2);
    named(&count, "form.count", "Count");
    unsafe {
        count.setTarget(Some(&target));
        count.setAction(Some(sel!(fmAction:)));
    }
    watch("form.count", Watched::Stepper(count.clone()));
    let count_label = label(mtm, "2");
    set_id(&count_label, "form.count.label");
    with(|s| {
        s.labels
            .insert("form.count.label".into(), count_label.clone())
    });

    let date = NSDatePicker::new(mtm);
    date.setDatePickerElements(NSDatePickerElementFlags::YearMonthDay);
    // 2026-03-12 12:00 UTC, so the default is the same on every Mac.
    date.setDateValue(&NSDate::dateWithTimeIntervalSince1970(1_773_316_800.0));
    named(&date, "form.date", "Date");
    watch("form.date", Watched::Date(date.clone()));

    let keys = super::classes::KeyLog::new(
        mtm,
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(300.0, 60.0)),
    );
    named(&keys, KEYS, "Key Log");
    super::keep(&keys);

    let submit = button(mtm, "Submit", "form.submit");
    submit.setKeyEquivalent(&NSString::from_str("\r"));
    let cancel = button(mtm, "Cancel", "form.cancel");
    cancel.setKeyEquivalent(&NSString::from_str("\u{1b}"));
    win.setDefaultButtonCell(submit.cell().as_deref().map(|c| {
        // SAFETY: a push button's cell is an NSButtonCell.
        unsafe { &*(c as *const objc2_app_kit::NSCell).cast::<objc2_app_kit::NSButtonCell>() }
    }));

    let rows: Vec<Retained<objc2_app_kit::NSStackView>> = vec![
        row(mtm, "Name", &name),
        row(mtm, "Password", &password),
        row(mtm, "Search", &search),
        row(mtm, "Notes", &notes_scroll),
        hstack(mtm, &[&agree, &notify]),
        row(mtm, "Size", &radio_group),
        row(mtm, "Color", &color),
        row(mtm, "City", &city),
        row(mtm, "Volume", &volume),
        hstack(mtm, &[&label(mtm, "Count"), &count, &count_label]),
        row(mtm, "Date", &date),
        row(mtm, "Key Log", &keys),
        hstack(mtm, &[&cancel, &submit]),
    ];
    let views: Vec<&NSView> = rows.iter().map(|r| &***r).collect();
    let content = vstack(mtm, &views);
    win.setContentView(Some(&content));
    win
}

/// Actions from the form's controls.
pub fn on_action(id: &str) {
    match id {
        "form.submit" | "form.cancel" => super::log("action", Some(id), None),
        "form.size.small" | "form.size.medium" | "form.size.large" => {
            let size = id.rsplit('.').next().unwrap_or_default();
            super::log("action", Some("form.size"), Some(json!(size)));
        }
        "form.count" => {
            let (v, l) = with(|s| {
                let v = s
                    .watched
                    .iter()
                    .find(|(i, _)| i == "form.count")
                    .map(|(_, w)| w.value());
                (v, s.labels.get("form.count.label").cloned())
            });
            if let (Some(v), Some(l)) = (&v, l) {
                l.setStringValue(&NSString::from_str(&v.to_string()));
            }
            super::log("action", Some(id), v);
        }
        _ => {
            let v = with(|s| {
                s.watched
                    .iter()
                    .find(|(i, _)| i == id)
                    .map(|(_, w)| w.value())
            });
            super::log("action", Some(id), v);
        }
    }
}
