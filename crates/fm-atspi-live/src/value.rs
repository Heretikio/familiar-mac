//! Writes (package 2): `AXValue` through `EditableText.SetTextContents`
//! (text), `Value.CurrentValue` (ranges) or the toggle action when the
//! CHECKED state differs; `AXSelectedText` through `InsertText` at
//! `Text.CaretOffset` (replacing the selection when there is one);
//! `AXSelectedTextRange` through `Text.SetSelection` or `SetCaretOffset`;
//! `AXSelected`, `AXSelectedChildren` and `AXSelectedRows` through
//! [`crate::select`]; `AXFocused` through `Component.GrabFocus` (GTK4
//! refuses it: there "focus a field" becomes `SetCaretOffset`). Password
//! text is refused before any call. Firefox text is not settable, so the
//! engine answers `needs_takeover`: `EditableText` returns success and
//! changes nothing there (LINUX-SPIKES spike 2 finding 6). `AXMinimized`
//! is refused (provisional decision 8: no route back from minimize).
//!
//! AX text ranges count UTF-16 units; AT-SPI offsets count characters, so
//! every range is converted against the field's text.

use fm_ax_api::names::attr;
use fm_ax_api::{AxErr, AxValue};
use zbus::zvariant::Value;

use crate::act::{self, EDITABLE_TEXT, SELECTION, TEXT, VALUE, state};
use crate::gtk_actions::{self, ActionRef};
use crate::select;
use crate::{Conn, El};

/// Roles whose `AXValue` is the CHECKED state.
const CHECK_ROLES: &[&str] = &[
    "check box",
    "check menu item",
    "radio button",
    "radio menu item",
    "toggle button",
    "switch",
];

/// What kind of value an element holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A password field: nothing is ever written.
    Password,
    /// Checked or not, set through its toggle action.
    Toggle,
    /// Editable text the app really changes.
    Text,
    /// Text whose `EditableText` returns success and changes nothing
    /// (Gecko): not settable, so the engine answers `needs_takeover`.
    DeadText,
    /// A number in a range.
    Range,
    /// None of these.
    Other,
}

fn kind(c: &Conn, el: &El, ifaces: &[String]) -> Result<Kind, AxErr> {
    let has = |i: &str| ifaces.iter().any(|x| x == i);
    if act::is_password(c, el)? {
        return Ok(Kind::Password);
    }
    let role = act::role_name(c, el)?;
    let bits = act::states(c, el)?;
    if CHECK_ROLES.contains(&role.as_str()) || act::has_state(bits, state::CHECKABLE) {
        return Ok(Kind::Toggle);
    }
    if has(EDITABLE_TEXT) && has(TEXT) {
        if act::has_state(bits, state::READ_ONLY)
            || !act::has_state(bits, state::EDITABLE)
            || role == "terminal"
        {
            return Ok(Kind::Other);
        }
        if act::is_gecko(c, el) {
            return Ok(Kind::DeadText);
        }
        return Ok(Kind::Text);
    }
    if has(VALUE) {
        return Ok(Kind::Range);
    }
    Ok(Kind::Other)
}

/// Whether `name` can be written on `el` (`AxBackend::settable`).
pub fn settable(c: &Conn, el: &El, name: &'static str) -> Result<bool, AxErr> {
    if el.is_none() {
        return Err(AxErr::InvalidElement);
    }
    if ActionRef::is_synthetic(el) {
        return Ok(false);
    }
    let ifaces = act::interfaces(c, el)?;
    let has = |i: &str| ifaces.iter().any(|x| x == i);
    Ok(match name {
        attr::AXValue => matches!(
            kind(c, el, &ifaces)?,
            Kind::Toggle | Kind::Text | Kind::Range
        ),
        attr::AXSelectedText => kind(c, el, &ifaces)? == Kind::Text,
        attr::AXSelectedTextRange => has(TEXT) && !matches!(kind(c, el, &ifaces)?, Kind::Password),
        attr::AXFocused => {
            has(TEXT)
                || (has(act::COMPONENT) && act::has_state(act::states(c, el)?, state::FOCUSABLE))
        }
        attr::AXSelected => select::container_of(c, el)?.is_some(),
        attr::AXSelectedChildren | attr::AXSelectedRows => has(SELECTION),
        // Settable so the engine asks, and the write answers Refused.
        attr::AXMinimized => gtk_actions::window_button(c, el, gtk_actions::MINIMIZE)?.is_some(),
        _ => false,
    })
}

/// Writes `name` on `el` (`AxBackend::set_attr`). The engine reads every
/// write back; this answers an error only when the app said no.
pub fn set_attr(c: &Conn, el: &El, name: &'static str, v: AxValue<El>) -> Result<(), AxErr> {
    if el.is_none() {
        return Err(AxErr::InvalidElement);
    }
    if ActionRef::is_synthetic(el) {
        return Err(AxErr::AttributeUnsupported);
    }
    match name {
        attr::AXValue => set_value(c, el, v),
        attr::AXSelectedText => {
            let s = v.as_str().ok_or(AxErr::IllegalArgument)?.to_string();
            let ifaces = act::interfaces(c, el)?;
            match kind(c, el, &ifaces)? {
                Kind::Password => Err(AxErr::Refused),
                Kind::Text => insert_at_selection(c, el, &s),
                _ => Err(AxErr::AttributeUnsupported),
            }
        }
        attr::AXSelectedTextRange => {
            let AxValue::Range(loc, len) = v else {
                return Err(AxErr::IllegalArgument);
            };
            if act::is_password(c, el)? {
                return Err(AxErr::Refused);
            }
            if !act::has_interface(c, el, TEXT)? {
                return Err(AxErr::AttributeUnsupported);
            }
            select_range(c, el, loc, len)
        }
        attr::AXFocused => match v.as_bool() {
            Some(true) => focus(c, el),
            Some(false) => Err(AxErr::AttributeUnsupported),
            None => Err(AxErr::IllegalArgument),
        },
        attr::AXSelected => match v.as_bool() {
            Some(true) => select::select_child(c, el),
            Some(false) => select::deselect_child(c, el),
            None => Err(AxErr::IllegalArgument),
        },
        attr::AXSelectedChildren | attr::AXSelectedRows => {
            let list = v.as_list().ok_or(AxErr::IllegalArgument)?;
            let kids: Vec<El> = list.iter().filter_map(|x| x.as_el().cloned()).collect();
            if kids.len() != list.len() {
                return Err(AxErr::IllegalArgument);
            }
            select::select_only(c, el, &kids)
        }
        attr::AXMinimized => {
            if gtk_actions::window_button(c, el, gtk_actions::MINIMIZE)?.is_some() {
                Err(AxErr::Refused)
            } else {
                Err(AxErr::AttributeUnsupported)
            }
        }
        _ => Err(AxErr::AttributeUnsupported),
    }
}

fn set_value(c: &Conn, el: &El, v: AxValue<El>) -> Result<(), AxErr> {
    let ifaces = act::interfaces(c, el)?;
    match kind(c, el, &ifaces)? {
        Kind::Password => Err(AxErr::Refused),
        Kind::Toggle => {
            let want = match &v {
                AxValue::Bool(b) => *b,
                AxValue::Int(i) => *i != 0,
                AxValue::Float(f) => *f != 0.0,
                AxValue::Str(s) => match s.trim() {
                    "1" | "true" | "on" | "yes" => true,
                    "0" | "false" | "off" | "no" => false,
                    _ => return Err(AxErr::IllegalArgument),
                },
                _ => return Err(AxErr::IllegalArgument),
            };
            let checked = act::has_state(act::states(c, el)?, state::CHECKED);
            if checked == want {
                return Ok(());
            }
            // `set_attr` gets no policy (backend.rs), so only a widget
            // action from the table may be sent here, never an app action.
            act::perform(c, &act::WidgetOnly, el, fm_ax_api::names::action::AXPress)
        }
        Kind::Text => {
            let s = match &v {
                AxValue::Str(s) | AxValue::Url(s) => s.clone(),
                AxValue::Int(i) => i.to_string(),
                AxValue::Float(f) => f.to_string(),
                _ => return Err(AxErr::IllegalArgument),
            };
            let ok: bool = act::call(c, el, EDITABLE_TEXT, "SetTextContents", &(s.as_str(),))?;
            ok_or_unsupported(ok)
        }
        Kind::Range => {
            let n = match &v {
                AxValue::Int(i) => *i as f64,
                AxValue::Float(f) => *f,
                AxValue::Str(s) => s
                    .trim()
                    .parse::<f64>()
                    .map_err(|_| AxErr::IllegalArgument)?,
                _ => return Err(AxErr::IllegalArgument),
            };
            let min: f64 = act::prop(c, el, VALUE, "MinimumValue").unwrap_or(f64::MIN);
            let max: f64 = act::prop(c, el, VALUE, "MaximumValue").unwrap_or(f64::MAX);
            if max >= min && (n < min || n > max) {
                return Err(AxErr::IllegalArgument);
            }
            act::set_prop(c, el, VALUE, "CurrentValue", Value::from(n))
        }
        Kind::DeadText | Kind::Other => Err(AxErr::AttributeUnsupported),
    }
}

fn ok_or_unsupported(ok: bool) -> Result<(), AxErr> {
    if ok {
        Ok(())
    } else {
        Err(AxErr::AttributeUnsupported)
    }
}

/// The field's whole text (`Text.GetText(0, -1)`).
pub(crate) fn full_text(c: &Conn, el: &El) -> Result<String, AxErr> {
    act::call(c, el, TEXT, "GetText", &(0i32, -1i32))
}

/// Replaces the selection with `s`, or inserts `s` at the caret when
/// nothing is selected (what setting `AXSelectedText` means).
fn insert_at_selection(c: &Conn, el: &El, s: &str) -> Result<(), AxErr> {
    let nsel: i32 = act::call(c, el, TEXT, "GetNSelections", &())?;
    let (start, end) = if nsel > 0 {
        let (a, b): (i32, i32) = act::call(c, el, TEXT, "GetSelection", &(0i32,))?;
        (a.min(b), a.max(b))
    } else {
        let caret: i32 = act::prop(c, el, TEXT, "CaretOffset")?;
        let caret = if caret < 0 {
            full_text(c, el)?.chars().count() as i32
        } else {
            caret
        };
        (caret, caret)
    };
    if end > start {
        let ok: bool = act::call(c, el, EDITABLE_TEXT, "DeleteText", &(start, end))?;
        ok_or_unsupported(ok)?;
    }
    let chars = s.chars().count() as i32;
    let ok: bool = act::call(c, el, EDITABLE_TEXT, "InsertText", &(start, s, chars))?;
    ok_or_unsupported(ok)
}

/// Selects UTF-16 range `loc`, `len`; an empty range places the caret.
fn select_range(c: &Conn, el: &El, loc: i64, len: i64) -> Result<(), AxErr> {
    if loc < 0 || len < 0 {
        return Err(AxErr::IllegalArgument);
    }
    let text = full_text(c, el)?;
    let start = utf16_to_char(&text, loc).ok_or(AxErr::IllegalArgument)?;
    let end = utf16_to_char(&text, loc + len).ok_or(AxErr::IllegalArgument)?;
    let ok: bool = if start == end {
        act::call(c, el, TEXT, "SetCaretOffset", &(start,))?
    } else {
        let nsel: i32 = act::call(c, el, TEXT, "GetNSelections", &())?;
        if nsel > 0 {
            act::call(c, el, TEXT, "SetSelection", &(0i32, start, end))?
        } else {
            act::call(c, el, TEXT, "AddSelection", &(start, end))?
        }
    };
    ok_or_unsupported(ok)
}

/// Focuses `el`: `GrabFocus`, and where that fails (GTK4) a text field
/// gets its caret placed where it already is.
fn focus(c: &Conn, el: &El) -> Result<(), AxErr> {
    let ifaces = act::interfaces(c, el)?;
    if ifaces.iter().any(|i| i == act::COMPONENT)
        && let Ok(true) = act::call::<_, bool>(c, el, act::COMPONENT, "GrabFocus", &())
    {
        return Ok(());
    }
    if ifaces.iter().any(|i| i == TEXT) {
        let caret: i32 = act::prop(c, el, TEXT, "CaretOffset").unwrap_or(0);
        let ok: bool = act::call(c, el, TEXT, "SetCaretOffset", &(caret.max(0),))?;
        return ok_or_unsupported(ok);
    }
    Err(AxErr::AttributeUnsupported)
}

/// The character offset of UTF-16 offset `u` in `s` (`None` past the end
/// or inside a surrogate pair).
pub(crate) fn utf16_to_char(s: &str, u: i64) -> Option<i32> {
    let mut units = 0i64;
    for (i, ch) in s.chars().enumerate() {
        if units == u {
            return i32::try_from(i).ok();
        }
        units += ch.len_utf16() as i64;
        if units > u {
            return None;
        }
    }
    (units == u).then(|| i32::try_from(s.chars().count()).ok())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_offsets_become_character_offsets() {
        let s = "a\u{1F600}b";
        assert_eq!(utf16_to_char(s, 0), Some(0));
        assert_eq!(utf16_to_char(s, 1), Some(1));
        assert_eq!(utf16_to_char(s, 2), None);
        assert_eq!(utf16_to_char(s, 3), Some(2));
        assert_eq!(utf16_to_char(s, 4), Some(3));
        assert_eq!(utf16_to_char(s, 5), None);
        assert_eq!(utf16_to_char("", 0), Some(0));
    }
}
