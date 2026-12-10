//! `mac_menu` and `mac_menu_list` (DESIGN 6.2): menu bar paths split on `>`
//! or `/` or given as an array, case and ellipsis normalized, AXPress per
//! level; disabled items give `menu_item_disabled` and missing ones
//! `menu_item_not_found`; `mac_menu_list` shows enabled state and shortcuts
//! and presses nothing; with a ref, the element's context menu (AXShowMenu)
//! is used instead. `list: true` on `mac_menu` is a deprecated alias of
//! `mac_menu_list` until M3 (DECISIONS 19).
//!
//! A disabled item (DESIGN 6.4) says why it may be disabled: whether the
//! app is in front, its focused window, and whether a sheet is open on it.
//! A close command (File > Close) the app disables while its window still
//! has an enabled close button is done by pressing that button instead, and
//! the result says so.

use fm_ax_api::names::{action, attr, role};
use fm_ax_api::{AxBackend, AxErr, AxValue, Clock, Pid, Platform};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{AuditFacts, CallContext};
use fm_proto::os::{TOOL_PREFIX, localize};
use fm_proto::text::titles_match;
use fm_proto::tools::{MenuArgs, MenuListArgs, MenuPath, ToolCall, WindowAction, WindowArgs};

use crate::act::Effect;
use crate::diff::Snap;
use crate::roles::quoted;
use crate::target::{Target, app_audit};
use crate::{Done, Engine, Fail, Res, ax_error, err};

/// The titles of a menu path.
pub(crate) fn parse_path(p: &MenuPath) -> Vec<String> {
    let parts: Vec<String> = match p {
        MenuPath::One(s) if s.contains('>') => s.split('>').map(String::from).collect(),
        MenuPath::One(s) if s.contains('/') => s.split('/').map(String::from).collect(),
        MenuPath::One(s) => vec![s.clone()],
        MenuPath::Many(v) => v.clone(),
    };
    parts
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// A shortcut from AXMenuItemCmdChar and AXMenuItemCmdModifiers
/// (bits: 1 shift, 2 option, 4 control, 8 no command).
pub(crate) fn shortcut(ch: &str, mods: i64) -> String {
    let mut s = String::new();
    if mods & 4 != 0 {
        s.push_str("Ctrl+");
    }
    if mods & 2 != 0 {
        s.push_str("Opt+");
    }
    if mods & 1 != 0 {
        s.push_str("Shift+");
    }
    if mods & 8 == 0 {
        s.push_str("Cmd+");
    }
    s.push_str(&ch.to_uppercase());
    s
}

#[derive(Debug, Clone)]
struct Item<E> {
    el: E,
    title: String,
    enabled: bool,
    shortcut: Option<String>,
    submenu: Option<E>,
    actions: Vec<String>,
}

fn items<B: AxBackend>(b: &B, parent: &B::El) -> Result<Vec<Item<B::El>>, AxErr> {
    let kids: Vec<B::El> = match b.attr(parent, attr::AXChildren)? {
        Some(AxValue::List(l)) => l.iter().filter_map(|x| x.as_el().cloned()).collect(),
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    for k in kids {
        let v = match b.attrs(
            &k,
            &[
                attr::AXRole,
                attr::AXTitle,
                attr::AXEnabled,
                attr::AXMenuItemCmdChar,
                attr::AXMenuItemCmdModifiers,
                attr::AXChildren,
            ],
        ) {
            Ok(v) => v,
            Err(AxErr::InvalidElement) => continue,
            Err(e) => return Err(e),
        };
        let get = |i: usize| v.get(i).cloned().flatten();
        let r = get(0)
            .and_then(|x| x.as_str().map(String::from))
            .unwrap_or_default();
        if r != role::AXMenuItem && r != role::AXMenuBarItem {
            continue;
        }
        let mut submenu = None;
        if let Some(AxValue::List(l)) = get(5) {
            for c in l.iter().filter_map(|x| x.as_el()) {
                if matches!(b.attr(c, attr::AXRole), Ok(Some(AxValue::Str(ref s))) if s == role::AXMenu)
                {
                    submenu = Some(c.clone());
                    break;
                }
            }
        }
        let shortcut = match (get(3), get(4)) {
            (Some(AxValue::Str(c)), m) if !c.is_empty() => Some(shortcut(
                &c,
                m.and_then(|x| x.as_f64()).unwrap_or(0.0) as i64,
            )),
            _ => None,
        };
        out.push(Item {
            actions: b.action_names(&k).unwrap_or_default(),
            el: k,
            title: get(1)
                .and_then(|x| x.as_str().map(String::from))
                .unwrap_or_default(),
            enabled: get(2).and_then(|x| x.as_bool()).unwrap_or(true),
            shortcut,
            submenu,
        });
    }
    Ok(out)
}

/// The AXMenu child of an item, read again after the item was opened.
fn submenu_of<B: AxBackend>(b: &B, el: &B::El) -> Option<B::El> {
    let Ok(Some(AxValue::List(l))) = b.attr(el, attr::AXChildren) else {
        return None;
    };
    l.iter()
        .filter_map(|x| x.as_el())
        .find(|c| matches!(b.attr(c, attr::AXRole), Ok(Some(AxValue::Str(ref s))) if s == role::AXMenu))
        .cloned()
}

/// A followed path: the trail of titles and the last level's items, or
/// why it could not be followed.
type Followed<E> = Result<Result<(Vec<String>, Vec<Item<E>>), Miss>, AxErr>;

/// Why a path could not be followed.
enum Miss {
    NotFound {
        trail: Vec<String>,
        part: String,
        have: Vec<String>,
    },
    Disabled(Vec<String>),
    /// The trail ends at an item with no submenu, and `next` was asked for
    /// inside it.
    NoSubmenu {
        trail: Vec<String>,
        next: String,
    },
    NoMenu,
}

/// Follows `path` from the items under `root`. With `press`, presses the
/// last item; a level on the way is pressed open only when its submenu is
/// not in the tree yet or is empty (Cocoa keeps closed menus in the tree,
/// and pressing a menu bar item of a background app can hold the reply while
/// the menu shows). Whatever was opened is cancelled on a miss or an AX error
/// (a menu must not be left open between jobs). Without `press`, only reads;
/// `through_disabled` then walks on through a disabled level (a listing
/// presses nothing, and a closed submenu's items are usually in the tree).
/// Returns the trail and the last level's items.
fn follow<B: AxBackend>(
    b: &B,
    root: &B::El,
    path: &[String],
    press: bool,
    through_disabled: bool,
) -> Followed<B::El> {
    let mut opened: Option<B::El> = None;
    let r = follow_inner(b, root, path, press, through_disabled, &mut opened);
    if !matches!(r, Ok(Ok(_)))
        && let Some(o) = &opened
    {
        let _ = b.perform(o, action::AXCancel);
    }
    r
}

/// The walk of [`follow`]; `opened` is the first item it pressed open.
fn follow_inner<B: AxBackend>(
    b: &B,
    root: &B::El,
    path: &[String],
    press: bool,
    through_disabled: bool,
    opened: &mut Option<B::El>,
) -> Followed<B::El> {
    let mut level = items(b, root)?;
    let mut trail: Vec<String> = Vec::new();
    for (i, part) in path.iter().enumerate() {
        let Some(it) = level.iter().find(|x| titles_match(&x.title, part)).cloned() else {
            return Ok(Err(Miss::NotFound {
                trail,
                part: part.clone(),
                have: level
                    .iter()
                    .map(|x| x.title.clone())
                    .filter(|t| !t.is_empty())
                    .collect(),
            }));
        };
        trail.push(it.title.clone());
        let last = i + 1 == path.len();
        if !it.enabled && (press || (!last && !through_disabled)) {
            return Ok(Err(Miss::Disabled(trail)));
        }
        if last && press {
            let a = if it.actions.iter().any(|x| x == action::AXPress) {
                action::AXPress
            } else {
                action::AXPick
            };
            b.perform(&it.el, a)?;
            return Ok(Ok((trail, Vec::new())));
        }
        let mut sub = it.submenu.clone();
        let mut next = match &sub {
            Some(s) => items(b, s)?,
            None => Vec::new(),
        };
        if press && next.is_empty() {
            // Noted first: a press that times out may still open the menu.
            if opened.is_none() {
                *opened = Some(it.el.clone());
            }
            let held = match b.perform(&it.el, action::AXPress) {
                Ok(()) => None,
                // The reply can be held while the menu is open: look for it.
                Err(AxErr::CannotComplete) => Some(AxErr::CannotComplete),
                Err(e) => return Err(e),
            };
            sub = submenu_of(b, &it.el).or(sub);
            next = match &sub {
                Some(s) => items(b, s)?,
                None => Vec::new(),
            };
            if let Some(e) = held
                && next.is_empty()
            {
                return Err(e);
            }
        }
        if sub.is_none() {
            if last {
                return Ok(Ok((trail, Vec::new())));
            }
            return Ok(Err(Miss::NoSubmenu {
                trail,
                next: path[i + 1].clone(),
            }));
        }
        level = next;
    }
    Ok(Ok((trail, level)))
}

/// The enabled state of the item at `path`, only read: `None` when a level
/// on the way is missing, disabled or not in the tree.
fn enabled_at<B: AxBackend>(b: &B, root: &B::El, path: &[String]) -> Result<Option<bool>, AxErr> {
    let Some((last, parents)) = path.split_last() else {
        return Ok(None);
    };
    let Ok((_, level)) = follow(b, root, parents, false, false)? else {
        return Ok(None);
    };
    Ok(level
        .iter()
        .find(|x| titles_match(&x.title, last))
        .map(|x| x.enabled))
}

fn list_lines<E>(items: &[Item<E>]) -> Vec<String> {
    items
        .iter()
        .map(|it| {
            if it.title.is_empty() {
                return "  ---".to_string();
            }
            let mut s = format!("  {}", it.title);
            if let Some(k) = &it.shortcut {
                s.push_str(&format!(" ({k})"));
            }
            if it.submenu.is_some() {
                s.push_str(" >");
            }
            if !it.enabled {
                s.push_str(" (disabled)");
            }
            s
        })
        .collect()
}

fn joined(trail: &[String]) -> String {
    trail.join(" > ")
}

/// Whether the path ends on a command that closes the front window (File >
/// Close, Window > Close Window), which the window's own close button does
/// too. Close Tab and Close All are not: the button would close more.
fn is_close_command(trail: &[String]) -> bool {
    trail
        .last()
        .is_some_and(|t| titles_match(t, "Close") || titles_match(t, "Close Window"))
}

/// The menu bar of the app with `pid`, if it shows one.
fn menu_bar<B: AxBackend>(b: &B, pid: Pid) -> Result<Option<B::El>, AxErr> {
    let ap = b.app_element(pid);
    Ok(b.attr(&ap, attr::AXMenuBar)?
        .and_then(|v| v.as_el().cloned()))
}

/// The note a listing through `mac_menu` ends with (DECISIONS 19: the alias
/// is accepted until M3).
pub(crate) const LIST_ALIAS_NOTE: &str = "Note: listing through mac_menu is deprecated and stops in M3; call mac_menu_list to see menus (it only reads).";

/// An app's menu bar target: the app, the window a press is judged by (its
/// focused, else main, else first window), and the audit target.
type MenuTarget<E> = (
    crate::target::App,
    Option<Target<E>>,
    fm_proto::audit::AuditTarget,
);

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    /// `mac_menu_list`: reads a menu bar, a submenu, or a ref's context
    /// menu, and presses no item.
    pub(crate) fn mac_menu_list(
        &self,
        ctx: &CallContext,
        call: &ToolCall,
        a: &MenuListArgs,
    ) -> Res<Done> {
        self.need_trust()?;
        let path = a.path.as_ref().map(parse_path).unwrap_or_default();
        self.list_menu(ctx, call, a.app.as_deref(), a.element.as_deref(), &path)
    }

    /// `mac_menu`: picks one item. `list: true`, or a ref without a path,
    /// still lists (the deprecated alias), with a note naming mac_menu_list.
    pub(crate) fn mac_menu(&self, ctx: &CallContext, call: &ToolCall, a: &MenuArgs) -> Res<Done> {
        self.need_trust()?;
        let path = a.path.as_ref().map(parse_path).unwrap_or_default();
        if a.list == Some(true) || (a.element.is_some() && path.is_empty()) {
            let mut done =
                self.list_menu(ctx, call, a.app.as_deref(), a.element.as_deref(), &path)?;
            done.text.push('\n');
            done.text.push_str(&localize(LIST_ALIAS_NOTE));
            return Ok(done);
        }
        if path.is_empty() {
            return Err(Fail::from(
                ToolError::new(
                    ErrorCode::InvalidArgs,
                    localize("mac_menu needs path, the item to pick (for example \"File > Save\"); to see what a menu holds, call mac_menu_list."),
                )
                .with_details(fm_proto::tools::expected_details(call.def())),
            ));
        }
        // The context menu of a ref: the ref names its app.
        if let Some(r) = &a.element {
            return self.context_menu(ctx, r, a.app.as_deref(), &path, false, a.return_mode);
        }
        let (app, target, audit_t) = self.menu_target(ctx, call, a.app.as_deref())?;
        let mut before = self.menu_snap(&app, target.as_ref())?;
        before.mark = self.mark(&app.key);
        let front = self.platform.frontmost_pid();
        let pid = app.key.pid;
        let r = self
            .press_path(&app, &path)
            .map_err(|e| Fail::from(e).with_target(Some(audit_t.clone())))?;
        let (trail, before, fwd) = match r {
            Ok(trail) => (trail, before, None),
            Err(Miss::Disabled(trail)) => {
                // A close command the app disables (TextEdit's File > Close
                // while it is in the background) while the window still has
                // an enabled close button: the button closes it, in the
                // background, and the result says so.
                if let Some(w) = self.close_fallback(&trail, target.as_ref()) {
                    return self.close_instead(ctx, a, &app, w, &trail, front != Some(pid));
                }
                // An app in the background can disable items it validates
                // against its key window (DECISIONS 25): bring it forward
                // for this step alone, when the setting and the user allow
                // it. Not while a sheet is open on the window: the sheet is
                // the reason, and coming forward would not change that.
                let sheet = target.as_ref().is_some_and(|t| t.win.sheet.is_some());
                if front == Some(pid) || sheet {
                    return Err(self.disabled(&app, &trail, "").with_target(Some(audit_t)));
                }
                let blocked = format!(
                    "the menu item {} is disabled in {}",
                    quoted(&joined(&trail), 120),
                    app.name
                );
                let Some(fwd) = self.bring_forward(&app, &blocked, &audit_t)? else {
                    return Err(self.disabled(&app, &trail, "").with_target(Some(audit_t)));
                };
                match self.press_in_front(&app, target.as_ref(), &path) {
                    Ok((trail, before)) => (trail, before, Some(fwd)),
                    Err(f) => {
                        return Err(crate::activate::with_back(f, self.give_back(fwd))
                            .with_target(Some(audit_t)));
                    }
                }
            }
            Err(m) => return Err(self.miss(&app.name, m).with_target(Some(audit_t))),
        };
        let done = format!(
            "Picked menu item {} in {} by AX press",
            quoted(&joined(&trail), 120),
            app.name
        );
        self.finish_menu(
            ctx,
            &app,
            target.as_ref(),
            before,
            front,
            done,
            audit_t,
            a.return_mode,
            fwd,
        )
    }

    /// Resolves `app` for its menu bar: refusals, the window a press is
    /// judged by, and this session's last window.
    fn menu_target(
        &self,
        ctx: &CallContext,
        call: &ToolCall,
        app: Option<&str>,
    ) -> Res<MenuTarget<B::El>> {
        let Some(app_name) = app else {
            return Err(Fail::from(
                ToolError::new(
                    ErrorCode::InvalidArgs,
                    format!(
                        "{} needs app (for its menu bar) or ref (for that element's context menu).",
                        call.name()
                    ),
                )
                .with_details(fm_proto::tools::expected_details(call.def())),
            ));
        };
        let app = self.resolve_app(app_name)?;
        if let Some(why) = self.app_refusal(&app) {
            return Err(self.refused(why, Some(app_audit(&app))));
        }
        let wins = self.windows_of(&app)?;
        let target = wins
            .iter()
            .position(|w| w.focused)
            .or_else(|| wins.iter().position(|w| w.main))
            .or(if wins.is_empty() { None } else { Some(0) })
            .map(|i| Target {
                app: app.clone(),
                win: wins[i].clone(),
            });
        if let Some(t) = &target {
            self.check_target(t)?;
            self.remember(ctx, t);
        }
        let audit_t = target
            .as_ref()
            .map(|t| t.audit())
            .unwrap_or_else(|| app_audit(&app));
        Ok((app, target, audit_t))
    }

    /// Lists the menu bar of `app`, the submenu at `path`, or the context
    /// menu of `element` (opened and closed again). Presses no item.
    fn list_menu(
        &self,
        ctx: &CallContext,
        call: &ToolCall,
        app: Option<&str>,
        element: Option<&str>,
        path: &[String],
    ) -> Res<Done> {
        if let Some(r) = element {
            return self.context_menu(ctx, r, app, path, true, None);
        }
        let (app, _, audit_t) = self.menu_target(ctx, call, app)?;
        let p = path.to_vec();
        let pid = app.key.pid;
        // The level at `path`, and when it reads empty, the item it ends on
        // (a plain item, or a submenu built only when it opens).
        type Listed<E> = (Vec<String>, Vec<Item<E>>, Option<Item<E>>);
        let r = self
            .ax(
                &app.key,
                &app.name,
                move |b, _| -> Result<Result<Listed<B::El>, Miss>, AxErr> {
                    let Some(bar) = menu_bar(b, pid)? else {
                        return Ok(Err(Miss::NoMenu));
                    };
                    let (trail, level) = match follow(b, &bar, &p, false, true)? {
                        Ok(x) => x,
                        Err(m) => return Ok(Err(m)),
                    };
                    let mut end = None;
                    if level.is_empty()
                        && let Some((last, parents)) = p.split_last()
                        && let Ok((_, up)) = follow(b, &bar, parents, false, true)?
                    {
                        end = up.into_iter().find(|x| titles_match(&x.title, last));
                    }
                    Ok(Ok((trail, level, end)))
                },
            )?
            .map_err(|e| Fail::from(ax_error(e, &app.name)).with_target(Some(audit_t.clone())))?;
        let (trail, level, end) =
            r.map_err(|m| self.miss(&app.name, m).with_target(Some(audit_t.clone())))?;
        let place = quoted(&joined(&trail), 80);
        let mut lines = Vec::new();
        let mut disabled = level.iter().any(|x| !x.enabled && !x.title.is_empty());
        match &end {
            // A plain item, not a submenu: its own line.
            Some(it) if it.submenu.is_none() => {
                lines.push(format!(
                    "{place} in {} is a menu item, not a submenu:",
                    app.name
                ));
                lines.extend(list_lines(std::slice::from_ref(it)));
                lines.push(format!(
                    "Pick it with {TOOL_PREFIX}menu {{\"app\":{},\"path\":{}}}.",
                    serde_json::Value::String(app.name.clone()),
                    serde_json::Value::String(joined(&trail))
                ));
                disabled = !it.enabled;
            }
            _ => {
                lines.push(if trail.is_empty() {
                    format!("Menu bar of {}:", app.name)
                } else {
                    format!("Menu {place} in {}:", app.name)
                });
                lines.extend(list_lines(&level));
                if level.is_empty() {
                    lines.push(
                        localize("  (reads empty while closed: some apps build a submenu only when it opens; mac_menu with the full path to an item opens it on the way)")
                            .into(),
                    );
                }
            }
        }
        // AppKit validates items against the key window, which an app in
        // the background does not have (DECISIONS 25).
        if disabled && self.platform.frontmost_pid() != Some(pid) {
            lines.push(format!(
                "Note: {} is in the background; items marked disabled may be enabled with it in front, and {TOOL_PREFIX}menu brings it forward for one step when allowed.",
                app.name
            ));
        }
        Ok(Done {
            text: lines.join("\n"),
            audit: AuditFacts {
                target: Some(audit_t),
                route: Some("ax-menu-list".into()),
                ..AuditFacts::default()
            },
        })
    }

    /// Presses the item at `path` in the app's menu bar.
    fn press_path(
        &self,
        app: &crate::target::App,
        path: &[String],
    ) -> Result<Result<Vec<String>, Miss>, ToolError> {
        let pid = app.key.pid;
        let p = path.to_vec();
        self.ax(&app.key, &app.name, move |b, _| -> Followed<B::El> {
            let Some(bar) = menu_bar(b, pid)? else {
                return Ok(Err(Miss::NoMenu));
            };
            follow(b, &bar, &p, true, false)
        })?
        .map(|r| r.map(|(trail, _)| trail))
        .map_err(|e| ax_error(e, &app.name))
    }

    /// With the app just brought forward: waits (bounded) until the item
    /// reads enabled, takes a fresh snapshot (so the activation itself is
    /// not counted as the step's change) and presses it.
    fn press_in_front(
        &self,
        app: &crate::target::App,
        target: Option<&Target<B::El>>,
        path: &[String],
    ) -> Res<(Vec<String>, Snap<B::El>)> {
        let pid = app.key.pid;
        self.until_ready(|| {
            let p = path.to_vec();
            matches!(
                self.ax(&app.key, &app.name, move |b, _| {
                    match menu_bar(b, pid)? {
                        Some(bar) => enabled_at(b, &bar, &p),
                        None => Ok(None),
                    }
                }),
                Ok(Ok(Some(true)))
            )
        });
        // The user gave input meanwhile: no press under their hands.
        if self.user_became_active().is_some() {
            return Err(self.user_active_fail(app, &app_audit(app)));
        }
        let mut before = self.menu_snap(app, target)?;
        before.mark = self.mark(&app.key);
        match self.press_path(app, path)? {
            Ok(trail) => Ok((trail, before)),
            Err(Miss::Disabled(trail)) => {
                Err(self.disabled(app, &trail, &format!(", also with {} in front", app.name)))
            }
            Err(m) => Err(self.miss(&app.name, m)),
        }
    }

    /// `menu_item_disabled` for the item at `trail`, with what may disable
    /// it: whether the app is in front, its focused (else main) window, and
    /// whether a sheet is open on it. `also` follows the app's name in the
    /// first sentence (`, also with TextEdit in front`).
    fn disabled(&self, app: &crate::target::App, trail: &[String], also: &str) -> Fail {
        let name = &app.name;
        let front = self.platform.frontmost_pid() == Some(app.key.pid);
        let state = if front {
            format!("{name} is the frontmost app")
        } else {
            format!("{name} is in the background")
        };
        let wins = self.windows_plain(app).unwrap_or_default();
        let w = wins
            .iter()
            .find(|w| w.focused)
            .or_else(|| wins.iter().find(|w| w.main))
            .or_else(|| wins.first());
        let why = match w {
            None => format!(
                "{state} and has no open window: items that act on a document need one (File > New, or {TOOL_PREFIX}open with a file)."
            ),
            Some(w) => {
                let which = if w.focused {
                    "its focused window"
                } else if w.main {
                    "its main window (no window reads focused)"
                } else {
                    "its first window (none reads focused or main)"
                };
                let label = w.label();
                match &w.sheet {
                    Some(sh) => {
                        let read = match w.wref() {
                            Some(r) => format!("{TOOL_PREFIX}read with window {r}"),
                            None => format!("{TOOL_PREFIX}read with app {}", quoted(name, 60)),
                        };
                        format!(
                            "{state}; {which} is {label}, and sheet {} is open on it, which disables the window's other commands: answer the sheet first ({read} shows its buttons).",
                            quoted(sh, 60)
                        )
                    }
                    None if !front => format!(
                        "{state}; {which} is {label}, with no sheet open. Items that act on the front window can read disabled while the app is in the background."
                    ),
                    None => format!(
                        "{state}; {which} is {label}, with no sheet open, so the item likely needs a selection or input in that window first, or does not apply to it now."
                    ),
                }
            }
        };
        err(
            ErrorCode::MenuItemDisabled,
            format!(
                "the menu item {} is disabled in {name}{also}. {why}",
                quoted(&joined(trail), 120)
            ),
        )
    }

    /// The `w<id>` of the window whose own close button can stand in for a
    /// disabled close command at `trail`: the target window, with an id, no
    /// sheet open, and an enabled close button.
    fn close_fallback(&self, trail: &[String], target: Option<&Target<B::El>>) -> Option<String> {
        if !is_close_command(trail) {
            return None;
        }
        let t = target?;
        let w = t.win.wref()?;
        if t.win.sheet.is_some() {
            return None;
        }
        let el = t.win.el.clone();
        matches!(
            self.ax(&t.app.key, &t.app.name, move |b, _| {
                crate::window::close_button(b, &el)
            }),
            Ok(Ok(Some((_, true))))
        )
        .then_some(w)
    }

    /// A close command that is disabled, done by the window's close button
    /// (`mac_window` close, so a save sheet is reported the same way), with
    /// a note saying so after the verdict.
    fn close_instead(
        &self,
        ctx: &CallContext,
        a: &MenuArgs,
        app: &crate::target::App,
        window: String,
        trail: &[String],
        background: bool,
    ) -> Res<Done> {
        let note = format!(
            "Note: the menu item {} is disabled in {}{}, so the window's own close button was pressed instead.",
            quoted(&joined(trail), 120),
            app.name,
            if background {
                " while it is in the background"
            } else {
                ""
            }
        );
        let args = WindowArgs {
            window,
            action: WindowAction::Close,
            x: None,
            y: None,
            width: None,
            height: None,
            action_summary: a.action_summary.clone(),
            return_mode: a.return_mode,
            takeover: None,
        };
        match self.mac_window(ctx, &args) {
            Ok(mut d) => {
                let mut lines: Vec<String> = d.text.lines().map(String::from).collect();
                let at = lines
                    .iter()
                    .position(|l| {
                        l.starts_with("Verified: ")
                            || l.starts_with("No change detected")
                            || l.starts_with("Unverifiable: ")
                    })
                    .map(|i| i + 1)
                    .unwrap_or(lines.len());
                lines.insert(at, note);
                d.text = lines.join("\n");
                d.audit.route = Some("ax-press-close-button-for-menu-item".into());
                Ok(d)
            }
            Err(mut f) => {
                f.err.details = Some(match f.err.details.take() {
                    Some(d) => format!("{note}\n{d}"),
                    None => note,
                });
                Err(f)
            }
        }
    }

    /// A snapshot for a menu action: the target window, or just the windows.
    fn menu_snap(&self, app: &crate::target::App, t: Option<&Target<B::El>>) -> Res<Snap<B::El>> {
        match t {
            Some(t) => self.snap(t).map_err(Fail::from),
            None => Ok(Snap {
                alive: true,
                title: String::new(),
                root: None,
                windows: self
                    .windows_of(app)?
                    .into_iter()
                    .map(|w| (w.el, w.title, w.cg))
                    .collect(),
                focused: None,
                partial: false,
                mark: None,
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_menu(
        &self,
        ctx: &CallContext,
        app: &crate::target::App,
        target: Option<&Target<B::El>>,
        before: Snap<B::El>,
        front: Option<i32>,
        done: String,
        audit_t: fm_proto::audit::AuditTarget,
        ret: Option<fm_proto::tools::ReturnMode>,
        fwd: Option<crate::activate::Forward>,
    ) -> Res<Done> {
        let effect = match target {
            Some(t) => self.effect(t, &before),
            None => {
                // Paced by AX notifications, else polled (crate::settle).
                let mut settler = self.settler(before.mark.clone());
                let mut changes = Vec::new();
                while settler.next().is_some() {
                    if let Ok(after) = self.menu_snap(app, None) {
                        changes = crate::diff::diff(&before, &after);
                    }
                    if !changes.is_empty() {
                        break;
                    }
                }
                Effect {
                    changes,
                    read_failed: false,
                    partial: false,
                }
            }
        };
        let verdict = Self::verdict_of(
            &effect,
            &localize(
                "Call mac_read to check before repeating; some menu items change nothing visible",
            ),
        );
        // Focus goes back once the step's effect is seen (or the verify
        // window passed), so the step ran with the app in front.
        let back = fwd.map(|f| self.give_back(f));
        let mut notes: Vec<String> = back.iter().map(|b| b.note()).collect();
        // After a give-back the app in front is the one to compare with.
        let front = if back.is_some() {
            self.platform.frontmost_pid()
        } else {
            front
        };
        let (more, activated) = self.notes(ctx, app, front);
        notes.extend(more);
        let (text, lines) = match target {
            Some(t) => self.report(
                ctx,
                t,
                done,
                &effect.changes,
                verdict.clone(),
                notes,
                None,
                ret.unwrap_or_default(),
            ),
            None => {
                let lines: Vec<String> = effect
                    .changes
                    .iter()
                    .map(|c| crate::diff::render_change(c, None, &mut |_| String::new()))
                    .collect();
                let rep = fm_proto::results::ActionReport {
                    done,
                    changes: lines.clone(),
                    verdict: verdict.clone(),
                    notes,
                };
                (rep.render(), lines)
            }
        };
        Ok(Done {
            text,
            audit: AuditFacts {
                target: Some(audit_t),
                route: Some("ax-menu".into()),
                verdict: Some(verdict.code()),
                changes: lines,
                activation: back.map(|b| b.audit).or(activated),
                ..AuditFacts::default()
            },
        })
    }

    fn miss(&self, app: &str, m: Miss) -> Fail {
        match m {
            Miss::NotFound { trail, part, have } => {
                let place = if trail.is_empty() {
                    "the menu bar".to_string()
                } else {
                    format!("menu {}", quoted(&joined(&trail), 80))
                };
                let details = if have.is_empty() {
                    format!("No items show in {place} through accessibility right now.")
                } else {
                    format!(
                        "Items in {place}: {}",
                        have.iter()
                            .map(|h| quoted(h, 40))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                Fail::from(
                    ToolError::new(
                        ErrorCode::MenuItemNotFound,
                        format!("{app} has no item {} in {place}.", quoted(&part, 60)),
                    )
                    .with_details(details),
                )
            }
            Miss::Disabled(trail) => err(
                ErrorCode::MenuItemDisabled,
                format!(
                    "the menu item {} is disabled in {app}.",
                    quoted(&joined(&trail), 120)
                ),
            ),
            Miss::NoSubmenu { trail, next } => err(
                ErrorCode::MenuItemNotFound,
                format!(
                    "the menu item {} in {app} has no submenu, so it holds no item {}.",
                    quoted(&joined(&trail), 120),
                    quoted(&next, 60)
                ),
            ),
            Miss::NoMenu => err(
                ErrorCode::TreeUnavailable,
                format!("{app} shows no menu bar or context menu through accessibility."),
            ),
        }
    }

    fn context_menu(
        &self,
        ctx: &CallContext,
        r: &str,
        app: Option<&str>,
        path: &[String],
        list: bool,
        ret: Option<fm_proto::tools::ReturnMode>,
    ) -> Res<Done> {
        let res = self.prepare(ctx, r)?;
        let t = res.target.clone();
        // An app given with a ref must be the ref's own: never pick in one
        // app what was asked for in another.
        if let Some(name) = app {
            let same = self
                .resolve_app(name)
                .is_ok_and(|want| want.key == t.app.key);
            if !same {
                return Err(err(
                    ErrorCode::InvalidArgs,
                    format!(
                        "{} is in {}, not {}; leave app out when you pass ref.",
                        res.label(),
                        t.app.name,
                        quoted(name, 60)
                    ),
                ));
            }
        }
        let audit_t = t.audit_el(Some(res.n), &res.fp.role, &res.fp.name);
        let before = self.before(&t, &audit_t)?;
        self.check_blocked(ctx, &res, &before)?;
        let front = self.platform.frontmost_pid();
        let el = res.el.clone();
        let pid = t.app.key.pid;
        let p = path.to_vec();
        let only_list = list || p.is_empty();
        let r = self
            .ax(&t.app.key, &t.app.name, move |b, _| -> Followed<B::El> {
                b.perform(&el, action::AXShowMenu)?;
                let app = b.app_element(pid);
                let mut menu = None;
                for parent in [&el, &app] {
                    if let Ok(Some(AxValue::List(kids))) = b.attr(parent, attr::AXChildren) {
                        menu = kids.iter().filter_map(|x| x.as_el()).find(|k| {
                            matches!(b.attr(k, attr::AXRole), Ok(Some(AxValue::Str(ref s))) if s == role::AXMenu)
                        }).cloned();
                    }
                    if menu.is_some() {
                        break;
                    }
                }
                let Some(menu) = menu else { return Ok(Err(Miss::NoMenu)) };
                let out = follow(b, &menu, &p, !only_list, only_list);
                // Listing, a miss or an AX error leaves the menu open; a
                // pressed item closes it.
                if only_list || !matches!(out, Ok(Ok(_))) {
                    let _ = b.perform(&menu, action::AXCancel);
                }
                out
            })?
            .map_err(|e| Fail::from(ax_error(e, &t.app.name)).with_target(Some(audit_t.clone())))?;
        let (trail, level) =
            r.map_err(|m| self.miss(&t.app.name, m).with_target(Some(audit_t.clone())))?;
        if only_list {
            let mut lines = vec![format!(
                "Context menu of {} in {}{}:",
                res.label(),
                t.where_(),
                if trail.is_empty() {
                    String::new()
                } else {
                    format!(", submenu {}", quoted(&joined(&trail), 80))
                }
            )];
            lines.extend(list_lines(&level));
            lines.push(
                localize("The menu was closed again; pick an item with mac_menu, ref and path.")
                    .into(),
            );
            return Ok(Done {
                text: lines.join("\n"),
                audit: AuditFacts {
                    target: Some(audit_t),
                    route: Some("ax-show-menu".into()),
                    ..AuditFacts::default()
                },
            });
        }
        let done = format!(
            "Picked {} from the context menu of {} in {} by AX press",
            quoted(&joined(&trail), 120),
            res.label(),
            t.where_()
        );
        self.finish_menu(
            ctx,
            &t.app,
            Some(&t),
            before,
            front,
            done,
            audit_t,
            ret,
            None,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_split_on_either_separator() {
        assert_eq!(
            parse_path(&MenuPath::One("File > Export as PDF\u{2026}".into())),
            vec!["File", "Export as PDF\u{2026}"]
        );
        assert_eq!(
            parse_path(&MenuPath::One("Format/Font/Bold".into())),
            vec!["Format", "Font", "Bold"]
        );
        assert_eq!(
            parse_path(&MenuPath::One("Open/Close > Now".into())),
            vec!["Open/Close", "Now"]
        );
        assert_eq!(
            parse_path(&MenuPath::Many(vec![
                " File ".into(),
                "".into(),
                "Save".into()
            ])),
            vec!["File", "Save"]
        );
    }

    #[test]
    fn shortcuts_read_like_the_menu() {
        assert_eq!(shortcut("s", 0), "Cmd+S");
        assert_eq!(shortcut("S", 1), "Shift+Cmd+S");
        assert_eq!(shortcut("x", 6), "Ctrl+Opt+Cmd+X");
        assert_eq!(shortcut("F", 8), "F");
    }
}
