//! Key events in the background (DESIGN 6.2, 8.1): `mac_key`, and the key
//! route `mac_type` and `mac_set_value` fall back to. Keys go to the target
//! app's pid alone through [`Platform::post_keys`]; nothing reaches the
//! global event stream (take-over, M3).
//!
//! Keys are never sent while a password field has focus (`refused_field`),
//! and only to an element that is the app's focused element (AXFocused alone
//! is not enough: an element in a window that is not key reads focused while
//! the keys go to the key window).
//!
//! A post that fails, or text keys that left a text field unchanged, gives
//! `needs_takeover` (with the take-over retry while take-over is on) and
//! marks the app
//! `background=unreliable` for the session. Other keys after which nothing
//! visible changed (no window change, no text or selection change in the
//! focused element) give the No change verdict: caret moves and copying
//! leave nothing else to see.
//!
//! The implicit key fallbacks (`mac_set_value`, `mac_type` auto) never send
//! text holding a newline or tab, since those go as real Return and Tab keys
//! that can send a message, press a default button or move focus.

use fm_proto::os::{PRODUCT, TOOL_PREFIX, localize};
use std::time::Duration;

use fm_ax_api::input::{self, Chord, KeyEvent, Modifiers};
use fm_ax_api::names::{action, attr, role, subrole};
use fm_ax_api::{AxBackend, AxErr, AxValue, Clock, Platform};
use fm_proto::audit::AuditTarget;
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{AuditFacts, CallContext};
use fm_proto::ids::SessionId;
use fm_proto::results::Verdict;
use fm_proto::tools::KeyArgs;

use crate::act::takeover_needed;
use crate::refs::{AppKey, Fingerprint};
use crate::resolve::fingerprint;
use crate::target::Target;
use crate::walk::{read_node, value_text};
use crate::{Done, Engine, Fail, Res, ax_error, err};

/// The audit route of anything sent as key events.
pub(crate) const KEY_ROUTE: &str = "key-events";

/// Pause between repetitions of `mac_key`, on the Clock.
const REPEAT_GAP: Duration = Duration::from_millis(20);

/// Pause after a key that may move focus, before the guards are read again
/// for the next keys (the app handles posted keys on its own time), on the
/// Clock.
pub(crate) const FOCUS_SETTLE: Duration = Duration::from_millis(150);

/// True when `e` is the release of a key that may move focus
/// ([`input::may_move_focus`]: Tab, Return, arrows and every other key but
/// plain characters and Delete, and any cmd, ctrl or fn chord).
fn moves_focus(e: &KeyEvent) -> bool {
    matches!(e, KeyEvent::Key { code, down: false, mods } if input::may_move_focus(*code, *mods))
}

/// `events` cut after each release of a key that may move focus, so the
/// guards are read again before the keys that follow it. Always at least
/// one part, so the guards run even for no events.
pub(crate) fn focus_parts(events: &[KeyEvent]) -> Vec<&[KeyEvent]> {
    let mut out = Vec::new();
    let mut from = 0;
    for (i, e) in events.iter().enumerate() {
        if moves_focus(e) && i + 1 < events.len() {
            out.push(&events[from..=i]);
            from = i + 1;
        }
    }
    if from < events.len() || out.is_empty() {
        out.push(&events[from..]);
    }
    out
}

/// The window that holds `el`: the nearest AXWindow up its parents.
pub(crate) fn window_of<B: AxBackend>(b: &B, el: &B::El) -> Option<B::El> {
    if let Ok(Some(AxValue::El(w))) = b.attr(el, attr::AXWindow)
        && matches!(b.attr(&w, attr::AXRole), Ok(Some(AxValue::Str(r))) if r == role::AXWindow)
    {
        return Some(w);
    }
    let mut cur = el.clone();
    for _ in 0..64 {
        if matches!(b.attr(&cur, attr::AXRole), Ok(Some(AxValue::Str(r))) if r == role::AXWindow) {
            return Some(cur);
        }
        match b.attr(&cur, attr::AXParent) {
            Ok(Some(AxValue::El(p))) => cur = p,
            _ => return None,
        }
    }
    None
}

/// Menu items read at most while looking for a shortcut.
const MENU_BUDGET: usize = 1500;

/// Time spent at most looking for a shortcut in the menus, on the Clock.
const MENU_TIME: Duration = Duration::from_millis(300);

/// True when key events for `text` would hold a real Return or Tab key.
pub(crate) fn has_controls(text: &str) -> bool {
    text.contains(['\n', '\r', '\t'])
}

/// Why an implicit key fallback did not send text with a newline or tab.
pub(crate) const CONTROLS_NOT_SENT: &str = "key events were not tried because the text holds a newline or tab, which they would send as a real Return or Tab key (that can send a message, press a default button or move to another field)";

/// The way to send such text on purpose, as a sentence after the reason.
pub(crate) const CONTROLS_HOW: &str =
    " To press Return and Tab on purpose, use mac_type with method \"keys\".";

/// Text as key events: Unicode text, with Return and Tab as real keys (a
/// newline typed as text is ignored by many fields).
pub(crate) fn text_events(text: &str) -> Vec<KeyEvent> {
    let text = text.replace("\r\n", "\n");
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        let code = match ch {
            '\n' | '\r' => 0x24,
            '\t' => 0x30,
            _ => {
                cur.push(ch);
                continue;
            }
        };
        if !cur.is_empty() {
            out.push(KeyEvent::Text(std::mem::take(&mut cur)));
        }
        out.extend(input::chord_events(&Chord {
            code,
            mods: Modifiers::default(),
            name: String::new(),
        }));
    }
    if !cur.is_empty() {
        out.push(KeyEvent::Text(cur));
    }
    out
}

/// A plain chord by key name (names from the table, so they parse).
fn chord(s: &str) -> Vec<KeyEvent> {
    input::parse_keys(s)
        .map(|v| v.iter().flat_map(input::chord_events).collect())
        .unwrap_or_default()
}

/// Cmd+A: select all.
pub(crate) fn select_all() -> Vec<KeyEvent> {
    chord("cmd+a")
}

/// Cmd+Down: the caret to the end of the text.
pub(crate) fn to_end() -> Vec<KeyEvent> {
    chord("cmd+Down")
}

/// The modifier number AX uses for menu shortcuts (`kAXMenuItemModifier*`:
/// shift 1, option 2, control 4, no command 8).
fn ax_modifiers(m: Modifiers) -> i64 {
    let mut n = 0;
    if m.shift {
        n |= 1;
    }
    if m.opt {
        n |= 2;
    }
    if m.ctrl {
        n |= 4;
    }
    if !m.cmd {
        n |= 8;
    }
    n
}

/// The shortcuts a chord is in a menu's words (`Shift+Cmd+S`), when it can
/// be one: a key that types a character, without fn. With shift on a
/// punctuation key it is also the shifted character without shift, the way
/// menus list Help (`Cmd+?`) and Zoom In (`Cmd++`).
fn chord_shortcuts(c: &Chord) -> Vec<String> {
    if c.mods.fn_key || (!c.mods.cmd && !c.mods.ctrl) {
        return Vec::new();
    }
    let Some(ch) = c.character() else {
        return Vec::new();
    };
    let mut out = vec![crate::menu::shortcut(&ch.to_string(), ax_modifiers(c.mods))];
    if c.mods.shift
        && let Some(up) = input::shifted(ch)
    {
        let mods = Modifiers {
            shift: false,
            ..c.mods
        };
        out.push(crate::menu::shortcut(&up.to_string(), ax_modifiers(mods)));
    }
    out
}

/// True for keys that type text where a text field has focus: a character
/// or Space, without cmd, ctrl or fn.
fn types_text(c: &Chord) -> bool {
    !c.mods.cmd
        && !c.mods.ctrl
        && !c.mods.fn_key
        && (c.character().is_some() || c.name.eq_ignore_ascii_case("Space"))
}

fn kids<B: AxBackend>(b: &B, el: &B::El) -> Vec<B::El> {
    match b.attr(el, attr::AXChildren) {
        Ok(Some(AxValue::List(l))) => l.iter().filter_map(|x| x.as_el().cloned()).collect(),
        _ => Vec::new(),
    }
}

/// How much of the menus a shortcut search may still read.
struct MenuBudget<'a, C: Clock> {
    items: usize,
    clock: &'a C,
    until: std::time::Instant,
}

impl<C: Clock> MenuBudget<'_, C> {
    /// Takes one item; false once the items or the time are used up.
    fn take(&mut self) -> bool {
        if self.items == 0 || self.clock.now() >= self.until {
            return false;
        }
        self.items -= 1;
        true
    }
}

/// The menu path (`File > Save`) of the enabled item whose shortcut is one
/// of `wants`, read from the menu bar without opening anything, within
/// [`MENU_BUDGET`] items and [`MENU_TIME`].
fn menu_path_of<B: AxBackend, C: Clock>(
    b: &B,
    clock: &C,
    pid: i32,
    wants: &[String],
) -> Option<String> {
    let app = b.app_element(pid);
    let Ok(Some(AxValue::El(bar))) = b.attr(&app, attr::AXMenuBar) else {
        return None;
    };
    let mut budget = MenuBudget {
        items: MENU_BUDGET,
        clock,
        until: clock.now() + MENU_TIME,
    };
    let mut trail = Vec::new();
    find_in_menu(b, &bar, wants, 0, &mut trail, &mut budget)
}

fn find_in_menu<B: AxBackend, C: Clock>(
    b: &B,
    parent: &B::El,
    wants: &[String],
    depth: usize,
    trail: &mut Vec<String>,
    budget: &mut MenuBudget<'_, C>,
) -> Option<String> {
    for k in kids(b, parent) {
        if !budget.take() {
            return None;
        }
        let Ok(v) = b.attrs(
            &k,
            &[
                attr::AXRole,
                attr::AXTitle,
                attr::AXMenuItemCmdChar,
                attr::AXMenuItemCmdModifiers,
                attr::AXEnabled,
            ],
        ) else {
            continue;
        };
        let get = |i: usize| v.get(i).cloned().flatten();
        let r = get(0)
            .and_then(|x| x.as_str().map(String::from))
            .unwrap_or_default();
        if r != role::AXMenuItem && r != role::AXMenuBarItem {
            continue;
        }
        // mac_menu refuses a disabled item, and everything under it.
        if matches!(get(4), Some(AxValue::Bool(false))) {
            continue;
        }
        let title = get(1)
            .and_then(|x| x.as_str().map(String::from))
            .unwrap_or_default();
        if let Some(AxValue::Str(c)) = get(2)
            && !c.is_empty()
            && !title.is_empty()
        {
            let mods = get(3).and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
            let have = crate::menu::shortcut(&c, mods);
            if wants.contains(&have) {
                let mut path = trail.clone();
                path.push(title);
                return Some(path.join(" > "));
            }
        }
        if depth < 4 && !title.is_empty() {
            for m in kids(b, &k) {
                if matches!(b.attr(&m, attr::AXRole), Ok(Some(AxValue::Str(ref s))) if s == role::AXMenu)
                {
                    trail.push(title.clone());
                    let found = find_in_menu(b, &m, wants, depth + 1, trail, budget);
                    trail.pop();
                    if found.is_some() {
                        return found;
                    }
                }
            }
        }
    }
    None
}

/// True when keys posted to the app reach `el`: the app's focused element is
/// `el` or lies inside it (a field editor). AXFocused alone is not enough.
/// How [`Engine::focus_for_keys`] gave an element the keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyFocus {
    /// It cannot have it: keys would reach another element.
    No,
    Yes,
    /// Only after its window was raised within the app (it was not the
    /// app's key window).
    Raised,
}

impl KeyFocus {
    pub(crate) fn ok(self) -> bool {
        self != KeyFocus::No
    }
}

fn has_key_focus<B: AxBackend>(b: &B, pid: i32, el: &B::El) -> bool {
    let Ok(Some(AxValue::El(mut f))) = b.attr(&b.app_element(pid), attr::AXFocusedUIElement) else {
        return false;
    };
    for _ in 0..4 {
        if f == *el {
            return true;
        }
        match b.attr(&f, attr::AXParent) {
            Ok(Some(AxValue::El(p))) => f = p,
            _ => return false,
        }
    }
    f == *el
}

/// What keys can change in a focused element that a window read may not
/// show: its role, its full text and its selection.
#[derive(Debug, Clone, PartialEq)]
struct TextState {
    role: String,
    value: Option<String>,
    sel: Option<(i64, i64)>,
}

fn text_state<B: AxBackend>(b: &B, el: &B::El) -> Option<TextState> {
    let v = b
        .attrs(
            el,
            &[attr::AXRole, attr::AXValue, attr::AXSelectedTextRange],
        )
        .ok()?;
    let get = |i: usize| v.get(i).cloned().flatten();
    Some(TextState {
        role: get(0)
            .and_then(|x| x.as_str().map(String::from))
            .unwrap_or_default(),
        value: value_text(get(1).as_ref()),
        sel: match get(2) {
            Some(AxValue::Range(l, n)) => Some((l, n)),
            _ => None,
        },
    })
}

/// Where text typed as keys goes in a field.
pub(crate) enum Sel {
    /// Wherever the selection is once the field has focus.
    AsIs,
    /// At this selection (UTF-16 location and length), put there through
    /// AXSelectedTextRange, else with `keys`, and read back before any text
    /// is sent.
    Range {
        loc: i64,
        len: i64,
        keys: Vec<KeyEvent>,
    },
}

/// What became of text sent as key events.
pub(crate) enum KeyTyped {
    /// The field reads as expected.
    Landed(String),
    /// The field reads exactly as before the keys.
    Unchanged,
    /// The field changed, but not as expected.
    Other(String),
    /// The field reports no value.
    NoValue,
    /// The element could not be given keyboard focus; nothing was sent.
    NotFocused,
    /// The selection could not be put where the text goes; no text was sent.
    NotSelected,
    /// The events could not be posted.
    PostFailed(String),
}

/// The element that has keyboard focus in an app, with its ref.
pub(crate) struct Focused<E> {
    pub el: E,
    pub n: u64,
    pub fp: Fingerprint,
}

pub(crate) fn is_password(fp: &Fingerprint) -> bool {
    fp.subrole.as_deref() == Some(subrole::AXSecureTextField)
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    /// How to send Return and Tab on purpose, as a sentence after the
    /// reason: `mac_type` with method keys where keys can be posted to an
    /// app; where they cannot (Linux), that call would only answer
    /// `needs_takeover`, so the sentence names what works instead.
    pub(crate) fn controls_how(&self) -> String {
        if self.platform.can_post_keys() {
            localize(CONTROLS_HOW).into_owned()
        } else {
            format!(
                " Return and Tab cannot be sent as keys in the background on this system; use {TOOL_PREFIX}press on the button that submits (or with action confirm on the field), or tell the user."
            )
        }
    }

    /// True once background key events failed for this app in this session
    /// (`mac_context` shows `background=unreliable`).
    pub(crate) fn background_unreliable(&self, session: &SessionId, app: &AppKey) -> bool {
        self.key_failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&(session.clone(), *app))
    }

    /// Notes that background keys did not work for this app and session.
    pub(crate) fn keys_failed(&self, session: &SessionId, app: &AppKey) {
        self.key_failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert((session.clone(), *app));
    }

    /// Posts `events` to the app's pid; a failure is noted for the session.
    /// A platform without pid-targeted posting ([`Platform::can_post_keys`]
    /// false, Linux) is not asked and fails the same way, so the caller
    /// answers `needs_takeover`.
    ///
    /// Nothing more is posted, and the call fails (`Err`) with lengths-only
    /// audit, while secure input guards the app (`secure_input_active`),
    /// while the app's focused element is a password field
    /// (`refused_field`), while it sits in a refused window (`refused_app`:
    /// a refused System Settings pane, or any window the refusal list
    /// names), or when the focused element cannot be read (the check fails
    /// closed). The events go in parts that end after each key that may
    /// move focus ([`focus_parts`]), and the checks run right before each
    /// part (after a short settle), so a Tab, Return or arrow that moves
    /// focus onto a password field or into a refused window stops the keys
    /// after it. `Ok(Ok(true))` when the focused element changed between
    /// parts.
    pub(crate) fn post_to(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
        events: &[KeyEvent],
    ) -> Res<Result<bool, String>> {
        let app = &t.app;
        let pid = app.key.pid;
        let parts = focus_parts(events);
        let mut first: Option<Option<B::El>> = None;
        let mut moved = false;
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                self.clock.sleep(FOCUS_SETTLE);
            }
            let focused = self.guard_keys(t, i > 0, KEY_ROUTE)?;
            match &first {
                None => first = Some(focused),
                Some(was) => moved |= *was != focused,
            }
            let r = if self.platform.can_post_keys() {
                let at = self.clock.now();
                let r = self.platform.post_keys(pid, part);
                self.own_posts_since(at);
                r
            } else {
                Err(fm_ax_api::NO_KEY_POSTING.to_string())
            };
            if r.is_err() {
                self.keys_failed(&ctx.session, &app.key);
                return Ok(r.map(|()| moved));
            }
        }
        Ok(Ok(moved))
    }

    /// The checks before keys are posted to `t`'s app: secure input, then
    /// the app's focused element, which must be readable and not a password
    /// field, then the refusal of the window that holds it (else `t`'s own
    /// window, its title read again). `sent`: earlier keys of the same call
    /// already went. Gives the focused element (`None` when nothing has
    /// focus). Used before every part of a key post, by pid or through
    /// take-over (`route` names which, for the audit).
    pub(crate) fn guard_keys(
        &self,
        t: &Target<B::El>,
        sent: bool,
        route: &str,
    ) -> Res<Option<B::El>> {
        let app = &t.app;
        let mut audit_t = t.audit();
        if sent {
            // Whatever went before, nothing of what follows is recorded.
            self.refuse_secure_input(t, &audit_t, route)
                .map_err(|mut f| {
                    f.err.message = format!(
                        "{} Keys before that point were sent; the rest were not.",
                        f.err.message
                    );
                    f
                })?;
        } else {
            self.refuse_secure_input(t, &audit_t, route)?;
        }
        let pid = app.key.pid;
        type Read<E> = Result<
            Option<(
                E,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<(E, String)>,
            )>,
            AxErr,
        >;
        let read: Result<Read<B::El>, ToolError> = self.ax(&app.key, &app.name, move |b, _| {
            let f = match b.attr(&b.app_element(pid), attr::AXFocusedUIElement) {
                Ok(Some(AxValue::El(f))) => f,
                // Nothing has focus, or the app has no such attribute.
                Ok(_) | Err(AxErr::NoValue | AxErr::AttributeUnsupported) => return Ok(None),
                Err(e) => return Err(e),
            };
            let s = |e: &B::El, n| -> Result<Option<String>, AxErr> {
                match b.attr(e, n) {
                    Ok(v) => Ok(v.and_then(|v| v.as_str().map(String::from))),
                    Err(AxErr::NoValue | AxErr::AttributeUnsupported) => Ok(None),
                    Err(e) => Err(e),
                }
            };
            let sub = s(&f, attr::AXSubrole)?;
            let title = s(&f, attr::AXTitle).ok().flatten();
            let desc = s(&f, attr::AXDescription).ok().flatten();
            let win = window_of(b, &f).map(|w| {
                let title = s(&w, attr::AXTitle).ok().flatten().unwrap_or_default();
                (w, title)
            });
            Ok(Some((f, sub, title, desc, win)))
        });
        let sent_note = if sent {
            "Keys before that point were sent; the rest were not."
        } else {
            "No keys were sent."
        };
        let unreadable = |e: ToolError| {
            let mut f = Fail::new(
                ToolError::new(
                    e.code,
                    format!(
                        "the focused element in {} could not be read ({}), and keys could land in a password field. {sent_note}",
                        t.where_(),
                        e.message.trim_end_matches('.')
                    ),
                ),
                AuditFacts::default(),
            );
            f.audit.target = Some(t.audit());
            f.audit.route = Some(route.into());
            f.audit.password_input = sent;
            f
        };
        let focused = match read {
            Ok(Ok(f)) => f,
            Ok(Err(e)) => return Err(unreadable(ax_error(e, &app.name))),
            Err(e) => return Err(unreadable(e)),
        };
        let (el, win) = match focused {
            None => (None, None),
            Some((el, sub, title, desc, win)) => {
                if sub.as_deref() == Some(subrole::AXSecureTextField) {
                    let name = title
                        .or(desc)
                        .filter(|s| !s.is_empty())
                        .map(|n| format!(" {}", crate::roles::quoted_exact(&n, 60)))
                        .unwrap_or_default();
                    let mut f = self.refuse_password("", audit_t);
                    f.err.message = if sent {
                        format!(
                            "focus moved to a password field{name} in {}; agents never type or read passwords, so the keys after that point were not sent.",
                            t.where_()
                        )
                    } else {
                        format!(
                            "the focused element in {} is a password field{name}; agents never type or read passwords, so no keys were sent.",
                            t.where_()
                        )
                    };
                    return Err(f);
                }
                (Some(el), win)
            }
        };
        // The window the keys reach: the focused element's, else the
        // target's own (its title and pane read again).
        let win = match win {
            Some((w_el, title)) => {
                let mut w = t.win.clone();
                if w.el != w_el {
                    w.cg = None;
                    w.frame = None;
                }
                w.el = w_el;
                w.title = title;
                w
            }
            None => {
                let e = t.win.el.clone();
                let title = self
                    .ax(&app.key, &app.name, move |b, _| {
                        b.attr(&e, attr::AXTitle)
                            .ok()
                            .flatten()
                            .and_then(|v| v.as_str().map(String::from))
                    })
                    .ok()
                    .flatten();
                let mut w = t.win.clone();
                if let Some(title) = title {
                    w.title = title;
                }
                w
            }
        };
        if let Some(why) = self.window_refusal(app, &win) {
            audit_t.title = Some(win.title.clone());
            let mut f = self.refused(why, Some(audit_t));
            f.audit.password_input = true;
            // A refused window is never named (mac_context lists it by id
            // only).
            let where_ = if win.el == t.win.el {
                "the window".to_string()
            } else {
                format!("another window of {} (not the target window)", app.name)
            };
            f.err.message = format!(
                "the keys would reach {where_}, which is refused: {} {sent_note}",
                f.err.message
            );
            f.audit.route = Some(route.into());
            return Err(f);
        }
        Ok(el)
    }

    /// `secure_input_active` when secure input guards `t`'s app (DESIGN
    /// 11.4): on and held by that app, or on with no holder known. The audit
    /// keeps lengths only.
    pub(crate) fn refuse_secure_input(
        &self,
        t: &Target<B::El>,
        audit_t: &AuditTarget,
        route: &str,
    ) -> Res<()> {
        let s = self.platform.secure_input();
        if !s.guards(t.app.key.pid) {
            return Ok(());
        }
        let who = match s {
            fm_ax_api::SecureInput::On(Some(_)) => t.app.name.clone(),
            _ => "an app".to_string(),
        };
        Err(Fail::new(
            ToolError::new(
                ErrorCode::SecureInputActive,
                format!(
                    "secure input is on ({who} holds the keyboard for a password prompt), so {PRODUCT} sends no text or keys to {}.",
                    t.app.name
                ),
            ),
            AuditFacts {
                target: Some(audit_t.clone()),
                route: Some(route.into()),
                password_input: true,
                ..AuditFacts::default()
            },
        ))
    }

    /// The app's focused element, given a ref; `None` when nothing has focus.
    pub(crate) fn focused_element(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
    ) -> Res<Option<Focused<B::El>>> {
        let pid = t.app.key.pid;
        let found = self
            .ax(
                &t.app.key,
                &t.app.name,
                move |b, _| -> Result<Option<_>, AxErr> {
                    let app = b.app_element(pid);
                    let Ok(Some(AxValue::El(f))) = b.attr(&app, attr::AXFocusedUIElement) else {
                        return Ok(None);
                    };
                    let win = window_of(b, &f).map(|w| {
                        let title = b
                            .attr(&w, attr::AXTitle)
                            .ok()
                            .flatten()
                            .and_then(|v| v.as_str().map(String::from))
                            .unwrap_or_default();
                        (w, title)
                    });
                    let (node, _) = read_node(b, &f, Vec::new())?;
                    Ok(Some((node, win)))
                },
            )?
            .map_err(|e| Fail::from(ax_error(e, &t.app.name)).with_target(Some(t.audit())))?;
        let Some((node, win)) = found else {
            return Ok(None);
        };
        // The focused element may sit in another window than the target
        // (a prompt the app put in front): that window is judged too, and
        // nothing in a refused one is named or given a ref.
        if let Some((el, title)) = win
            && el != t.win.el
        {
            let mut w = t.win.clone();
            w.el = el;
            w.title = title;
            w.cg = None;
            w.frame = None;
            if let Some(why) = self.window_refusal(&t.app, &w) {
                let mut f = self.refused(why, Some(t.audit()));
                f.err.message = format!(
                    "the focused element of {} is in another window, which is refused: {}",
                    t.app.name, f.err.message
                );
                return Err(f);
            }
        }
        let fp = fingerprint(&node);
        let n = {
            let mut st = self.lock();
            let ss = st.sessions.entry(ctx.session.clone()).or_default();
            ss.refs.assign(
                t.app.key,
                &t.win.el,
                &node.el,
                fp.clone(),
                None,
                &mut || self.next_ref.next(),
            )
        };
        Ok(Some(Focused { el: node.el, n, fp }))
    }

    /// True when keys posted to the app now reach `el` (see
    /// [`has_key_focus`]).
    pub(crate) fn has_focus(&self, t: &Target<B::El>, el: &B::El) -> bool {
        let e = el.clone();
        let pid = t.app.key.pid;
        self.ax(&t.app.key, &t.app.name, move |b, _| {
            has_key_focus(b, pid, &e)
        })
        .unwrap_or(false)
    }

    /// Gives `el` keyboard focus through AXFocused unless keys already reach
    /// it. True when the app's focused element is `el` (or inside it)
    /// afterwards; an element that only reads AXFocused true may sit in a
    /// window that is not key, where pid-posted keys never arrive.
    pub(crate) fn focus_for_keys(&self, t: &Target<B::El>, el: &B::El) -> Res<KeyFocus> {
        let e = el.clone();
        let win = t.win.el.clone();
        let pid = t.app.key.pid;
        let r = self.ax(
            &t.app.key,
            &t.app.name,
            move |b, _| -> Result<KeyFocus, AxErr> {
                if has_key_focus(b, pid, &e) {
                    return Ok(KeyFocus::Yes);
                }
                if !b.settable(&e, attr::AXFocused).unwrap_or(false) {
                    return Ok(KeyFocus::No);
                }
                b.set_attr(&e, attr::AXFocused, AxValue::Bool(true))?;
                if has_key_focus(b, pid, &e) {
                    return Ok(KeyFocus::Yes);
                }
                // A field in a window that is not the app's key window reads
                // focused but gets no keys. Raise its window within the app
                // (AXRaise, as mac_window raise: the app is not activated),
                // which makes it the app's key window, then focus again.
                if b.perform(&win, action::AXRaise).is_err() {
                    return Ok(KeyFocus::No);
                }
                let _ = b.set_attr(&e, attr::AXFocused, AxValue::Bool(true));
                Ok(if has_key_focus(b, pid, &e) {
                    KeyFocus::Raised
                } else {
                    KeyFocus::No
                })
            },
        )?;
        r.map_err(|e| Fail::from(ax_error(e, &t.app.name)))
    }

    /// Puts the selection of the focused `el` at `loc`, `len` before text is
    /// typed: through AXSelectedTextRange when it is settable, else by
    /// posting `keys` alone. `None` once the range reads back as asked (or
    /// the field is empty, where every selection is the same); else what to
    /// report, with no text sent.
    fn select_for_keys(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
        el: &B::El,
        loc: i64,
        len: i64,
        keys: Vec<KeyEvent>,
    ) -> Res<Option<KeyTyped>> {
        let read = |b: &B, e: &B::El| match b.attr(e, attr::AXSelectedTextRange) {
            Ok(Some(AxValue::Range(l, n))) => Some((l, n)),
            _ => None,
        };
        let e = el.clone();
        let done = self.ax(&t.app.key, &t.app.name, move |b, _| {
            let v = b.attr(&e, attr::AXValue).ok().flatten();
            if value_text(v.as_ref()).as_deref() == Some("") || read(b, &e) == Some((loc, len)) {
                return true;
            }
            b.settable(&e, attr::AXSelectedTextRange).unwrap_or(false)
                && b.set_attr(&e, attr::AXSelectedTextRange, AxValue::Range(loc, len))
                    .is_ok()
                && read(b, &e) == Some((loc, len))
        })?;
        if done {
            return Ok(None);
        }
        if keys.is_empty() {
            return Ok(Some(KeyTyped::NotSelected));
        }
        if let Err(e) = self.post_to(ctx, t, &keys)? {
            return Ok(Some(KeyTyped::PostFailed(e)));
        }
        let start = self.clock.now();
        loop {
            let e = el.clone();
            let at = self
                .ax(&t.app.key, &t.app.name, move |b, _| read(b, &e))
                .ok()
                .flatten();
            if at == Some((loc, len)) {
                return Ok(None);
            }
            if self.clock.now().saturating_duration_since(start) >= self.cfg.verify_window {
                return Ok(Some(KeyTyped::NotSelected));
            }
            self.clock.sleep(self.cfg.poll);
        }
    }

    /// The element's value as text, polled until `ok` holds or the verify
    /// window passes.
    fn value_until(
        &self,
        t: &Target<B::El>,
        el: &B::El,
        ok: &dyn Fn(&str) -> bool,
    ) -> Option<String> {
        let start = self.clock.now();
        loop {
            let e = el.clone();
            let v = self
                .ax(&t.app.key, &t.app.name, move |b, _| {
                    b.attr(&e, attr::AXValue)
                })
                .ok()
                .and_then(|r| r.ok())
                .flatten();
            let v = value_text(v.as_ref());
            if v.as_deref().is_some_and(ok)
                || self.clock.now().saturating_duration_since(start) >= self.cfg.verify_window
            {
                return v;
            }
            self.clock.sleep(self.cfg.poll);
        }
    }

    /// Focuses `el`, puts the selection where `sel` says (confirmed before
    /// any text goes), sends `text` as key events to the app, and reads the
    /// field back until `expect` holds. Text keys that change nothing are
    /// noted for the session.
    pub(crate) fn type_keys(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
        el: &B::El,
        sel: Sel,
        text: &str,
        expect: &dyn Fn(&str) -> bool,
    ) -> Res<KeyTyped> {
        if !self.focus_for_keys(t, el)?.ok() {
            return Ok(KeyTyped::NotFocused);
        }
        if let Sel::Range { loc, len, keys } = sel
            && let Some(r) = self.select_for_keys(ctx, t, el, loc, len, keys)?
        {
            return Ok(r);
        }
        let e = el.clone();
        let before = self
            .ax(&t.app.key, &t.app.name, move |b, _| {
                b.attr(&e, attr::AXValue)
            })?
            .ok()
            .flatten();
        let before = value_text(before.as_ref());
        let events = text_events(text);
        if let Err(e) = self.post_to(ctx, t, &events)? {
            return Ok(KeyTyped::PostFailed(e));
        }
        Ok(match self.value_until(t, el, expect) {
            Some(v) if expect(&v) => KeyTyped::Landed(v),
            Some(v) if before.as_deref() == Some(v.as_str()) => {
                self.keys_failed(&ctx.session, &t.app.key);
                KeyTyped::Unchanged
            }
            Some(v) => KeyTyped::Other(v),
            None => KeyTyped::NoValue,
        })
    }

    /// `refused_field` for a password field that has or would get the keys.
    pub(crate) fn refuse_password(&self, label: &str, audit_t: AuditTarget) -> Fail {
        Fail::new(
            ToolError::new(
                ErrorCode::RefusedField,
                format!("{label} is a password field; agents never type or read passwords."),
            ),
            AuditFacts {
                target: Some(audit_t),
                route: Some(KEY_ROUTE.into()),
                password_input: true,
                ..AuditFacts::default()
            },
        )
    }

    pub(crate) fn mac_key_background(&self, ctx: &CallContext, a: &KeyArgs) -> Res<Done> {
        let chords = input::parse_keys(&a.text).map_err(|e| {
            let msg = e.strip_suffix(input::ACCEPTED).unwrap_or(&e).trim_end();
            Fail::from(
                ToolError::new(ErrorCode::InvalidArgs, msg.to_string())
                    .with_details(input::ACCEPTED),
            )
        })?;
        let times = a.repeat.unwrap_or(1);
        if !(1..=100).contains(&times) {
            return Err(err(
                ErrorCode::InvalidArgs,
                format!("repeat must be 1 to 100, not {times}."),
            ));
        }
        // The target: the ref (focused first), else the app's focused element.
        // `el` is the ref; `key_el` is where the keys go when it is known.
        let (t, el, key_el, label, audit_t, note) = match &a.ref_ {
            Some(r) => {
                let res = self.prepare(ctx, r)?;
                if let Some(app) = &a.app {
                    let named = self.resolve_app(app).map_err(Fail::from)?;
                    if named.key != res.target.app.key {
                        return Err(err(
                            ErrorCode::InvalidArgs,
                            format!(
                                "m{} belongs to {}, not {}; leave app out with ref.",
                                res.n, res.target.app.name, named.name
                            ),
                        ));
                    }
                }
                let audit_t = res.target.audit_el(Some(res.n), &res.fp.role, &res.fp.name);
                if is_password(&res.fp) {
                    return Err(self.refuse_password(&res.label(), audit_t));
                }
                let pre = self.before(&res.target, &audit_t)?;
                self.check_blocked(ctx, &res, &pre)?;
                (
                    res.target.clone(),
                    Some(res.el.clone()),
                    Some(res.el.clone()),
                    Some(res.label()),
                    audit_t,
                    res.note.clone(),
                )
            }
            None => {
                let t = self.target_window(ctx, None, a.app.as_deref())?;
                match self.focused_element(ctx, &t)? {
                    Some(f) => {
                        let label = format!("{} [m{}]", f.fp.label(), f.n);
                        let audit_t = t.audit_el(Some(f.n), &f.fp.role, &f.fp.name);
                        if is_password(&f.fp) {
                            return Err(self.refuse_password(&label, audit_t));
                        }
                        (t, None, Some(f.el), Some(label), audit_t, None)
                    }
                    None => {
                        let audit_t = t.audit();
                        (t, None, None, None, audit_t, None)
                    }
                }
            }
        };
        let fail_with = |msg: String| {
            let mut f = takeover_needed(msg);
            f.audit.target = Some(audit_t.clone());
            f.audit.route = Some(KEY_ROUTE.into());
            f.audit.text_target_checked = true;
            f
        };
        let place = match &label {
            Some(l) => format!("{l} in {}", t.where_()),
            None => t.where_(),
        };
        let raised = match &el {
            Some(el) => match self.focus_for_keys(&t, el)? {
                KeyFocus::No => {
                    return Err(fail_with(format!(
                        "{place} cannot take keyboard focus through accessibility, so keys sent to {} would reach another element.",
                        t.app.name
                    )));
                }
                KeyFocus::Yes => None,
                KeyFocus::Raised => Some(format!(
                    "Note: window {} was raised within {} (the app was not activated) so it takes the keys.",
                    crate::roles::quoted_exact(&t.win.title, 80),
                    t.app.name
                )),
            },
            None => None,
        };
        // The menu item with this shortcut, if any (only reads the menu bar;
        // read after the keys, since only the result text needs it).
        let hint = || {
            self.menu_hint(&t, &chords).map(|p| {
                format!(
                    "This is the shortcut of {TOOL_PREFIX}menu path {}; {TOOL_PREFIX}menu is more reliable.",
                    crate::roles::quoted_exact(&p, 120)
                )
            })
        };
        let with_hint = |msg: String, hint: &Option<String>| match hint {
            Some(h) => format!("{msg} {h}"),
            None => msg,
        };
        // Read after focusing, so the focus change is not taken for the
        // keys' effect.
        let before = self.before(&t, &audit_t)?;
        let text_before = key_el.as_ref().and_then(|e| self.text_state_of(&t, e));
        let front = self.platform.frontmost_pid();
        let keys: Vec<String> = chords.iter().map(Chord::label).collect();
        let keys = keys.join(" ");
        let events: Vec<KeyEvent> = chords.iter().flat_map(input::chord_events).collect();
        let ends_moving = events.last().is_some_and(moves_focus);
        // Keys that may move focus get the time to land before the guards
        // are read again for the next repetition.
        let gap = if events.iter().any(moves_focus) {
            FOCUS_SETTLE
        } else {
            REPEAT_GAP
        };
        // Whether the focused element changed while the keys went: the
        // typed text may then have reached another field, so the audit
        // keeps lengths only.
        let mut focus_moved = false;
        for i in 0..times {
            if i > 0 {
                self.clock.sleep(gap);
            }
            let posted = self.post_to(ctx, &t, &events).map_err(|mut f| {
                f.audit.target = Some(audit_t.clone());
                if i > 0 && !f.err.message.contains("that point") {
                    f.err
                        .message
                        .push_str(&format!(" It was sent {i} of {times} times before that."));
                }
                f
            })?;
            if let Ok(m) = posted {
                focus_moved |= m;
            }
            if let Err(e) = posted {
                let sent = if i > 0 {
                    format!(" after {i} of {times} times")
                } else {
                    String::new()
                };
                return Err(fail_with(with_hint(
                    format!("key events could not be sent to {}{sent}: {e}.", t.app.name),
                    &hint(),
                ))
                .routable());
            }
        }
        let effect = self.effect(&t, &before);
        let hint = hint();
        let verdict = if effect.changes.is_empty() && !effect.read_failed && !effect.partial {
            // Caret moves, selections and edits past what a window read
            // shows: the focused element's own text and selection.
            let text_after = key_el.as_ref().and_then(|e| self.text_state_of(&t, e));
            let seen = match (&text_before, &text_after) {
                (Some(b), Some(a)) if b.value != a.value => {
                    Some("the focused element's text changed")
                }
                (Some(b), Some(a)) if b.sel != a.sel => Some("the text selection moved"),
                _ => None,
            };
            match seen {
                Some(evidence) => Verdict::Verified {
                    evidence: evidence.into(),
                },
                None => {
                    let text_keys = chords.iter().any(types_text);
                    let unchanged_field = matches!(
                        (&text_before, &text_after),
                        (Some(b), Some(a)) if crate::roles::is_text_entry(&a.role)
                            && a.value.is_some()
                            && a.value == b.value
                    );
                    if text_keys && unchanged_field {
                        self.keys_failed(&ctx.session, &t.app.key);
                        return Err(fail_with(with_hint(
                            format!(
                                "no change was detected within 1.5 s after {keys} was sent to {place}: the text did not change, so {} may take these keys only while it is frontmost.",
                                t.app.name
                            ),
                            &hint,
                        ))
                        .routable());
                    }
                    Verdict::NoChange {
                        within: Duration::from_millis(1500),
                        next_step: format!(
                            "The keys were sent, but nothing that accessibility shows changed; some keys leave nothing to see (copying, for one), and {} may take keys only while it is frontmost. Call {TOOL_PREFIX}read to check the window before sending the keys again",
                            t.app.name
                        ),
                    }
                }
            }
        } else {
            Self::verdict_of(
                &effect,
                &localize("Call mac_read to check the window before sending the keys again"),
            )
        };
        let mut notes: Vec<String> = note.into_iter().collect();
        notes.extend(raised);
        notes.extend(hint);
        let (more, activated) = self.notes(ctx, &t.app, front);
        notes.extend(more);
        let times_word = if times > 1 {
            format!(" {times} times")
        } else {
            String::new()
        };
        let done = format!(
            "Pressed {}{times_word} in {place} by key events sent to {} alone",
            crate::roles::quoted_exact(&keys, 80),
            t.app.name
        );
        let (text, lines) = self.report(
            ctx,
            &t,
            done,
            &effect.changes,
            verdict.clone(),
            notes,
            el.as_ref(),
            a.return_mode.unwrap_or_default(),
        );
        Ok(Done {
            text,
            audit: AuditFacts {
                target: Some(audit_t),
                route: Some(KEY_ROUTE.into()),
                verdict: Some(verdict.code()),
                changes: lines,
                text_target_checked: !focus_moved && !(times > 1 && ends_moving),
                activation: activated,
                ..AuditFacts::default()
            },
        })
    }

    /// The menu path whose shortcut is the single chord sent, if any.
    fn menu_hint(&self, t: &Target<B::El>, chords: &[Chord]) -> Option<String> {
        let [c] = chords else {
            return None;
        };
        let wants = chord_shortcuts(c);
        if wants.is_empty() {
            return None;
        }
        let pid = t.app.key.pid;
        self.ax(&t.app.key, &t.app.name, move |b, clock| {
            menu_path_of(b, clock, pid, &wants)
        })
        .ok()
        .flatten()
    }

    fn text_state_of(&self, t: &Target<B::El>, el: &B::El) -> Option<TextState> {
        let e = el.clone();
        self.ax(&t.app.key, &t.app.name, move |b, _| text_state(b, &e))
            .ok()
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use fm_ax_api::fake::{FakeAx, FakeClock, FakePlatform};
    use fm_proto::policy::RefusedRules;

    use super::*;

    #[test]
    fn text_becomes_unicode_text_with_real_return_and_tab() {
        let ev = text_events("a\r\nb\tc");
        assert_eq!(ev.len(), 7);
        assert_eq!(ev[0], KeyEvent::Text("a".into()));
        assert!(matches!(
            ev[1],
            KeyEvent::Key {
                code: 0x24,
                down: true,
                ..
            }
        ));
        assert!(matches!(
            ev[2],
            KeyEvent::Key {
                code: 0x24,
                down: false,
                ..
            }
        ));
        assert_eq!(ev[3], KeyEvent::Text("b".into()));
        assert!(matches!(
            ev[4],
            KeyEvent::Key {
                code: 0x30,
                down: true,
                ..
            }
        ));
        assert_eq!(ev[6], KeyEvent::Text("c".into()));
        assert!(text_events("").is_empty());
        assert!(has_controls("a\nb") && has_controls("a\r") && has_controls("\t"));
        assert!(!has_controls("plain text"));
        assert_eq!(select_all().len(), 2);
        assert_eq!(to_end().len(), 2);
    }

    #[test]
    fn chords_read_like_menu_shortcuts() {
        let one = |s: &str| input::parse_keys(s).unwrap().remove(0);
        let sc = |s: &str| chord_shortcuts(&one(s));
        assert_eq!(sc("cmd+s"), vec!["Cmd+S"]);
        assert_eq!(sc("shift+cmd+z"), vec!["Shift+Cmd+Z"]);
        assert_eq!(sc("ctrl+opt+cmd+x"), vec!["Ctrl+Opt+Cmd+X"]);
        // Shifted punctuation also reads the way menus list it.
        assert_eq!(sc("cmd+?"), vec!["Shift+Cmd+/", "Cmd+?"]);
        assert_eq!(sc("cmd++"), vec!["Shift+Cmd+=", "Cmd++"]);
        assert_eq!(sc("shift+opt+cmd+/"), vec!["Opt+Shift+Cmd+/", "Opt+Cmd+?"]);
        assert!(sc("Return").is_empty());
        assert!(sc("s").is_empty());
        assert!(sc("ctrl+opt+F5").is_empty());
        assert!(types_text(&one("a")) && types_text(&one("shift+a")));
        assert!(types_text(&one("Space")) && types_text(&one("opt+e")));
        assert!(!types_text(&one("cmd+a")) && !types_text(&one("Right")));
        assert!(!types_text(&one("Return")) && !types_text(&one("ctrl+a")));
    }

    #[test]
    fn failures_are_kept_per_session_and_app() {
        let ax = Arc::new(FakeAx::new());
        let e = Engine::new(
            ax,
            Arc::new(FakePlatform::new()),
            Arc::new(FakeClock::new()),
            Arc::new(RefusedRules::defaults()),
        );
        let s1 = SessionId::new("s1").unwrap();
        let s2 = SessionId::new("s2").unwrap();
        let k = AppKey { pid: 7, start: 1 };
        assert!(!e.background_unreliable(&s1, &k));
        e.keys_failed(&s1, &k);
        assert!(e.background_unreliable(&s1, &k));
        assert!(!e.background_unreliable(&s2, &k));
        assert!(!e.background_unreliable(&s1, &AppKey { pid: 7, start: 2 }));
    }
}
