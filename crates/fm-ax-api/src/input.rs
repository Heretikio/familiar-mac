//! Key input as data (DESIGN 6.2 `mac_key`, 8.1): modifier flags, the
//! US-ANSI virtual key code table, the parser for `"cmd+s"`,
//! `"Down Down Return"` and `"ctrl+opt+F5"`, and the events one chord
//! becomes. The live platform turns [`KeyEvent`]s into CGEvents posted to one
//! pid; FakePlatform records them.
//!
//! Codes are positions on the US-ANSI keyboard (Carbon's `kVK_*`). On another
//! layout a letter code may give another character; shortcuts in most apps
//! follow the character, so text goes through [`KeyEvent::Text`] instead.

/// Modifier keys held during a key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers {
    pub cmd: bool,
    pub ctrl: bool,
    pub opt: bool,
    pub shift: bool,
    pub fn_key: bool,
}

impl Modifiers {
    /// True when no modifier is held.
    pub fn is_empty(&self) -> bool {
        *self == Modifiers::default()
    }

    /// The modifiers as written in `mac_key`, in the order macOS menus show
    /// them: `ctrl+opt+shift+cmd+` (fn first). Empty when none.
    pub fn prefix(&self) -> String {
        let mut s = String::new();
        for (on, name) in [
            (self.fn_key, "fn"),
            (self.ctrl, "ctrl"),
            (self.opt, "opt"),
            (self.shift, "shift"),
            (self.cmd, "cmd"),
        ] {
            if on {
                s.push_str(name);
                s.push('+');
            }
        }
        s
    }
}

/// One event to post to a process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyEvent {
    /// A key going down or up, with the modifier flags it carries.
    Key {
        code: u16,
        down: bool,
        mods: Modifiers,
    },
    /// Text typed as Unicode key events (layout independent).
    Text(String),
}

/// One key combination: a key plus the modifiers held for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chord {
    pub code: u16,
    pub mods: Modifiers,
    /// The key's canonical name (`s`, `Return`, `F5`, `/`).
    pub name: String,
}

impl Chord {
    /// The chord as `mac_key` writes it: `shift+cmd+z`.
    pub fn label(&self) -> String {
        format!("{}{}", self.mods.prefix(), self.name)
    }

    /// The character the key types without modifiers, when it types one
    /// (letters, digits and punctuation): what menus show as a shortcut.
    pub fn character(&self) -> Option<char> {
        let mut it = self.name.chars();
        match (it.next(), it.next()) {
            (Some(c), None) => Some(c),
            _ => None,
        }
    }
}

/// Named keys: canonical name, aliases (lowercase) and the US-ANSI code.
const NAMED: &[(&str, &[&str], u16)] = &[
    ("Return", &["return", "enter"], 0x24),
    ("Tab", &["tab"], 0x30),
    ("Space", &["space"], 0x31),
    ("Escape", &["escape", "esc"], 0x35),
    ("Delete", &["delete", "backspace"], 0x33),
    ("ForwardDelete", &["forwarddelete"], 0x75),
    ("Up", &["up"], 0x7E),
    ("Down", &["down"], 0x7D),
    ("Left", &["left"], 0x7B),
    ("Right", &["right"], 0x7C),
    ("Home", &["home"], 0x73),
    ("End", &["end"], 0x77),
    ("PageUp", &["pageup"], 0x74),
    ("PageDown", &["pagedown"], 0x79),
];

/// F1 to F20.
const FKEYS: [u16; 20] = [
    0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F, 0x69, 0x6B, 0x71, 0x6A,
    0x40, 0x4F, 0x50, 0x5A,
];

/// Characters on the US-ANSI keyboard without shift.
const CHARS: &[(char, u16)] = &[
    ('a', 0x00),
    ('s', 0x01),
    ('d', 0x02),
    ('f', 0x03),
    ('h', 0x04),
    ('g', 0x05),
    ('z', 0x06),
    ('x', 0x07),
    ('c', 0x08),
    ('v', 0x09),
    ('b', 0x0B),
    ('q', 0x0C),
    ('w', 0x0D),
    ('e', 0x0E),
    ('r', 0x0F),
    ('y', 0x10),
    ('t', 0x11),
    ('1', 0x12),
    ('2', 0x13),
    ('3', 0x14),
    ('4', 0x15),
    ('6', 0x16),
    ('5', 0x17),
    ('=', 0x18),
    ('9', 0x19),
    ('7', 0x1A),
    ('-', 0x1B),
    ('8', 0x1C),
    ('0', 0x1D),
    (']', 0x1E),
    ('o', 0x1F),
    ('u', 0x20),
    ('[', 0x21),
    ('i', 0x22),
    ('p', 0x23),
    ('l', 0x25),
    ('j', 0x26),
    ('\'', 0x27),
    ('k', 0x28),
    (';', 0x29),
    ('\\', 0x2A),
    (',', 0x2B),
    ('/', 0x2C),
    ('n', 0x2D),
    ('m', 0x2E),
    ('.', 0x2F),
    ('`', 0x32),
];

/// Shifted punctuation and the unshifted key it is on.
const SHIFTED: &[(char, char)] = &[
    ('!', '1'),
    ('@', '2'),
    ('#', '3'),
    ('$', '4'),
    ('%', '5'),
    ('^', '6'),
    ('&', '7'),
    ('*', '8'),
    ('(', '9'),
    (')', '0'),
    ('_', '-'),
    ('+', '='),
    ('{', '['),
    ('}', ']'),
    ('|', '\\'),
    (':', ';'),
    ('"', '\''),
    ('<', ','),
    ('>', '.'),
    ('?', '/'),
    ('~', '`'),
];

/// The character shift types on the key whose unshifted character is
/// `base` (`/` gives `?`, `=` gives `+`), for punctuation.
pub fn shifted(base: char) -> Option<char> {
    SHIFTED.iter().find(|(_, b)| *b == base).map(|(s, _)| *s)
}

/// Punctuation by name, for keys awkward to write inside a chord.
const PUNCT_NAMES: &[(&str, char)] = &[
    ("minus", '-'),
    ("equal", '='),
    ("plus", '+'),
    ("comma", ','),
    ("period", '.'),
    ("slash", '/'),
    ("backslash", '\\'),
    ("semicolon", ';'),
    ("quote", '\''),
    ("leftbracket", '['),
    ("rightbracket", ']'),
    ("grave", '`'),
    ("backtick", '`'),
];

/// True when the key at `code` with `mods` can move keyboard focus or
/// change what is shown (Tab, Return, Escape, Space, arrows, page keys,
/// function keys, any chord with cmd, ctrl or fn): every key but a plain
/// character key (letters, digits, punctuation, with shift or option) and
/// Delete. Keys after one of these may reach another element than the one
/// checked before it.
pub fn may_move_focus(code: u16, mods: Modifiers) -> bool {
    if mods.cmd || mods.ctrl || mods.fn_key {
        return true;
    }
    let typing = CHARS.iter().any(|(_, k)| *k == code) || matches!(code, 0x33 | 0x75);
    !typing
}

/// The accepted names, for errors.
pub const ACCEPTED: &str = "Keys: Return (Enter), Tab, Space, Escape (Esc), Delete (Backspace), ForwardDelete, Up, Down, Left, Right, Home, End, PageUp, PageDown, F1 to F20, letters a to z, digits 0 to 9, punctuation ` - = [ ] \\ ; ' , . / and their shifted forms (Minus, Equal, Plus, Comma, Period, Slash, Backslash, Semicolon, Quote, LeftBracket, RightBracket, Grave by name). Modifiers: cmd (command), ctrl (control), opt (option, alt), shift, fn. Join a chord with +, separate chords with spaces: cmd+s, shift+cmd+z, Down Down Return.";

fn char_code(c: char) -> Option<u16> {
    let c = c.to_ascii_lowercase();
    CHARS.iter().find(|(x, _)| *x == c).map(|(_, k)| *k)
}

/// A key: its code, canonical name and whether shift is implied (a shifted
/// punctuation character).
fn key(name: &str) -> Option<(u16, String, bool)> {
    let lower = name.to_ascii_lowercase();
    if let Some((canon, _, code)) = NAMED.iter().find(|(_, al, _)| al.contains(&lower.as_str())) {
        return Some((*code, canon.to_string(), false));
    }
    if let Some(n) = lower.strip_prefix('f')
        && !n.is_empty()
        && n.bytes().all(|b| b.is_ascii_digit())
        && let Ok(i) = n.parse::<usize>()
        && (1..=20).contains(&i)
    {
        return Some((FKEYS[i - 1], format!("F{i}"), false));
    }
    let ch = match PUNCT_NAMES.iter().find(|(n, _)| *n == lower) {
        Some((_, c)) => *c,
        None => {
            let mut it = name.chars();
            match (it.next(), it.next()) {
                (Some(c), None) => c,
                _ => return None,
            }
        }
    };
    if let Some(code) = char_code(ch) {
        return Some((code, ch.to_ascii_lowercase().to_string(), false));
    }
    let (_, base) = SHIFTED.iter().find(|(s, _)| *s == ch)?;
    Some((char_code(*base)?, base.to_string(), true))
}

/// The US-ANSI virtual key code of a key name (case does not matter):
/// `Return`, `F5`, `s`, `/`. Shifted punctuation gives its key's code.
pub fn virtual_key(name: &str) -> Option<u16> {
    key(name).map(|(c, _, _)| c)
}

fn modifier(m: &mut Modifiers, name: &str) -> bool {
    let flag = match name.to_ascii_lowercase().as_str() {
        "cmd" | "command" => &mut m.cmd,
        "ctrl" | "control" => &mut m.ctrl,
        "opt" | "option" | "alt" => &mut m.opt,
        "shift" => &mut m.shift,
        "fn" => &mut m.fn_key,
        _ => return false,
    };
    *flag = true;
    true
}

fn parse_chord(token: &str) -> Result<Chord, String> {
    // The plus key itself: "+" or "cmd++".
    let (mods_part, key_part) = if token == "+" {
        ("", "+")
    } else if let Some(m) = token.strip_suffix("++") {
        (m, "+")
    } else {
        match token.rfind('+') {
            Some(i) => (&token[..i], &token[i + 1..]),
            None => ("", token),
        }
    };
    let mut mods = Modifiers::default();
    if !mods_part.is_empty() {
        for m in mods_part.split('+') {
            if m.is_empty() {
                return Err(format!("{token:?} has an empty part between + signs."));
            }
            if !modifier(&mut mods, m) {
                return Err(format!(
                    "{m:?} in {token:?} is not a modifier; modifiers come before the key."
                ));
            }
        }
    }
    if key_part.is_empty() {
        return Err(format!("{token:?} has no key after its modifiers."));
    }
    let Some((code, name, shifted)) = key(key_part) else {
        let mut probe = Modifiers::default();
        return Err(if modifier(&mut probe, key_part) {
            format!("{token:?} has no key after its modifiers.")
        } else {
            format!("unknown key {key_part:?} in {token:?}.")
        });
    };
    mods.shift |= shifted;
    Ok(Chord { code, mods, name })
}

/// Parses `mac_key` text: chords separated by whitespace, each optional
/// modifiers and a key joined by `+`. Errors name the problem and end with
/// the accepted names.
pub fn parse_keys(s: &str) -> Result<Vec<Chord>, String> {
    let tokens: Vec<&str> = s.split_whitespace().collect();
    if tokens.is_empty() {
        return Err(format!("no keys given. {ACCEPTED}"));
    }
    tokens
        .into_iter()
        .map(|t| parse_chord(t).map_err(|e| format!("{e} {ACCEPTED}")))
        .collect()
}

/// The events of one chord: key down then key up, each carrying the
/// chord's modifier flags.
pub fn chord_events(c: &Chord) -> Vec<KeyEvent> {
    vec![
        KeyEvent::Key {
            code: c.code,
            down: true,
            mods: c.mods,
        },
        KeyEvent::Key {
            code: c.code,
            down: false,
            mods: c.mods,
        },
    ]
}
