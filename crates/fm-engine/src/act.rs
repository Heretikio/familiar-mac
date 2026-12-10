//! Acting tools (DESIGN 6.1, 6.2, 8.1): `mac_press` (whose press route
//! `mac_computer` clicks share, `computer.rs`), `mac_set_value` and
//! `mac_type`, all through AX in the background.
//! After each action the target window is read again (polled on the Clock
//! within 1.5 s) and compared, giving `Changes:` and a verdict.
//!
//! Take-over (M3, DESIGN 8.2): a step that would need the real mouse or
//! keyboard returns `needs_takeover`. A step with a take-over route (a press
//! of an element without the action, typing an app ignores) is marked
//! [`Fail::routable`]: while take-over is on its answer ends with the exact
//! retry (`takeover: true`), which goes to `takeover_steps.rs`; while it is
//! off, the message says it is off in settings.

use fm_proto::os::{TOOL_PREFIX, localize};
use std::time::Duration;

use fm_ax_api::names::{action, attr, role, subrole};
use fm_ax_api::{AxBackend, AxErr, AxValue, Clock, Platform};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{AuditFacts, CallContext};
use fm_proto::results::{ActionReport, Verdict};
use fm_proto::text::titles_match;
use fm_proto::tools::{
    PressAction, PressArgs, ReturnMode, ScalarValue, SetMode, SetValueArgs, TypeArgs, TypeMethod,
};

use crate::diff::{Change, Snap, diff, render_change};
use crate::read::{View, fp_of};
use crate::resolve::Resolved;
use crate::roles::{quoted, quoted_exact};
use crate::shape::SNode;
use crate::target::{App, Target};
use crate::walk::{fmt_num, value_text};
use crate::{Done, Engine, Fail, Res, ax_error, err};

/// `needs_takeover`; [`Fail::routable`] marks one a take-over can do.
pub(crate) fn takeover_needed(why: String) -> Fail {
    err(ErrorCode::NeedsTakeover, why)
}

fn role_of<B: AxBackend>(b: &B, el: &B::El) -> Option<String> {
    b.attr(el, attr::AXRole)
        .ok()
        .flatten()
        .and_then(|v| v.as_str().map(String::from))
}

fn parent_of<B: AxBackend>(b: &B, el: &B::El) -> Option<B::El> {
    match b.attr(el, attr::AXParent) {
        Ok(Some(AxValue::El(p))) => Some(p),
        _ => None,
    }
}

/// How a press without a press action selected a row or list item.
pub(crate) struct Selected {
    /// The row is an ancestor of the element pressed (a cell or its text).
    pub enclosing: bool,
    /// The selection reads back as made.
    pub verified: bool,
}

/// The background equivalent of clicking a row or list item: sets AXSelected
/// on the element or its nearest row (up to 3 levels up), or AXSelectedRows
/// (AXSelectedChildren for a list) on its table, outline or list, and reads
/// it back. `ActionUnsupported` when nothing on the way is selectable.
fn select_row<B: AxBackend>(b: &B, el: &B::El) -> Result<Selected, AxErr> {
    let mut cur = el.clone();
    for depth in 0..4 {
        let role = role_of(b, &cur).unwrap_or_default();
        let own = b.settable(&cur, attr::AXSelected).unwrap_or(false);
        if own || role == role::AXRow {
            let enclosing = depth > 0;
            if own {
                b.set_attr(&cur, attr::AXSelected, AxValue::Bool(true))?;
                let verified = matches!(
                    b.attr(&cur, attr::AXSelected),
                    Ok(Some(AxValue::Bool(true)))
                );
                return Ok(Selected {
                    enclosing,
                    verified,
                });
            }
            let Some(container) = parent_of(b, &cur) else {
                break;
            };
            let name = if role_of(b, &container).as_deref() == Some(role::AXList) {
                attr::AXSelectedChildren
            } else {
                attr::AXSelectedRows
            };
            if !b.settable(&container, name).unwrap_or(false) {
                break;
            }
            b.set_attr(
                &container,
                name,
                AxValue::List(vec![AxValue::El(cur.clone())]),
            )?;
            let verified = matches!(
                b.attr(&container, name),
                Ok(Some(AxValue::List(l))) if l.iter().any(|x| x.as_el() == Some(&cur))
            ) || matches!(
                b.attr(&cur, attr::AXSelected),
                Ok(Some(AxValue::Bool(true)))
            );
            return Ok(Selected {
                enclosing,
                verified,
            });
        }
        // Stop at anything that is a control or a container of rows.
        if depth > 0
            && matches!(
                role.as_str(),
                "AXTable" | "AXOutline" | "AXList" | "AXWindow" | "AXSheet" | "AXBrowser"
            )
        {
            break;
        }
        let Some(p) = parent_of(b, &cur) else {
            break;
        };
        cur = p;
    }
    Err(AxErr::ActionUnsupported)
}

/// What a press did when the element had no press action of its own.
pub(crate) enum PressRoute {
    /// An AX action (its name).
    Action(String),
    /// A text entry was focused instead of confirmed.
    Focused,
    /// A row or list item was selected.
    Selected(Selected),
}

/// One element's state for acting on it.
#[derive(Debug, Clone)]
pub(crate) struct ElInfo<E> {
    pub ax_role: String,
    pub subrole: Option<String>,
    pub value: Option<AxValue<E>>,
    pub set_value: bool,
    pub set_sel_text: bool,
    pub set_sel_range: bool,
    pub set_focused: bool,
    /// The text selection (UTF-16 location and length), when it reads.
    pub sel_range: Option<(i64, i64)>,
}

pub(crate) fn el_info<B: AxBackend>(b: &B, el: &B::El) -> Result<ElInfo<B::El>, AxErr> {
    let v = b.attrs(
        el,
        &[
            attr::AXRole,
            attr::AXSubrole,
            attr::AXValue,
            attr::AXSelectedTextRange,
        ],
    )?;
    let get = |i: usize| v.get(i).cloned().flatten();
    let st = |n: &'static str| b.settable(el, n).unwrap_or(false);
    Ok(ElInfo {
        ax_role: get(0)
            .and_then(|x| x.as_str().map(String::from))
            .unwrap_or_default(),
        subrole: get(1).and_then(|x| x.as_str().map(String::from)),
        value: get(2),
        set_value: st(attr::AXValue),
        set_sel_text: st(attr::AXSelectedText),
        set_sel_range: st(attr::AXSelectedTextRange),
        set_focused: st(attr::AXFocused),
        sel_range: match get(3) {
            Some(AxValue::Range(l, n)) => Some((l, n)),
            _ => None,
        },
    })
}

fn verb(a: PressAction) -> (&'static str, &'static str, &'static str) {
    match a {
        PressAction::Press => ("Pressed", action::AXPress, "press"),
        PressAction::Confirm => ("Confirmed", action::AXConfirm, "confirm"),
        PressAction::Cancel => ("Cancelled", action::AXCancel, "cancel"),
        PressAction::Pick => ("Picked", action::AXPick, "pick"),
        PressAction::Open => ("Opened", action::AXOpen, "open"),
        PressAction::ShowMenu => (
            "Opened the context menu of",
            action::AXShowMenu,
            "show menu",
        ),
        PressAction::Increment => ("Incremented", action::AXIncrement, "increment"),
        PressAction::Decrement => ("Decremented", action::AXDecrement, "decrement"),
        PressAction::ScrollTo => (
            "Scrolled to",
            action::AXScrollToVisible,
            "scroll to visible",
        ),
        PressAction::Raise => ("Raised", action::AXRaise, "raise"),
    }
}

/// Parses an on or off value.
fn as_bool(v: &ScalarValue) -> Option<bool> {
    match v {
        ScalarValue::Bool(b) => Some(*b),
        ScalarValue::Number(n) => Some(*n != 0.0),
        ScalarValue::Text(s) => match s.trim().to_lowercase().as_str() {
            "true" | "on" | "yes" | "1" | "checked" | "check" => Some(true),
            "false" | "off" | "no" | "0" | "unchecked" | "uncheck" => Some(false),
            _ => None,
        },
    }
}

fn as_text(v: &ScalarValue) -> String {
    match v {
        ScalarValue::Bool(b) => b.to_string(),
        ScalarValue::Number(n) => fmt_num(*n),
        ScalarValue::Text(s) => s.clone(),
    }
}

/// A test on a read-back value.
type Check<'a, E> = &'a dyn Fn(Option<&AxValue<E>>) -> bool;

/// A test on a read-back text.
type Expect = Box<dyn Fn(&str) -> bool>;

/// The outcome of polling an action's effect.
pub(crate) struct Effect<E> {
    pub changes: Vec<Change<E>>,
    pub read_failed: bool,
    /// A snapshot it compared was partial, so "no change" is not known.
    pub partial: bool,
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    /// Resolves the ref an action targets and checks who owns the element.
    pub(crate) fn prepare(&self, ctx: &CallContext, r: &str) -> Res<Resolved<B::El>> {
        let res = self.resolve_ref(ctx, r)?;
        self.check_owner(&res.target, &res.el)?;
        self.remember(ctx, &res.target);
        Ok(res)
    }

    /// The window snapshot before an action, with a mark on the app's
    /// notifications so that only what comes after it paces the verdict.
    pub(crate) fn before(
        &self,
        t: &Target<B::El>,
        audit: &fm_proto::audit::AuditTarget,
    ) -> Res<Snap<B::El>> {
        let mut s = self
            .snap(t)
            .map_err(|e| Fail::from(e).with_target(Some(audit.clone())))?;
        s.mark = self.mark(&t.app.key);
        Ok(s)
    }

    /// `blocked_by_dialog` when a sheet is open and the element is outside it.
    pub(crate) fn check_blocked(
        &self,
        ctx: &CallContext,
        res: &Resolved<B::El>,
        before: &Snap<B::El>,
    ) -> Res<()> {
        let Some(root) = &before.root else {
            return Ok(());
        };
        let mut sheets: Vec<&SNode<B::El>> = Vec::new();
        root.visit(&mut |n, _| {
            if n.ax_role == role::AXSheet {
                sheets.push(n);
            }
        });
        if sheets.is_empty() || res.el == root.el {
            return Ok(());
        }
        for s in &sheets {
            let mut inside = res.fp.path.starts_with(&s.path) && !s.path.is_empty();
            s.visit(&mut |n, _| inside |= n.el == res.el);
            if inside {
                return Ok(());
            }
        }
        let s = sheets[0];
        let mut parts = vec![format!(
            "{} [{}]",
            s.label(),
            self.label_for(ctx, &res.target, s)
        )];
        let mut buttons: Vec<(bool, &SNode<B::El>)> = Vec::new();
        s.visit(&mut |n, _| {
            if n.default {
                buttons.push((true, n));
            } else if n.cancel || (n.ax_role == role::AXButton && titles_match(&n.name, "Cancel")) {
                buttons.push((false, n));
            }
        });
        for (is_default, n) in buttons {
            parts.push(format!(
                "{} button {} [{}]",
                if is_default { "default" } else { "cancel" },
                quoted(&n.name, 60),
                self.label_for(ctx, &res.target, n)
            ));
        }
        Err(Fail::from(
            ToolError::new(
                ErrorCode::BlockedByDialog,
                format!(
                    "{} is open in {}, and {} is outside it.",
                    s.label(),
                    res.target.where_(),
                    res.label()
                ),
            )
            .with_details(parts.join("; ")),
        )
        .with_target(Some(res.target.audit_el(
            Some(res.n),
            &res.fp.role,
            &res.fp.name,
        ))))
    }

    /// The `m<n>` of a shaped element, allocating one.
    pub(crate) fn label_for(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
        n: &SNode<B::El>,
    ) -> String {
        let mut st = self.lock();
        let ss = st.sessions.entry(ctx.session.clone()).or_default();
        let k = ss
            .refs
            .assign(t.app.key, &t.win.el, &n.el, fp_of(n), None, &mut || {
                self.next_ref.next()
            });
        format!("m{k}")
    }

    /// Polls the target window until it differs from `before` or the
    /// verify window passes. A change is followed by one more poll so
    /// follow-up changes land in the same report.
    pub(crate) fn effect(&self, t: &Target<B::El>, before: &Snap<B::El>) -> Effect<B::El> {
        // Checks are paced by AX notifications when the app sends them (a
        // check once they go quiet), else polled as in M1 (crate::settle).
        let mut settler = self.settler(before.mark.clone());
        let mut partial = before.partial;
        let mut failed = false;
        while let Some(check) = settler.next() {
            failed = match self.snap(t) {
                Ok(s) => {
                    partial |= s.partial;
                    let ch = diff(before, &s);
                    if !ch.is_empty() {
                        // A poll may catch a change half done: read once
                        // more, a poll later (as in M1), or for an observed
                        // app at its next check, which comes once its
                        // notifications go quiet. After a settle the app
                        // has gone quiet already.
                        let again = s.alive
                            && check == crate::settle::Check::Poll
                            && if settler.observed() {
                                settler.next().is_some()
                            } else {
                                self.clock.sleep(self.cfg.poll);
                                true
                            };
                        if again
                            && let Ok(s2) = self.snap(t)
                            && let ch2 = diff(before, &s2)
                            && !ch2.is_empty()
                        {
                            return Effect {
                                changes: ch2,
                                read_failed: false,
                                partial: partial || s2.partial,
                            };
                        }
                        return Effect {
                            changes: ch,
                            read_failed: false,
                            partial,
                        };
                    }
                    false
                }
                Err(_) => true,
            };
        }
        Effect {
            changes: Vec::new(),
            read_failed: failed,
            partial,
        }
    }

    /// Notes for the report: the target app came to the front by itself
    /// (focus is given back, DESIGN 8.1) or the frontmost app changed,
    /// another session here. The audit part when focus was given back.
    pub(crate) fn notes(
        &self,
        ctx: &CallContext,
        app: &App,
        front_before: Option<i32>,
    ) -> (Vec<String>, Option<fm_proto::audit::AuditActivation>) {
        let mut notes = Vec::new();
        let mut activation = None;
        if let Some(back) = self.give_back_if_activated(app, front_before) {
            notes.push(back.note());
            activation = Some(back.audit);
        }
        let after = self.platform.frontmost_pid();
        if activation.is_none() && after != front_before {
            let name = |p: Option<i32>| match p.and_then(|p| self.app_by_pid(p)) {
                Some(a) => a.name,
                None => "no app".to_string(),
            };
            notes.push(format!(
                "Note: the frontmost app changed from {} to {} during the action.",
                name(front_before),
                name(after)
            ));
        }
        let now = self.clock.now();
        let mut st = self.lock();
        let list = st.recent.entry(app.key).or_default();
        list.retain(|(_, t)| now.saturating_duration_since(*t) <= self.cfg.recent_window);
        if let Some((s, t)) = list
            .iter()
            .filter(|(s, _)| *s != ctx.session)
            .max_by_key(|(_, t)| *t)
        {
            notes.push(format!(
                "Note: another agent session ({s}) acted on {} {} ago.",
                app.name,
                fm_proto::results::seconds(Duration::from_secs(
                    now.saturating_duration_since(*t).as_secs()
                ))
            ));
        }
        list.retain(|(s, _)| *s != ctx.session);
        list.push((ctx.session.clone(), now));
        (notes, activation)
    }

    /// Renders an action report.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn report(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
        done: String,
        changes: &[Change<B::El>],
        verdict: Verdict,
        notes: Vec<String>,
        acted: Option<&B::El>,
        ret: ReturnMode,
    ) -> (String, Vec<String>) {
        const MAX: usize = 8;
        let mut lines: Vec<String> = changes
            .iter()
            .take(MAX)
            .map(|c| render_change(c, acted, &mut |n| self.label_for(ctx, t, n)))
            .collect();
        if changes.len() > MAX {
            lines.push(format!("and {} more", changes.len() - MAX));
        }
        let rep = ActionReport {
            done,
            changes: lines.clone(),
            verdict,
            notes,
        };
        let text = match ret {
            ReturnMode::Nothing => {
                let full = rep.render();
                full.lines()
                    .filter(|l| !l.starts_with("Changes: "))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            ReturnMode::Changes => rep.render(),
            ReturnMode::Tree => {
                let mut s = rep.render();
                if let Ok((raw, f)) = self.read_raw(t, None, true) {
                    s.push('\n');
                    s.push_str(&self.render_tree(ctx, t, &raw, f, &View::default(), None));
                }
                s
            }
        };
        (text, lines)
    }

    /// The verdict from an effect.
    pub(crate) fn verdict_of(e: &Effect<B::El>, next: &str) -> Verdict {
        if let Some(c) = e.changes.first() {
            Verdict::Verified {
                evidence: c.evidence(),
            }
        } else if e.read_failed {
            Verdict::Unverifiable {
                why: "the window could not be read again after the action".into(),
            }
        } else if e.partial {
            Verdict::Unverifiable {
                why: localize("the window is too large or slow to read in full, so a change may have gone unseen; check the part that matters with mac_find or mac_read with ref_id").into(),
            }
        } else {
            Verdict::NoChange {
                within: Duration::from_millis(1500),
                next_step: next.into(),
            }
        }
    }

    /// AXEnabled of an element, when it answers.
    fn enabled_now(&self, app: &App, el: &B::El) -> Option<bool> {
        let el = el.clone();
        self.ax(&app.key, &app.name, move |b, _| {
            b.attr(&el, attr::AXEnabled)
        })
        .ok()?
        .ok()?
        .and_then(|v| v.as_bool())
    }

    pub(crate) fn mac_press(&self, ctx: &CallContext, a: &PressArgs) -> Res<Done> {
        self.press_or_takeover(
            ctx,
            &a.element,
            a.action.unwrap_or_default(),
            a.return_mode,
            a.takeover,
        )
    }

    /// The press route of `mac_press`, also taken by `mac_computer` clicks
    /// with a ref or on an element the coordinate hit-tests to (DESIGN 8.1).
    pub(crate) fn press_like(
        &self,
        ctx: &CallContext,
        r: &str,
        act: PressAction,
        ret: Option<ReturnMode>,
    ) -> Res<Done> {
        let res = self.prepare(ctx, r)?;
        let t = res.target.clone();
        let audit_t = t.audit_el(Some(res.n), &res.fp.role, &res.fp.name);
        let mut before = self.before(&t, &audit_t)?;
        if act != PressAction::Raise {
            self.check_blocked(ctx, &res, &before)?;
        }
        let front = self.platform.frontmost_pid();
        // A menu item its app disables while in the background (DECISIONS
        // 25): bring the app forward for this press alone.
        let mut fwd = None;
        if matches!(act, PressAction::Press | PressAction::Pick)
            && matches!(
                res.fp.ax_role.as_str(),
                role::AXMenuItem | role::AXMenuBarItem
            )
            && front != Some(t.app.key.pid)
            && self.enabled_now(&t.app, &res.el) == Some(false)
        {
            let blocked = format!("{} is disabled in {}", res.label(), t.app.name);
            if let Some(f) = self.bring_forward(&t.app, &blocked, &audit_t)? {
                self.until_ready(|| self.enabled_now(&t.app, &res.el) == Some(true));
                // The user gave input meanwhile: no press under their hands.
                if self.user_became_active().is_some() {
                    let fail = self.user_active_fail(&t.app, &audit_t);
                    return Err(crate::activate::with_back(fail, self.give_back(f)));
                }
                // A fresh snapshot: the activation is not the press's change.
                match self.before(&t, &audit_t) {
                    Ok(b) => before = b,
                    Err(e) => return Err(crate::activate::with_back(e, self.give_back(f))),
                }
                fwd = Some(f);
            }
        }
        let (done_verb, wanted, route_word) = verb(act);
        let el = res.el.clone();
        let win = t.win.el.clone();
        let raise = act == PressAction::Raise;
        let pid = t.app.key.pid;
        // Press falls back to the other "use it" actions (DESIGN 8.1 step 1).
        let outcome = self.ax(
            &t.app.key,
            &t.app.name,
            move |b, _| -> Result<(PressRoute, Option<Vec<String>>), AxErr> {
                let target_el = if raise && role_of(b, &el).as_deref() != Some(role::AXWindow) {
                    win
                } else {
                    el.clone()
                };
                let actions = b.action_names(&target_el)?;
                let has = |a: &str| actions.iter().any(|x| x == a);
                let chosen: Option<&'static str> = if wanted == action::AXPress {
                    let role = role_of(b, &target_el).unwrap_or_default();
                    if crate::roles::is_text_entry(&role) && !has(action::AXPress) {
                        // A click on a field focuses it; confirm would act
                        // like Return (submit a form, run a search).
                        if !b.settable(&target_el, attr::AXFocused).unwrap_or(false) {
                            return Err(AxErr::ActionUnsupported);
                        }
                        b.set_attr(&target_el, attr::AXFocused, AxValue::Bool(true))?;
                        return Ok((PressRoute::Focused, None));
                    }
                    // A click on a row or list item selects it; that comes
                    // before the fallbacks that act like Return or a double
                    // click (confirm, open).
                    let direct = [action::AXPress, action::AXPick]
                        .into_iter()
                        .find(|a| has(a));
                    if direct.is_none() {
                        match select_row(b, &target_el) {
                            Ok(s) => return Ok((PressRoute::Selected(s), None)),
                            Err(AxErr::ActionUnsupported) => {}
                            Err(e) => return Err(e),
                        }
                    }
                    direct.or_else(|| {
                        [action::AXConfirm, action::AXOpen]
                            .into_iter()
                            .find(|a| has(a))
                    })
                } else {
                    has(wanted).then_some(wanted)
                };
                let Some(chosen) = chosen else {
                    return Err(AxErr::ActionUnsupported);
                };
                b.perform(&target_el, chosen)?;
                // A context menu shows up under the element or the app.
                let mut menu = None;
                if chosen == action::AXShowMenu {
                    let app = b.app_element(pid);
                    for parent in [&el, &app] {
                        if let Ok(Some(AxValue::List(kids))) = b.attr(parent, attr::AXChildren) {
                            for k in kids.iter().filter_map(|x| x.as_el()) {
                                if b.attr(k, attr::AXRole)
                                    .ok()
                                    .flatten()
                                    .and_then(|v| v.as_str().map(String::from))
                                    .as_deref()
                                    == Some(role::AXMenu)
                                {
                                    let mut items = Vec::new();
                                    if let Ok(Some(AxValue::List(its))) =
                                        b.attr(k, attr::AXChildren)
                                    {
                                        for it in its.iter().filter_map(|x| x.as_el()) {
                                            if let Ok(Some(AxValue::Str(s))) =
                                                b.attr(it, attr::AXTitle)
                                                && !s.is_empty()
                                            {
                                                items.push(s);
                                            }
                                        }
                                    }
                                    menu = Some(items);
                                    break;
                                }
                            }
                        }
                        if menu.is_some() {
                            break;
                        }
                    }
                }
                Ok((PressRoute::Action(chosen.to_string()), menu))
            },
        );
        let outcome = match outcome {
            Ok(o) => o,
            Err(e) => {
                let f = Fail::from(e).with_target(Some(audit_t.clone()));
                return Err(match fwd.take() {
                    Some(fw) => crate::activate::with_back(f, self.give_back(fw)),
                    None => f,
                });
            }
        };
        let route = format!("ax-{}", route_word.replace(' ', "-"));
        let mut audit = AuditFacts {
            target: Some(audit_t.clone()),
            route: Some(route.clone()),
            ..AuditFacts::default()
        };
        let (pressed, menu) = match outcome {
            Ok(x) => x,
            Err(e) => {
                let mut f = if e == AxErr::ActionUnsupported {
                    takeover_needed(format!(
                        "{} in {} offers no accessibility {route_word} action, so it needs a real click.",
                        res.label(),
                        t.where_()
                    ))
                    .routable()
                } else {
                    Fail::from(ax_error(e, &t.app.name))
                };
                *f.audit = audit.clone();
                return Err(match fwd.take() {
                    Some(fw) => crate::activate::with_back(f, self.give_back(fw)),
                    None => f,
                });
            }
        };
        let label = res.label();
        let place = t.where_();
        let mut selected_verified = false;
        let done = match &pressed {
            PressRoute::Action(chosen) if chosen == wanted => {
                format!("{done_verb} {label} in {place} by AX {route_word}")
            }
            PressRoute::Action(chosen) => {
                // A fallback action: say which one ran, under its own verb.
                let (v, note) = match chosen.as_str() {
                    action::AXConfirm => ("Confirmed", " (like pressing Return)"),
                    action::AXPick => ("Picked", ""),
                    action::AXOpen => ("Opened", ""),
                    _ => (done_verb, ""),
                };
                let word = chosen.trim_start_matches("AX").to_lowercase();
                audit.route = Some(format!("ax-{word}"));
                format!("{v} {label} in {place} by AX {word}{note}, its only action")
            }
            PressRoute::Focused => {
                audit.route = Some("ax-focus".into());
                format!(
                    "Focused {label} in {place} by AX focus (a text field has no press; type into it with {TOOL_PREFIX}type, or confirm it with action confirm)"
                )
            }
            PressRoute::Selected(s) => {
                audit.route = Some("ax-select".into());
                selected_verified = s.verified;
                if s.enclosing {
                    format!("Selected the row of {label} in {place} by AX selected")
                } else {
                    format!("Selected {label} in {place} by AX selected")
                }
            }
        };
        let effect = self.effect(&t, &before);
        let mut notes = Vec::new();
        if let Some(n) = &res.note {
            notes.push(n.clone());
        }
        // Focus goes back once the press's effect is seen.
        if let Some(fw) = fwd.take() {
            let back = self.give_back(fw);
            notes.push(back.note());
            audit.activation = Some(back.audit);
        }
        let verdict = match &menu {
            Some(items) => {
                let shown: Vec<String> = items.iter().take(15).map(|s| quoted(s, 40)).collect();
                notes.push(format!(
                    "Context menu items: {}. Pick one with {TOOL_PREFIX}menu {{\"ref\":\"m{}\",\"path\":\"<item>\"}}.",
                    if shown.is_empty() {
                        "(none named)".to_string()
                    } else {
                        shown.join(", ")
                    },
                    res.n
                ));
                Verdict::Verified {
                    evidence: "a context menu opened".into(),
                }
            }
            None if selected_verified => Verdict::Verified {
                evidence: "the row reads selected".into(),
            },
            None => Self::verdict_of(
                &effect,
                &localize(
                    "Call mac_read to check the window before repeating the action; some actions change nothing visible",
                ),
            ),
        };
        // After a give-back the app in front is the one to compare with.
        let front = if audit.activation.is_some() {
            self.platform.frontmost_pid()
        } else {
            front
        };
        let (more, activated) = self.notes(ctx, &t.app, front);
        notes.extend(more);
        if audit.activation.is_none() {
            audit.activation = activated;
        }
        let (text, lines) = self.report(
            ctx,
            &t,
            done,
            &effect.changes,
            verdict.clone(),
            notes,
            Some(&res.el),
            ret.unwrap_or_default(),
        );
        audit.verdict = Some(verdict.code());
        audit.changes = lines;
        Ok(Done { text, audit })
    }

    pub(crate) fn mac_set_value(&self, ctx: &CallContext, a: &SetValueArgs) -> Res<Done> {
        let res = self.prepare(ctx, &a.element)?;
        let t = res.target.clone();
        let audit_t = t.audit_el(Some(res.n), &res.fp.role, &res.fp.name);
        let el = res.el.clone();
        let info = self
            .ax(&t.app.key, &t.app.name, move |b, _| el_info(b, &el))?
            .map_err(|e| Fail::from(ax_error(e, &t.app.name)).with_target(Some(audit_t.clone())))?;
        if info.subrole.as_deref() == Some(subrole::AXSecureTextField) {
            // The password field setting (M4, password.rs): typing only,
            // never reading.
            if self.refusals.password_typing_allowed() {
                return self.set_password(&res, &info, a, audit_t);
            }
            return Err(Fail::new(
                ToolError::new(
                    ErrorCode::RefusedField,
                    format!(
                        "{} is a password field; agents never type or read passwords.",
                        res.label()
                    ),
                ),
                AuditFacts {
                    target: Some(audit_t),
                    route: Some("ax-set-value".into()),
                    password_input: true,
                    ..AuditFacts::default()
                },
            ));
        }
        let before = self.before(&t, &audit_t)?;
        self.check_blocked(ctx, &res, &before)?;
        let front = self.platform.frontmost_pid();
        let mut notes: Vec<String> = res.note.iter().cloned().collect();
        let (done, verdict, route, acted) = if crate::roles::is_toggle(&info.ax_role) {
            self.set_toggle(&res, &info, &a.value)?
        } else if info.ax_role == role::AXPopUpButton || info.ax_role == role::AXMenuButton {
            self.set_popup(&res, &info, &as_text(&a.value))?
        } else if as_bool(&a.value) == Some(true)
            && !info.set_value
            && !crate::roles::is_text_entry(&info.ax_role)
            && let Some(x) = self.set_selected(&res)?
        {
            x
        } else {
            self.refuse_secure_input(&t, &audit_t, "ax-set-value")?;
            self.set_text(ctx, &res, &info, &a.value, a.mode.unwrap_or_default())?
        };
        if a.submit == Some(true) {
            let el = res.el.clone();
            let ok = self
                .ax(&t.app.key, &t.app.name, move |b, _| {
                    let acts = b.action_names(&el).unwrap_or_default();
                    if acts.iter().any(|x| x == action::AXConfirm) {
                        b.perform(&el, action::AXConfirm).is_ok()
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            notes.push(if ok {
                "Submitted with AX confirm.".to_string()
            } else {
                "Not submitted: the element has no confirm action; press the default button instead."
                    .to_string()
            });
        }
        let effect = if acted {
            self.effect(&t, &before)
        } else {
            Effect {
                changes: Vec::new(),
                read_failed: false,
                partial: false,
            }
        };
        let (more, activated) = self.notes(ctx, &t.app, front);
        notes.extend(more);
        let (text, lines) = self.report(
            ctx,
            &t,
            done,
            &effect.changes,
            verdict.clone(),
            notes,
            Some(&res.el),
            a.return_mode.unwrap_or_default(),
        );
        Ok(Done {
            text,
            audit: AuditFacts {
                target: Some(audit_t),
                route: Some(route),
                verdict: Some(verdict.code()),
                changes: lines,
                text_target_checked: true,
                activation: activated,
                ..AuditFacts::default()
            },
        })
    }

    /// Reads an element's value until `ok` holds or the verify window passes.
    fn read_back(
        &self,
        t: &Target<B::El>,
        el: &B::El,
        ok: Check<'_, B::El>,
    ) -> Option<AxValue<B::El>> {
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
            if ok(v.as_ref())
                || self.clock.now().saturating_duration_since(start) >= self.cfg.verify_window
            {
                return v;
            }
            self.clock.sleep(self.cfg.poll);
        }
    }

    fn set_toggle(
        &self,
        res: &Resolved<B::El>,
        info: &ElInfo<B::El>,
        v: &ScalarValue,
    ) -> Res<(String, Verdict, String, bool)> {
        let t = &res.target;
        let Some(want) = as_bool(v) else {
            return Err(err(
                ErrorCode::InvalidArgs,
                format!(
                    "{} takes true or false, not {}.",
                    res.label(),
                    quoted(&as_text(v), 40)
                ),
            ));
        };
        let state = |x: Option<&AxValue<B::El>>| x.and_then(|x| x.as_bool());
        let now = state(info.value.as_ref());
        let word = |b: bool| if b { "checked=true" } else { "checked=false" };
        if now == Some(want) {
            return Ok((
                format!(
                    "{} in {} was already {}; nothing was pressed",
                    res.label(),
                    t.where_(),
                    word(want)
                ),
                Verdict::Verified {
                    evidence: format!("it reads {}", word(want)),
                },
                "ax-press".into(),
                false,
            ));
        }
        if info.ax_role == role::AXRadioButton && !want {
            return Err(err(
                ErrorCode::NotSettable,
                format!(
                    "{} turns off only when another button of its group is chosen; set that one instead.",
                    res.label()
                ),
            ));
        }
        let el = res.el.clone();
        self.ax(&t.app.key, &t.app.name, move |b, _| {
            b.perform(&el, action::AXPress)
        })?
        .map_err(|e| Fail::from(ax_error(e, &t.app.name)))?;
        let after = self.read_back(t, &res.el, &|x| state(x) == Some(want));
        let verdict = match state(after.as_ref()) {
            Some(s) if s == want => verified(format!("it reads {}", word(want))),
            Some(_) => Verdict::NoChange {
                within: Duration::from_millis(1500),
                next_step: localize("Call mac_read to check; the control may need a real click")
                    .into(),
            },
            None => Verdict::Unverifiable {
                why: "the control reports no state after the press".into(),
            },
        };
        Ok((
            format!(
                "Set {} in {} to {} by AX press",
                res.label(),
                t.where_(),
                word(want)
            ),
            verdict,
            "ax-press".into(),
            true,
        ))
    }

    /// `value: true` on a row or list item (or a cell or text in one):
    /// selects it, as mac_press does. `None` when nothing there is selectable.
    fn set_selected(&self, res: &Resolved<B::El>) -> Res<Option<(String, Verdict, String, bool)>> {
        let t = &res.target;
        let el = res.el.clone();
        let r = self.ax(&t.app.key, &t.app.name, move |b, _| select_row(b, &el))?;
        let s = match r {
            Ok(s) => s,
            Err(AxErr::ActionUnsupported) => return Ok(None),
            Err(e) => return Err(Fail::from(ax_error(e, &t.app.name))),
        };
        let what = if s.enclosing {
            format!("the row of {}", res.label())
        } else {
            res.label()
        };
        let verdict = if s.verified {
            Verdict::Verified {
                evidence: "the row reads selected".into(),
            }
        } else {
            Verdict::Unverifiable {
                why: "the row does not report whether it is selected".into(),
            }
        };
        Ok(Some((
            format!("Selected {what} in {} by AX selected", t.where_()),
            verdict,
            "ax-select".into(),
            true,
        )))
    }

    fn set_popup(
        &self,
        res: &Resolved<B::El>,
        info: &ElInfo<B::El>,
        want: &str,
    ) -> Res<(String, Verdict, String, bool)> {
        let t = &res.target;
        let cur = value_text(info.value.as_ref()).unwrap_or_default();
        if titles_match(&cur, want) {
            return Ok((
                format!(
                    "{} in {} already shows {}; nothing was picked",
                    res.label(),
                    t.where_(),
                    quoted(&cur, 60)
                ),
                Verdict::Verified {
                    evidence: format!("it reads {}", quoted(&cur, 60)),
                },
                "ax-pick".into(),
                false,
            ));
        }
        let el = res.el.clone();
        let wanted = want.to_string();
        let poll = self.cfg.poll;
        let clock = self.clock.clone();
        // Open, find the item by visible text, pick it (one job: the menu
        // must not be left open between jobs).
        let picked = self.ax(&t.app.key, &t.app.name, move |b, _| {
            let r = pick_in_popup(b, &el, &wanted, &*clock, poll);
            if r.is_err() {
                // An AX error after the press: close whatever opened.
                let closed =
                    popup_menu(b, &el).is_some_and(|m| b.perform(&m, action::AXCancel).is_ok());
                if !closed {
                    let _ = b.perform(&el, action::AXCancel);
                }
            }
            r
        })?;
        let title = match picked {
            Ok(Ok(title)) => title,
            Ok(Err((code, why))) => {
                return Err(err(
                    code,
                    format!("could not pick in {}: {why}.", res.label()),
                ));
            }
            Err(e) => return Err(Fail::from(ax_error(e, &t.app.name))),
        };
        let after = self.read_back(t, &res.el, &|x| {
            value_text(x).is_some_and(|v| titles_match(&v, &title))
        });
        let verdict = match value_text(after.as_ref()) {
            Some(v) if titles_match(&v, &title) => verified(format!("it reads {}", quoted(&v, 60))),
            Some(v) => Verdict::Unverifiable {
                why: format!("it still reads {} after the pick", quoted(&v, 60)),
            },
            None => Verdict::Unverifiable {
                why: "the pop-up reports no value after the pick".into(),
            },
        };
        Ok((
            format!(
                "Picked {} in {} in {} by AX press",
                quoted(&title, 60),
                res.label(),
                t.where_()
            ),
            verdict,
            "ax-pick".into(),
            true,
        ))
    }

    fn set_text(
        &self,
        ctx: &CallContext,
        res: &Resolved<B::El>,
        info: &ElInfo<B::El>,
        v: &ScalarValue,
        mode: SetMode,
    ) -> Res<(String, Verdict, String, bool)> {
        let t = &res.target;
        let text = as_text(v);
        let old = value_text(info.value.as_ref()).unwrap_or_default();
        let numeric = matches!(info.value, Some(AxValue::Int(_)) | Some(AxValue::Float(_)))
            && matches!(v, ScalarValue::Number(_));
        enum Plan {
            Value(String),
            Number(f64),
            Insert(String),
            Append(i64, String),
        }
        let plan = match mode {
            SetMode::Replace if numeric && info.set_value => match v {
                ScalarValue::Number(n) => Plan::Number(*n),
                _ => Plan::Value(text.clone()),
            },
            SetMode::Replace if info.set_value => Plan::Value(text.clone()),
            SetMode::Replace if info.set_sel_text && info.set_sel_range => {
                Plan::Append(-1, text.clone())
            }
            SetMode::Insert if info.set_sel_text => Plan::Insert(text.clone()),
            SetMode::Append if info.set_sel_text && info.set_sel_range => {
                Plan::Append(utf16_len(&old), text.clone())
            }
            SetMode::Append if info.set_value => Plan::Value(format!("{old}{text}")),
            _ if !crate::roles::is_text_entry(&info.ax_role) => {
                return Err(err(
                    ErrorCode::NotSettable,
                    format!(
                        "{} in {} takes no text or value through accessibility; to select a row or list item, use {TOOL_PREFIX}press on it.",
                        res.label(),
                        t.where_()
                    ),
                ));
            }
            // A text field that takes no text through accessibility: keys.
            _ => {
                return self.set_by_keys(
                    ctx,
                    res,
                    info,
                    v,
                    mode,
                    None,
                    "it takes no text through accessibility",
                );
            }
        };
        let (route, expect): (&str, Expect) = match &plan {
            Plan::Value(s) => {
                let s = s.clone();
                ("ax-set-value", Box::new(move |v: &str| v == s))
            }
            Plan::Number(n) => {
                let n = *n;
                (
                    "ax-set-value",
                    Box::new(move |v: &str| v.parse::<f64>().is_ok_and(|x| (x - n).abs() < 1e-6)),
                )
            }
            // Replace through the selection: exactly the new text.
            Plan::Append(-1, s) => {
                let s = s.clone();
                ("ax-selected-text", Box::new(move |v: &str| v == s))
            }
            // Append at the end of a known value: exactly old plus the text.
            Plan::Append(_, s) => {
                let whole = format!("{old}{s}");
                ("ax-selected-text", Box::new(move |v: &str| v == whole))
            }
            // Insert at the selection: with the selection and value known,
            // exactly the old text with the selection replaced; else the
            // value changed and holds one more copy of the text than before
            // (a field that already held the text proves nothing alone).
            Plan::Insert(s) => {
                let whole = info
                    .sel_range
                    .filter(|_| info.value.is_some())
                    .and_then(|(l, n)| splice_utf16(&old, l, n, s));
                let (s, before) = (s.clone(), info.value.as_ref().map(|_| old.clone()));
                (
                    "ax-selected-text",
                    Box::new(move |v: &str| match &whole {
                        Some(w) => v == w,
                        None => inserted(before.as_deref(), v, &s),
                    }),
                )
            }
        };
        let el = res.el.clone();
        // AX text ranges count UTF-16 units, as NSString does.
        let old_len = utf16_len(&old);
        let r = self.ax(&t.app.key, &t.app.name, move |b, _| -> Result<(), AxErr> {
            match plan {
                Plan::Value(s) => b.set_attr(&el, attr::AXValue, AxValue::Str(s)),
                Plan::Number(n) => b.set_attr(&el, attr::AXValue, AxValue::Float(n)),
                Plan::Insert(s) => b.set_attr(&el, attr::AXSelectedText, AxValue::Str(s)),
                Plan::Append(at, s) => {
                    let range = if at < 0 {
                        AxValue::Range(0, old_len)
                    } else {
                        AxValue::Range(at, 0)
                    };
                    b.set_attr(&el, attr::AXSelectedTextRange, range)?;
                    b.set_attr(&el, attr::AXSelectedText, AxValue::Str(s))
                }
            }
        })?;
        match r {
            Ok(()) => {}
            Err(AxErr::AttributeUnsupported) => {
                return self.set_by_keys(
                    ctx,
                    res,
                    info,
                    v,
                    mode,
                    None,
                    "it refused the text through accessibility",
                );
            }
            Err(e) => return Err(Fail::from(ax_error(e, &t.app.name))),
        }
        let after = self.read_back(t, &res.el, &|x| value_text(x).is_some_and(|v| expect(&v)));
        let how = if route == "ax-set-value" {
            "AX value"
        } else {
            "AX selected text"
        };
        let verdict = match value_text(after.as_ref()) {
            Some(v) if expect(&v) => verified(format!("the field reads back {}", quoted(&v, 60))),
            // The write did not land and changed nothing: key events to the
            // app alone (DESIGN 6.2). Only then, so text is never typed twice
            // and a value the app reformatted is not typed over.
            Some(now) if now == old => {
                return self.set_by_keys(
                    ctx,
                    res,
                    info,
                    v,
                    mode,
                    Some((route, how)),
                    "the field ignored the accessibility write",
                );
            }
            Some(v) => Verdict::Unverifiable {
                why: format!(
                    "the field reads {} after the write, not the expected text; the app may have reformatted or changed it. Check with {TOOL_PREFIX}read",
                    quoted(&v, 60)
                ),
            },
            None => Verdict::Unverifiable {
                why: localize("the field reports no value, so the text cannot be read back. Check with mac_read or mac_get_text").into(),
            },
        };
        Ok((
            Self::set_done(res, mode, &text, how),
            verdict,
            route.into(),
            true,
        ))
    }

    /// The done line of a text set.
    fn set_done(res: &Resolved<B::El>, mode: SetMode, text: &str, how: &str) -> String {
        let t = &res.target;
        let what = quoted_exact(text, 60);
        match mode {
            SetMode::Replace => format!("Set {} in {} to {what} by {how}", res.label(), t.where_()),
            SetMode::Insert => format!(
                "Inserted {what} into {} in {} by {how}",
                res.label(),
                t.where_()
            ),
            SetMode::Append => format!(
                "Appended {what} to {} in {} by {how}",
                res.label(),
                t.where_()
            ),
        }
    }

    /// The key fallback of `mac_set_value` (DESIGN 6.2), for a text field
    /// that ignored (`wrote`: the write's route and wording) or could not
    /// take an accessibility write (`why`). The selection is put where the
    /// mode needs it (all for replace, the end for append, the saved caret
    /// for insert) and confirmed before any text goes. Text with a newline
    /// or tab is never sent this way: those would be real Return and Tab
    /// keys the agent did not ask for.
    #[allow(clippy::too_many_arguments)]
    fn set_by_keys(
        &self,
        ctx: &CallContext,
        res: &Resolved<B::El>,
        info: &ElInfo<B::El>,
        v: &ScalarValue,
        mode: SetMode,
        wrote: Option<(&str, &str)>,
        why: &str,
    ) -> Res<(String, Verdict, String, bool)> {
        use crate::keys::{KeyTyped, Sel};
        let t = &res.target;
        let text = as_text(v);
        let old = value_text(info.value.as_ref()).unwrap_or_default();
        let label = res.label();
        let takeover = |msg: String| {
            let mut f = takeover_needed(msg);
            f.audit.target = Some(t.audit_el(Some(res.n), &res.fp.role, &res.fp.name));
            f.audit.route = Some(crate::keys::KEY_ROUTE.into());
            f
        };
        // No text was typed: the write's own verdict stands, saying why; with
        // no write the field needs real typing.
        let not_typed = |extra: &str, tail: &str| -> Res<(String, Verdict, String, bool)> {
            match wrote {
                Some((route, how)) => Ok((
                    Self::set_done(res, mode, &text, how),
                    Verdict::Unverifiable {
                        why: format!(
                            "the field still reads {}, so it may ignore accessibility writes, and {extra}.{tail} Check with {TOOL_PREFIX}read",
                            quoted(&old, 60)
                        ),
                    },
                    route.into(),
                    true,
                )),
                None => Err(takeover(format!(
                    "{label} in {}: {why}, and {extra}, so it needs real typing.{tail}",
                    t.where_()
                ))),
            }
        };
        if crate::keys::has_controls(&text) {
            return not_typed(crate::keys::CONTROLS_NOT_SENT, &self.controls_how());
        }
        let len = utf16_len(&old);
        let (sel, expect): (Sel, Expect) = match mode {
            SetMode::Replace => {
                let (s, n) = (
                    text.clone(),
                    match v {
                        ScalarValue::Number(n) => Some(*n),
                        _ => None,
                    },
                );
                (
                    Sel::Range {
                        loc: 0,
                        len,
                        keys: crate::keys::select_all(),
                    },
                    Box::new(move |x: &str| {
                        x == s
                            || n.is_some_and(|n| {
                                x.parse::<f64>().is_ok_and(|y| (y - n).abs() < 1e-6)
                            })
                    }),
                )
            }
            SetMode::Append => {
                let whole = format!("{old}{text}");
                (
                    Sel::Range {
                        loc: len,
                        len: 0,
                        keys: crate::keys::to_end(),
                    },
                    Box::new(move |x: &str| x == whole),
                )
            }
            SetMode::Insert => match info
                .sel_range
                .filter(|_| info.value.is_some())
                .and_then(|(l, n)| splice_utf16(&old, l, n, &text).map(|w| (l, n, w)))
            {
                // Giving the field focus may select all its text: the caret
                // saved before goes back through accessibility first.
                Some((loc, n, whole)) => (
                    Sel::Range {
                        loc,
                        len: n,
                        keys: Vec::new(),
                    },
                    Box::new(move |x: &str| x == whole),
                ),
                None if self.has_focus(t, &res.el) => {
                    let (s, before) = (text.clone(), info.value.as_ref().map(|_| old.clone()));
                    (
                        Sel::AsIs,
                        Box::new(move |x: &str| inserted(before.as_deref(), x, &s)),
                    )
                }
                None => {
                    return not_typed(
                        "key events were not tried because its caret position cannot be read and giving it focus may select all of its text, so the typed text could replace it",
                        "",
                    );
                }
            },
        };
        let how = format!("key events ({why})");
        let verdict = match self.type_keys(ctx, t, &res.el, sel, &text, &*expect)? {
            KeyTyped::Landed(v) => verified(format!("the field reads back {}", quoted(&v, 60))),
            KeyTyped::Unchanged => {
                return Err(takeover(match wrote {
                    Some(_) => format!(
                        "{label} in {} ignored both the accessibility write and key events sent to {}, so it needs real typing.",
                        t.where_(),
                        t.app.name
                    ),
                    None => format!(
                        "{label} in {}: {why}, and it ignored key events sent to {}, so it needs real typing.",
                        t.where_(),
                        t.app.name
                    ),
                }));
            }
            KeyTyped::Other(v) => Verdict::Unverifiable {
                why: format!(
                    "after key events the field reads {}; check with {TOOL_PREFIX}read",
                    quoted(&v, 60)
                ),
            },
            KeyTyped::NoValue => Verdict::Unverifiable {
                why: localize("the field reports no value after key events, so the text cannot be read back. Check with mac_read or mac_get_text").into(),
            },
            KeyTyped::NotFocused => {
                return not_typed("it cannot take keyboard focus for key events", "");
            }
            KeyTyped::NotSelected => {
                let place = match mode {
                    SetMode::Replace => "its text could not be selected to be replaced",
                    SetMode::Append => "the caret could not be put at the end of its text",
                    SetMode::Insert => "the caret could not be put back where it was",
                };
                return not_typed(
                    &format!("{place} before key events, so no text was typed"),
                    "",
                );
            }
            KeyTyped::PostFailed(e) => {
                return not_typed(&format!("key events could not be sent ({e})"), "");
            }
        };
        Ok((
            Self::set_done(res, mode, &text, &how),
            verdict,
            crate::keys::KEY_ROUTE.into(),
            true,
        ))
    }

    pub(crate) fn mac_type_background(&self, ctx: &CallContext, a: &TypeArgs) -> Res<Done> {
        let method = a.method.unwrap_or_default();
        let (t, el, n, fp, note) = match &a.element {
            Some(r) => {
                let res = self.prepare(ctx, r)?;
                (
                    res.target.clone(),
                    res.el.clone(),
                    Some(res.n),
                    res.fp.clone(),
                    res.note.clone(),
                )
            }
            None => {
                let t = self.target_window(ctx, None, None)?;
                let Some(f) = self.focused_element(ctx, &t)? else {
                    return Err(err(
                        ErrorCode::NotSettable,
                        format!(
                            "nothing has keyboard focus in {}; pass ref to type into an element.",
                            t.app.name
                        ),
                    )
                    .with_target(Some(t.audit())));
                };
                (t, f.el, Some(f.n), f.fp, None)
            }
        };
        let label = format!("{} [m{}]", fp.label(), n.unwrap_or(0));
        let audit_t = t.audit_el(n, &fp.role, &fp.name);
        let first_route = if method == TypeMethod::Keys {
            crate::keys::KEY_ROUTE
        } else {
            "ax-selected-text"
        };
        if fp.subrole.as_deref() == Some(subrole::AXSecureTextField) {
            return Err(Fail::new(
                ToolError::new(
                    ErrorCode::RefusedField,
                    format!("{label} is a password field; agents never type or read passwords."),
                ),
                AuditFacts {
                    target: Some(audit_t),
                    route: Some(first_route.into()),
                    password_input: true,
                    ..AuditFacts::default()
                },
            ));
        }
        self.refuse_secure_input(&t, &audit_t, first_route)?;
        let before = self.before(&t, &audit_t)?;
        let front = self.platform.frontmost_pid();
        // The selection before any focusing: giving a field focus may select
        // all of its text, so it is put back before typing.
        let pre_sel = {
            let e = el.clone();
            self.ax(&t.app.key, &t.app.name, move |b, _| {
                match b.attr(&e, attr::AXSelectedTextRange) {
                    Ok(Some(AxValue::Range(l, n))) => Some((l, n)),
                    _ => None,
                }
            })
            .ok()
            .flatten()
        };
        let fail = |mut f: Fail, route: &str| {
            f.audit.target = Some(audit_t.clone());
            f.audit.route = Some(route.into());
            f
        };
        // Insert through AXSelectedText (not for method keys). `Some(old)`
        // with the value before the write when the text was written, plus
        // the verdict of its read-back.
        let mut inserted_with: Option<(Option<String>, Verdict)> = None;
        let mut why_keys = "";
        if method != TypeMethod::Keys {
            let e2 = el.clone();
            let focus = a.element.is_some();
            let text = a.text.clone();
            let r = self.ax(
                &t.app.key,
                &t.app.name,
                move |b, _| -> Result<Option<Option<String>>, AxErr> {
                    let info = el_info(b, &e2)?;
                    if focus && info.set_focused {
                        let _ = b.set_attr(&e2, attr::AXFocused, AxValue::Bool(true));
                        // Focusing may have selected all the text.
                        if let Some((l, n)) = pre_sel
                            && info.set_sel_range
                            && !matches!(
                                b.attr(&e2, attr::AXSelectedTextRange),
                                Ok(Some(AxValue::Range(l2, n2))) if (l2, n2) == (l, n)
                            )
                        {
                            let _ =
                                b.set_attr(&e2, attr::AXSelectedTextRange, AxValue::Range(l, n));
                        }
                    }
                    if !info.set_sel_text {
                        return Ok(None);
                    }
                    let old = value_text(info.value.as_ref());
                    b.set_attr(&e2, attr::AXSelectedText, AxValue::Str(text))?;
                    Ok(Some(old))
                },
            )?;
            match r {
                Ok(Some(old)) => {
                    let typed = a.text.clone();
                    let ok = |v: &str| inserted(old.as_deref(), v, &typed);
                    let after = self.read_back(&t, &el, &|x| value_text(x).is_some_and(|v| ok(&v)));
                    let after = value_text(after.as_ref());
                    let unchanged = after.is_some() && after == old;
                    let verdict = match after {
                        Some(v) if ok(&v) => verified("the text is in the field".into()),
                        Some(v) if old.as_deref() == Some(v.as_str()) => Verdict::Unverifiable {
                            why: localize("the field reads the same as before the insert, so it may ignore accessibility writes; check with mac_read")
                                .into(),
                        },
                        Some(_) => Verdict::Unverifiable {
                            why: localize("the field does not show the text after the insert; check with mac_read")
                                .into(),
                        },
                        None => Verdict::Unverifiable {
                            why: "the field reports no value, so the text cannot be read back".into(),
                        },
                    };
                    // auto: an insert that changed nothing is retried as keys
                    // (one that changed something is not: no text twice).
                    if method == TypeMethod::Auto && unchanged {
                        why_keys = " (the accessibility insert did not land)";
                    }
                    inserted_with = Some((old, verdict));
                }
                Ok(None) | Err(AxErr::AttributeUnsupported) => {
                    if method == TypeMethod::Insert {
                        return Err(fail(
                            takeover_needed(format!(
                                "{label} in {} does not take inserted text, so it needs real typing.",
                                t.where_()
                            )),
                            first_route,
                        ));
                    }
                    why_keys = " (it takes no inserted text)";
                }
                Err(e) => {
                    return Err(Fail::from(ax_error(e, &t.app.name)).with_target(Some(audit_t)));
                }
            }
        }
        let use_keys = method == TypeMethod::Keys || !why_keys.is_empty();
        // When keys could not be sent, an insert that was made stands.
        let earlier = |inserted_with: Option<(Option<String>, Verdict)>, extra: String| {
            inserted_with.map(|(_, v)| {
                let v = match v {
                    Verdict::Unverifiable { why } => Verdict::Unverifiable {
                        why: format!("{why}; {extra}"),
                    },
                    v => v,
                };
                (v, "ax-selected-text", "AX selected text".to_string())
            })
        };
        let (verdict, route, how) = if use_keys
            && method != TypeMethod::Keys
            && crate::keys::has_controls(&a.text)
        {
            // auto never turns a newline or tab into a real key on its own.
            let extra = format!(
                "{}.{}",
                crate::keys::CONTROLS_NOT_SENT,
                self.controls_how().trim_end_matches('.')
            );
            match earlier(inserted_with, extra) {
                Some(x) => x,
                None => {
                    return Err(fail(
                        takeover_needed(format!(
                            "{label} in {} takes no inserted text, and {}, so it needs real typing.{}",
                            t.where_(),
                            crate::keys::CONTROLS_NOT_SENT,
                            self.controls_how()
                        )),
                        crate::keys::KEY_ROUTE,
                    ));
                }
            }
        } else if use_keys {
            // A Return key types a newline where it types anything.
            let typed = a.text.replace("\r\n", "\n").replace('\r', "\n");
            let e = el.clone();
            let old = self
                .ax(&t.app.key, &t.app.name, move |b, _| {
                    b.attr(&e, attr::AXValue)
                })?
                .ok()
                .flatten();
            let old = value_text(old.as_ref());
            // With the caret known, exactly the old text with the selection
            // replaced; else one more copy of the text than before.
            let whole = match (&old, pre_sel) {
                (Some(o), Some((l, n))) => splice_utf16(o, l, n, &typed),
                _ => None,
            };
            let sel = match pre_sel {
                Some((loc, len)) => crate::keys::Sel::Range {
                    loc,
                    len,
                    keys: Vec::new(),
                },
                None => crate::keys::Sel::AsIs,
            };
            let ok = move |v: &str| match &whole {
                Some(w) => v == w,
                None => inserted(old.as_deref(), v, &typed),
            };
            let keys = self.type_keys(ctx, &t, &el, sel, &a.text, &ok)?;
            let how = format!("key events{why_keys}");
            let route = crate::keys::KEY_ROUTE;
            use crate::keys::KeyTyped;
            match keys {
                KeyTyped::Landed(_) => (verified("the text is in the field".into()), route, how),
                KeyTyped::Other(_) => (
                    Verdict::Unverifiable {
                        why:
                            localize("the field does not show the text after key events; check with mac_read")
                                .into(),
                    },
                    route,
                    how,
                ),
                KeyTyped::NoValue => (
                    Verdict::Unverifiable {
                        why: "the field reports no value, so the text cannot be read back".into(),
                    },
                    route,
                    how,
                ),
                KeyTyped::Unchanged => {
                    return Err(fail(
                        takeover_needed(format!(
                            "{label} in {} ignored key events sent to {}, so it needs real typing.",
                            t.where_(),
                            t.app.name
                        ))
                        .routable(),
                        route,
                    ));
                }
                KeyTyped::NotFocused => {
                    match earlier(
                        inserted_with,
                        "it cannot take keyboard focus for key events".into(),
                    ) {
                        Some(x) => x,
                        None => {
                            return Err(fail(
                                takeover_needed(format!(
                                    "{label} in {} takes no inserted text and cannot take keyboard focus through accessibility, so it needs real typing.",
                                    t.where_()
                                )),
                                route,
                            ));
                        }
                    }
                }
                KeyTyped::NotSelected => {
                    match earlier(
                        inserted_with,
                        "the caret could not be put back where it was for key events".into(),
                    ) {
                        Some(x) => x,
                        None => {
                            return Err(fail(
                                takeover_needed(format!(
                                    "the caret in {label} in {} could not be put back where it was after focusing it, so no text was typed by key events and it needs real typing.",
                                    t.where_()
                                )),
                                route,
                            ));
                        }
                    }
                }
                KeyTyped::PostFailed(e) => {
                    match earlier(inserted_with, format!("key events could not be sent ({e})")) {
                        Some(x) => x,
                        None => {
                            return Err(fail(
                                takeover_needed(format!(
                                    "key events could not be sent to {} for {label}: {e}.",
                                    t.app.name
                                ))
                                .routable(),
                                route,
                            ));
                        }
                    }
                }
            }
        } else {
            let (_, v) = inserted_with.expect("insert ran when keys were not used");
            (v, "ax-selected-text", "AX selected text".to_string())
        };
        let effect = self.effect(&t, &before);
        let mut notes: Vec<String> = note.into_iter().collect();
        let (more, activated) = self.notes(ctx, &t.app, front);
        notes.extend(more);
        let done = format!(
            "Typed {} into {label} in {} by {how}",
            quoted_exact(&a.text, 60),
            t.where_()
        );
        let (text, lines) = self.report(
            ctx,
            &t,
            done,
            &effect.changes,
            verdict.clone(),
            notes,
            Some(&el),
            a.return_mode.unwrap_or_default(),
        );
        Ok(Done {
            text,
            audit: AuditFacts {
                target: Some(audit_t),
                route: Some(route.into()),
                verdict: Some(verdict.code()),
                changes: lines,
                text_target_checked: true,
                activation: activated,
                ..AuditFacts::default()
            },
        })
    }
}

/// The open menu of a pop-up button, if any.
fn popup_menu<B: AxBackend>(b: &B, el: &B::El) -> Option<B::El> {
    let Ok(Some(AxValue::List(kids))) = b.attr(el, attr::AXChildren) else {
        return None;
    };
    kids.iter()
        .filter_map(|x| x.as_el())
        .filter(|k| matches!(b.attr(k, attr::AXRole), Ok(Some(AxValue::Str(ref r))) if r == role::AXMenu))
        .last()
        .cloned()
}

/// What picking in a pop-up gives: the item's title, or why it could not
/// be picked (the menu is closed again in that case).
type Picked = Result<Result<String, (ErrorCode, String)>, AxErr>;

/// Opens the pop-up `el`, finds the item `wanted` by visible text and picks
/// it, all in one job. An AX error returns early with the menu possibly
/// open; the caller closes it.
fn pick_in_popup<B: AxBackend, C: Clock + ?Sized>(
    b: &B,
    el: &B::El,
    wanted: &str,
    clock: &C,
    poll: Duration,
) -> Picked {
    b.perform(el, action::AXPress)?;
    let mut menu = None;
    for _ in 0..8 {
        menu = popup_menu(b, el);
        if menu.is_some() {
            break;
        }
        clock.sleep(poll / 2);
    }
    let Some(menu) = menu else {
        return Ok(Err((
            ErrorCode::NotSettable,
            "its menu did not open".into(),
        )));
    };
    let items: Vec<B::El> = match b.attr(&menu, attr::AXChildren) {
        Ok(Some(AxValue::List(l))) => l.iter().filter_map(|x| x.as_el().cloned()).collect(),
        _ => Vec::new(),
    };
    let mut names = Vec::new();
    for it in &items {
        let v = b.attrs(it, &[attr::AXTitle, attr::AXEnabled])?;
        let title = v
            .first()
            .cloned()
            .flatten()
            .and_then(|x| x.as_str().map(String::from))
            .unwrap_or_default();
        let enabled = v
            .get(1)
            .cloned()
            .flatten()
            .and_then(|x| x.as_bool())
            .unwrap_or(true);
        if titles_match(&title, wanted) {
            if !enabled {
                let _ = b.perform(&menu, action::AXCancel);
                return Ok(Err((
                    ErrorCode::MenuItemDisabled,
                    format!("the item {} is disabled", quoted(&title, 60)),
                )));
            }
            let acts = b.action_names(it).unwrap_or_default();
            let a = if acts.iter().any(|x| x == action::AXPress) {
                action::AXPress
            } else {
                action::AXPick
            };
            b.perform(it, a)?;
            return Ok(Ok(title));
        }
        if !title.is_empty() {
            names.push(title);
        }
    }
    if b.perform(&menu, action::AXCancel).is_err() {
        let _ = b.perform(el, action::AXCancel);
    }
    Ok(Err((
        ErrorCode::InvalidArgs,
        format!(
            "it has no item {}; items: {}",
            quoted(wanted, 60),
            names
                .iter()
                .map(|n| quoted(n, 40))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    )))
}

/// The length of `s` in UTF-16 units, the unit of AX text ranges.
pub(crate) fn utf16_len(s: &str) -> i64 {
    s.encode_utf16().count() as i64
}

/// `old` with the UTF-16 range `loc`, `len` replaced by `text`, when the
/// range lies inside it on character boundaries.
pub(crate) fn splice_utf16(old: &str, loc: i64, len: i64, text: &str) -> Option<String> {
    let u: Vec<u16> = old.encode_utf16().collect();
    let a = usize::try_from(loc).ok()?;
    let b = a.checked_add(usize::try_from(len).ok()?)?;
    if b > u.len() {
        return None;
    }
    let mut out = String::from_utf16(&u[..a]).ok()?;
    out.push_str(text);
    out.push_str(&String::from_utf16(&u[b..]).ok()?);
    Some(out)
}

/// True when `after` shows `text` inserted into the value `before`: the value
/// changed and holds more copies of the text than it did. With no value
/// before, the text being there is the best evidence there is.
pub(crate) fn inserted(before: Option<&str>, after: &str, text: &str) -> bool {
    let copies = |h: &str| {
        if text.is_empty() {
            0
        } else {
            h.matches(text).count()
        }
    };
    match before {
        None => after.contains(text),
        Some(b) => after != b && copies(after) > copies(b),
    }
}

fn verified(evidence: String) -> Verdict {
    Verdict::Verified { evidence }
}
