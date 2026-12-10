//! Parameterized text reads (package 2): `AXStringForRange` through
//! `Text.GetText`, `AXBoundsForRange` through `Text.GetRangeExtents` in
//! window coordinates; web documents expand embedded objects through
//! `Hypertext`: each object replacement character (U+FFFC) in the range
//! becomes the text of the object it stands for (one level deep).
//!
//! AX ranges count UTF-16 units; AT-SPI offsets count characters. Password
//! text is never read.

use fm_ax_api::names::param;
use fm_ax_api::{AxErr, AxValue, Rect};
use zbus::zvariant::OwnedObjectPath;

use crate::act::{self, COORD_WINDOW, HYPERLINK, HYPERTEXT, TEXT};
use crate::value::{full_text, utf16_to_char};
use crate::{Conn, El};

/// The character AT-SPI puts where an embedded object sits.
const EMBEDDED: char = '\u{FFFC}';

pub fn param_attr(
    c: &Conn,
    el: &El,
    name: &'static str,
    p: AxValue<El>,
) -> Result<Option<AxValue<El>>, AxErr> {
    if el.is_none() {
        return Err(AxErr::InvalidElement);
    }
    match name {
        param::AXStringForRange | param::AXBoundsForRange => {}
        _ => return Err(AxErr::AttributeUnsupported),
    }
    let AxValue::Range(loc, len) = p else {
        return Err(AxErr::IllegalArgument);
    };
    if loc < 0 || len < 0 {
        return Err(AxErr::IllegalArgument);
    }
    let ifaces = act::interfaces(c, el)?;
    if !ifaces.iter().any(|i| i == TEXT) {
        return Err(AxErr::AttributeUnsupported);
    }
    if act::is_password(c, el)? {
        return Err(AxErr::Refused);
    }
    let text = full_text(c, el)?;
    let start = utf16_to_char(&text, loc).ok_or(AxErr::IllegalArgument)?;
    let end = utf16_to_char(&text, loc + len).ok_or(AxErr::IllegalArgument)?;
    if name == param::AXBoundsForRange {
        let (x, y, w, h): (i32, i32, i32, i32) =
            act::call(c, el, TEXT, "GetRangeExtents", &(start, end, COORD_WINDOW))?;
        return Ok(Some(AxValue::Rect(Rect::new(
            x.into(),
            y.into(),
            w.into(),
            h.into(),
        ))));
    }
    let hyper = ifaces.iter().any(|i| i == HYPERTEXT);
    let mut out = String::new();
    for (i, ch) in text
        .chars()
        .enumerate()
        .skip(start as usize)
        .take((end - start) as usize)
    {
        if ch == EMBEDDED
            && hyper
            && let Some(s) = embedded_text(c, el, i as i32)
        {
            out.push_str(&s);
            continue;
        }
        out.push(ch);
    }
    Ok(Some(AxValue::Str(out)))
}

/// The text of the object embedded at character `offset` of `el`: its
/// `Text` when it has one, else its name. `None` when it cannot be read
/// (the character then stays).
fn embedded_text(c: &Conn, el: &El, offset: i32) -> Option<String> {
    let link: i32 = act::call(c, el, HYPERTEXT, "GetLinkIndex", &(offset,)).ok()?;
    if link < 0 {
        return None;
    }
    let (bus, path): (String, OwnedObjectPath) =
        act::call(c, el, HYPERTEXT, "GetLink", &(link,)).ok()?;
    let hl = act::el_from_ref(el, &bus, &path)?;
    let (bus, path): (String, OwnedObjectPath) =
        act::call(c, &hl, HYPERLINK, "GetObject", &(0i32,)).ok()?;
    let obj = act::el_from_ref(&hl, &bus, &path)?;
    if act::is_password(c, &obj).unwrap_or(true) {
        return None;
    }
    if act::has_interface(c, &obj, TEXT).ok()? {
        let s = full_text(c, &obj).ok()?;
        // One level deep: nested embedded objects are left out.
        return Some(s.replace(EMBEDDED, ""));
    }
    act::prop::<String>(c, &obj, act::ACCESSIBLE, "Name").ok()
}
