//! Take-over input as data (DESIGN 8.2, M3): events for the global HID
//! event stream, which move the real cursor and reach the frontmost app.
//! The live platform posts them with `CGEventPost` at the HID tap
//! (fm-ax-live `cgglobal.rs`); FakePlatform records them.
//!
//! The engine posts one event at a time, so it can check the user-active
//! guard and the stop key between events and knows at every moment which
//! keys and buttons are down ([`Held`]). What is down is also written to a
//! file before each down, so a crash is cleaned up at the next start.

use serde::{Deserialize, Serialize};

use crate::input::{KeyEvent, Modifiers};
use crate::mouse::{MouseButton, MouseEvent, MouseKind};

/// One event for the global event stream.
#[derive(Debug, Clone, PartialEq)]
pub enum GlobalEvent {
    /// A mouse event at a global point; the real cursor moves there.
    /// `window` is ignored (the HID position decides where it lands).
    Mouse(MouseEvent),
    /// A key going down or up, with the flags it carries.
    Key {
        code: u16,
        down: bool,
        mods: Modifiers,
    },
    /// Text typed as one Unicode key down and up (at most 20 UTF-16 units):
    /// nothing stays down after it.
    Text(String),
}

/// The text of [`crate::Platform::post_global`]'s default.
pub const NO_GLOBAL_POSTING: &str = "posting to the global event stream is not available";

/// Virtual key codes of the modifier keys (Carbon `kVK_*`, left side).
pub const KEY_COMMAND: u16 = 0x37;
pub const KEY_SHIFT: u16 = 0x38;
pub const KEY_OPTION: u16 = 0x3A;
pub const KEY_CONTROL: u16 = 0x3B;
pub const KEY_FUNCTION: u16 = 0x3F;

/// The modifier keys `m` holds, in the order they go down (and the reverse
/// of the order they come up).
pub fn modifier_keys(m: Modifiers) -> Vec<u16> {
    let mut v = Vec::new();
    for (on, code) in [
        (m.fn_key, KEY_FUNCTION),
        (m.ctrl, KEY_CONTROL),
        (m.opt, KEY_OPTION),
        (m.shift, KEY_SHIFT),
        (m.cmd, KEY_COMMAND),
    ] {
        if on {
            v.push(code);
        }
    }
    v
}

/// The global events for pid-targeted key events: a key with modifiers
/// becomes real modifier downs, the key, and the modifier ups in reverse
/// (a global stream has no per-event modifiers of its own the way an app's
/// queue does). Text stays text.
pub fn key_events_global(events: &[KeyEvent]) -> Vec<GlobalEvent> {
    let mut out = Vec::new();
    for e in events {
        match e {
            KeyEvent::Text(s) => out.extend(chunk_text(s).into_iter().map(GlobalEvent::Text)),
            KeyEvent::Key { code, down, mods } => {
                let mods_keys = modifier_keys(*mods);
                if *down {
                    let mut held = Modifiers::default();
                    for k in &mods_keys {
                        set_modifier(&mut held, *k, true);
                        out.push(GlobalEvent::Key {
                            code: *k,
                            down: true,
                            mods: held,
                        });
                    }
                    out.push(GlobalEvent::Key {
                        code: *code,
                        down: true,
                        mods: *mods,
                    });
                } else {
                    out.push(GlobalEvent::Key {
                        code: *code,
                        down: false,
                        mods: *mods,
                    });
                    let mut held = *mods;
                    for k in mods_keys.iter().rev() {
                        set_modifier(&mut held, *k, false);
                        out.push(GlobalEvent::Key {
                            code: *k,
                            down: false,
                            mods: held,
                        });
                    }
                }
            }
        }
    }
    out
}

/// Text in pieces of at most 20 UTF-16 units (what one Unicode key event
/// carries), never splitting a surrogate pair.
pub fn chunk_text(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut units = 0;
    for ch in s.chars() {
        let n = ch.len_utf16();
        if units + n > 20 {
            out.push(std::mem::take(&mut cur));
            units = 0;
        }
        cur.push(ch);
        units += n;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn set_modifier(m: &mut Modifiers, code: u16, on: bool) {
    match code {
        KEY_COMMAND => m.cmd = on,
        KEY_SHIFT => m.shift = on,
        KEY_OPTION => m.opt = on,
        KEY_CONTROL => m.ctrl = on,
        KEY_FUNCTION => m.fn_key = on,
        _ => {}
    }
}

/// A mouse button that is down, and where it went down.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HeldButton {
    pub button: HeldButtonKind,
    pub x: f64,
    pub y: f64,
}

/// [`MouseButton`] in the file's words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeldButtonKind {
    Left,
    Right,
}

impl From<MouseButton> for HeldButtonKind {
    fn from(b: MouseButton) -> Self {
        match b {
            MouseButton::Left => HeldButtonKind::Left,
            MouseButton::Right => HeldButtonKind::Right,
        }
    }
}

impl From<HeldButtonKind> for MouseButton {
    fn from(b: HeldButtonKind) -> Self {
        match b {
            HeldButtonKind::Left => MouseButton::Left,
            HeldButtonKind::Right => MouseButton::Right,
        }
    }
}

/// Every key and button that is down right now, in the order they went
/// down. Written to `takeover-pressed.json` before each down.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Held {
    #[serde(default)]
    pub keys: Vec<u16>,
    #[serde(default)]
    pub buttons: Vec<HeldButton>,
}

impl Held {
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.buttons.is_empty()
    }

    /// What `ev` changes, once it is posted: a down adds, an up removes.
    pub fn note(&mut self, ev: &GlobalEvent) {
        match ev {
            GlobalEvent::Key { code, down, .. } => {
                self.keys.retain(|k| k != code);
                if *down {
                    self.keys.push(*code);
                }
            }
            GlobalEvent::Mouse(m) => {
                let b = HeldButtonKind::from(m.button);
                match m.kind {
                    MouseKind::Down => {
                        self.buttons.retain(|h| h.button != b);
                        self.buttons.push(HeldButton {
                            button: b,
                            x: m.x,
                            y: m.y,
                        });
                    }
                    MouseKind::Up => self.buttons.retain(|h| h.button != b),
                    MouseKind::Dragged => {
                        for h in self.buttons.iter_mut().filter(|h| h.button == b) {
                            h.x = m.x;
                            h.y = m.y;
                        }
                    }
                    MouseKind::Moved | MouseKind::Scroll => {}
                }
            }
            GlobalEvent::Text(_) => {}
        }
    }

    /// Whether posting `ev` puts something down that must come up later.
    pub fn is_down(ev: &GlobalEvent) -> bool {
        matches!(
            ev,
            GlobalEvent::Key { down: true, .. }
                | GlobalEvent::Mouse(MouseEvent {
                    kind: MouseKind::Down,
                    ..
                })
        )
    }

    /// The events that bring everything up: buttons first (at `at` when
    /// given, else where they went down), then keys in the reverse of the
    /// order they went down, with no modifier flags.
    pub fn release_events(&self, at: Option<(f64, f64)>) -> Vec<GlobalEvent> {
        let mut out = Vec::new();
        for b in self.buttons.iter().rev() {
            let (x, y) = at.unwrap_or((b.x, b.y));
            out.push(GlobalEvent::Mouse(MouseEvent {
                kind: MouseKind::Up,
                button: b.button.into(),
                x,
                y,
                clicks: 1,
                mods: Modifiers::default(),
                window: None,
                wheel: (0, 0),
            }));
        }
        for k in self.keys.iter().rev() {
            out.push(GlobalEvent::Key {
                code: *k,
                down: false,
                mods: Modifiers::default(),
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chord_with_modifiers_presses_and_releases_them_around_the_key() {
        let mods = Modifiers {
            cmd: true,
            shift: true,
            ..Modifiers::default()
        };
        let evs = key_events_global(&[
            KeyEvent::Key {
                code: 6,
                down: true,
                mods,
            },
            KeyEvent::Key {
                code: 6,
                down: false,
                mods,
            },
        ]);
        let codes: Vec<(u16, bool)> = evs
            .iter()
            .map(|e| match e {
                GlobalEvent::Key { code, down, .. } => (*code, *down),
                _ => panic!("{e:?}"),
            })
            .collect();
        assert_eq!(
            codes,
            vec![
                (KEY_SHIFT, true),
                (KEY_COMMAND, true),
                (6, true),
                (6, false),
                (KEY_COMMAND, false),
                (KEY_SHIFT, false)
            ]
        );
        let mut held = Held::default();
        for e in &evs {
            held.note(e);
        }
        assert!(held.is_empty());
    }

    #[test]
    fn text_goes_in_pieces_of_twenty_units() {
        let s = "a".repeat(45);
        let c = chunk_text(&s);
        assert_eq!(
            c.iter().map(|x| x.len()).collect::<Vec<_>>(),
            vec![20, 20, 5]
        );
        let emoji = format!("{}\u{1F600}", "b".repeat(19));
        let c = chunk_text(&emoji);
        assert_eq!(c.len(), 2, "the pair is not split: {c:?}");
        let evs = key_events_global(&[KeyEvent::Text(s)]);
        assert_eq!(evs.len(), 3);
    }

    #[test]
    fn held_tracks_downs_and_releases_in_reverse() {
        let mut held = Held::default();
        held.note(&GlobalEvent::Key {
            code: KEY_COMMAND,
            down: true,
            mods: Modifiers::default(),
        });
        held.note(&GlobalEvent::Mouse(MouseEvent::at(
            MouseKind::Down,
            5.0,
            6.0,
        )));
        held.note(&GlobalEvent::Mouse(MouseEvent::at(
            MouseKind::Dragged,
            7.0,
            8.0,
        )));
        assert_eq!(held.keys, vec![KEY_COMMAND]);
        assert_eq!(held.buttons[0].x, 7.0);
        let json = serde_json::to_string(&held).unwrap();
        let back: Held = serde_json::from_str(&json).unwrap();
        assert_eq!(back, held);
        let rel = held.release_events(None);
        assert!(matches!(
            rel[0],
            GlobalEvent::Mouse(MouseEvent {
                kind: MouseKind::Up,
                x: 7.0,
                ..
            })
        ));
        assert!(matches!(
            rel[1],
            GlobalEvent::Key {
                code: KEY_COMMAND,
                down: false,
                ..
            }
        ));
        for e in &rel {
            held.note(e);
        }
        assert!(held.is_empty());
        assert!(Held::is_down(&GlobalEvent::Key {
            code: 1,
            down: true,
            mods: Modifiers::default()
        }));
        assert!(!Held::is_down(&GlobalEvent::Text("a".into())));
    }
}
