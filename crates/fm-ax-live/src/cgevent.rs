//! Key events posted to one process (DESIGN 8.1): `CGEventCreateKeyboardEvent`
//! plus `CGEventKeyboardSetUnicodeString` for text, delivered with
//! `CGEventPostToPid`. Never `CGEventPost`: the global HID stream is
//! take-over (DESIGN 8.2, M3).
//!
//! Every event gets its flags set explicitly from a private event source, so
//! the user's real modifier keys never leak into an agent's keys and an
//! agent's modifiers never stick for the user. Every key down is followed by
//! its key up, also when a later event fails.

use std::ffi::c_ulong;
use std::time::Duration;

use fm_ax_api::Pid;
use fm_ax_api::input::{KeyEvent, Modifiers};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventSource, CGEventSourceStateID};

/// UTF-16 units per text event: `CGEventKeyboardSetUnicodeString` keeps at
/// most 20.
const TEXT_UNITS: usize = 20;

/// A short gap between events, so the target's event queue sees them in
/// order and does not coalesce them.
const GAP: Duration = Duration::from_millis(2);

/// Flags for a key event: the chord's modifiers, plus the flags a real
/// keyboard sets for arrow keys (numeric pad and fn) and for the keys in the
/// function-key block (fn), which some apps check.
fn flags(code: u16, m: Modifiers) -> CGEventFlags {
    let mut f = CGEventFlags::empty();
    if m.cmd {
        f |= CGEventFlags::MaskCommand;
    }
    if m.ctrl {
        f |= CGEventFlags::MaskControl;
    }
    if m.opt {
        f |= CGEventFlags::MaskAlternate;
    }
    if m.shift {
        f |= CGEventFlags::MaskShift;
    }
    if m.fn_key {
        f |= CGEventFlags::MaskSecondaryFn;
    }
    match code {
        // Left, Right, Down, Up.
        0x7B..=0x7E => f |= CGEventFlags::MaskNumericPad | CGEventFlags::MaskSecondaryFn,
        // Home, PageUp, ForwardDelete, End, PageDown, and F1 to F20.
        0x73 | 0x74 | 0x75 | 0x77 | 0x79 => f |= CGEventFlags::MaskSecondaryFn,
        0x7A | 0x78 | 0x63 | 0x76 | 0x60 | 0x61 | 0x62 | 0x64 | 0x65 | 0x6D | 0x67 | 0x6F
        | 0x69 | 0x6B | 0x71 | 0x6A | 0x40 | 0x4F | 0x50 | 0x5A => {
            f |= CGEventFlags::MaskSecondaryFn
        }
        _ => {}
    }
    f
}

pub(crate) fn key_event(
    src: &CGEventSource,
    code: u16,
    down: bool,
    mods: Modifiers,
) -> Result<CFRetained<CGEvent>, String> {
    let ev = CGEvent::new_keyboard_event(Some(src), code, down)
        .ok_or_else(|| format!("could not create a key event for key code {code}"))?;
    CGEvent::set_flags(Some(&ev), flags(code, mods));
    Ok(ev)
}

/// Splits text into pieces of at most [`TEXT_UNITS`] UTF-16 units, never
/// inside a surrogate pair.
pub(crate) fn chunks(text: &str) -> Vec<Vec<u16>> {
    let mut out: Vec<Vec<u16>> = Vec::new();
    let mut cur: Vec<u16> = Vec::new();
    for ch in text.chars() {
        let mut buf = [0u16; 2];
        let units = ch.encode_utf16(&mut buf);
        if cur.len() + units.len() > TEXT_UNITS {
            out.push(std::mem::take(&mut cur));
        }
        cur.extend_from_slice(units);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub(crate) fn text_event(
    src: &CGEventSource,
    units: &[u16],
    down: bool,
) -> Result<CFRetained<CGEvent>, String> {
    let ev = CGEvent::new_keyboard_event(Some(src), 0, down)
        .ok_or_else(|| "could not create a text key event".to_string())?;
    CGEvent::set_flags(Some(&ev), CGEventFlags::empty());
    // SAFETY: `units` is a live slice of `units.len()` UTF-16 code units;
    // CoreGraphics copies them before returning.
    unsafe {
        CGEvent::keyboard_set_unicode_string(Some(&ev), units.len() as c_ulong, units.as_ptr());
    }
    Ok(ev)
}

/// Posts `events` to `pid` only. A key that went down is always released,
/// even when a later event cannot be created.
pub(crate) fn post_keys(pid: Pid, events: &[KeyEvent]) -> Result<(), String> {
    if pid <= 0 {
        return Err(format!("{pid} is not a process id"));
    }
    let src = CGEventSource::new(CGEventSourceStateID::Private)
        .ok_or_else(|| "could not create an event source".to_string())?;
    let post = |ev: &CGEvent| {
        CGEvent::post_to_pid(pid, Some(ev));
        std::thread::sleep(GAP);
    };
    // Keys down and not yet up, with the flags they went down with.
    let mut held: Vec<(u16, Modifiers)> = Vec::new();
    let mut result = Ok(());
    'events: for e in events {
        match e {
            KeyEvent::Key { code, down, mods } => match key_event(&src, *code, *down, *mods) {
                Ok(ev) => {
                    post(&ev);
                    if *down {
                        held.push((*code, *mods));
                    } else {
                        held.retain(|(c, _)| c != code);
                    }
                }
                Err(err) => {
                    result = Err(err);
                    break 'events;
                }
            },
            KeyEvent::Text(t) => {
                for piece in chunks(t) {
                    let pair = text_event(&src, &piece, true)
                        .and_then(|d| text_event(&src, &piece, false).map(|u| (d, u)));
                    match pair {
                        Ok((d, u)) => {
                            post(&d);
                            post(&u);
                        }
                        Err(err) => {
                            result = Err(err);
                            break 'events;
                        }
                    }
                }
            }
        }
    }
    // Release whatever is still down (an error, or a down without its up).
    for (code, mods) in held.into_iter().rev() {
        if let Ok(ev) = key_event(&src, code, false, mods) {
            post(&ev);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    // Nothing here posts an event: only flags and text splitting.

    #[test]
    fn flags_follow_the_modifiers_and_the_keyboard() {
        let m = Modifiers {
            cmd: true,
            shift: true,
            ..Modifiers::default()
        };
        let f = flags(0x06, m);
        assert!(f.contains(CGEventFlags::MaskCommand | CGEventFlags::MaskShift));
        assert!(!f.contains(CGEventFlags::MaskControl));
        assert!(!f.contains(CGEventFlags::MaskSecondaryFn));
        let down = flags(0x7D, Modifiers::default());
        assert!(down.contains(CGEventFlags::MaskNumericPad | CGEventFlags::MaskSecondaryFn));
        assert!(flags(0x60, Modifiers::default()).contains(CGEventFlags::MaskSecondaryFn));
        assert_eq!(flags(0x24, Modifiers::default()), CGEventFlags::empty());
    }

    #[test]
    fn text_is_split_into_twenty_units_without_breaking_pairs() {
        let s = "a".repeat(45);
        let c = chunks(&s);
        assert_eq!(c.iter().map(Vec::len).collect::<Vec<_>>(), vec![20, 20, 5]);
        let e = format!("{}😀", "a".repeat(19));
        let c = chunks(&e);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].len(), 19);
        assert_eq!(String::from_utf16(&c[1]).unwrap(), "😀");
        assert!(chunks("").is_empty());
    }

    #[test]
    fn a_bad_pid_is_refused_before_anything_is_posted() {
        assert!(post_keys(0, &[KeyEvent::Text("x".into())]).is_err());
        assert!(post_keys(-1, &[]).is_err());
    }
}
