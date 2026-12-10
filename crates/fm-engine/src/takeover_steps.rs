//! The take-over routes of the acting tools (DESIGN 8.2, M3). Each runs
//! only for a call that carries `takeover: true` (or `mac_open` with
//! `activate: true`), after the background route said `needs_takeover`,
//! and goes through [`Engine::take_over`] (gate, guards, ask, lease,
//! indicator, release, restore):
//!
//! - `mac_press` (and a `mac_computer` click with a ref) on an element with
//!   no accessibility action: a real click at its centre.
//! - `mac_key` whose keys the app ignored in the background: the same keys
//!   on the real keyboard, with real modifier keys.
//! - `mac_type` whose key events the app ignored: the text on the real
//!   keyboard.
//! - `mac_window` focus: the app is activated and the window raised, and
//!   stays in front.
//! - `mac_open` with `activate: true`: opened in the background, then
//!   brought to the front, where it stays.
//!
//! Coordinate actions (`mac_computer` with a coordinate) are in `coord.rs`.
//! `mac_set_value`'s key fallback has no take-over route yet: its
//! `needs_takeover` carries no retry line.

use fm_proto::os::{PRODUCT, TOOL_PREFIX, localize};
use std::time::Duration;

use fm_ax_api::global::{GlobalEvent, key_events_global};
use fm_ax_api::input::{self, Chord, KeyEvent, Modifiers};
use fm_ax_api::mouse::{MouseButton, MouseEvent, MouseKind};
use fm_ax_api::names::{action, attr};
use fm_ax_api::{AxBackend, Clock, Platform};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{AuditFacts, CallContext};
use fm_proto::results::Verdict;
use fm_proto::tools::{KeyArgs, PressAction, ReturnMode, TypeArgs};

use crate::computer::click_events;
use crate::geometry::Point;
use crate::keys::{KeyFocus, is_password, text_events};
use crate::roles::quoted;
use crate::takeover::{before_lease, takeover_audit};
use crate::target::{App, Target};
use crate::walk::value_text;
use crate::{Done, Engine, Fail, Res, err};

/// Pause between repetitions of `mac_key`, on the Clock.
const REPEAT_GAP: Duration = Duration::from_millis(20);

fn fail(code: ErrorCode, msg: String, audit: &AuditFacts) -> Fail {
    Fail::new(ToolError::new(code, msg), audit.clone())
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    /// The window on top at the point must be `app`'s: the real mouse
    /// clicks whatever is on top. A refused app's window there is
    /// `refused_app`; another app's is `needs_foreground`. Nothing is sent
    /// either way.
    pub(crate) fn on_top(&self, app: &App, p: Point, shown: &str, audit: &AuditFacts) -> Res<()> {
        let cg = self.platform.windows();
        let Some(top) = crate::coord::window_at(&cg, p) else {
            return Ok(());
        };
        if top.pid == app.key.pid {
            return Ok(());
        }
        let other = self.app_by_pid(top.pid);
        if let Some(o) = &other
            && let Some(why) = self.app_refusal(o)
        {
            return Err(self.refused(why, audit.target.clone()));
        }
        let name = other
            .map(|o| o.name)
            .unwrap_or_else(|| "another app".into());
        Err(fail(
            ErrorCode::NeedsForeground,
            format!(
                "a window of {name} covers {shown} with {} in front, so the real mouse would click {name}; nothing was sent.",
                app.name
            ),
            audit,
        ))
    }

    /// `mac_press` and a `mac_computer` click with a ref: the background
    /// press first; with `takeover: true` and an element that has no
    /// accessibility action, a real click at its centre.
    pub(crate) fn press_or_takeover(
        &self,
        ctx: &CallContext,
        r: &str,
        act: PressAction,
        ret: Option<ReturnMode>,
        takeover: Option<bool>,
    ) -> Res<Done> {
        match self.press_like(ctx, r, act, ret) {
            Err(f) if takeover == Some(true) && f.takeover_route => {
                self.press_takeover(ctx, r, act, ret)
            }
            r => r,
        }
    }

    fn press_takeover(
        &self,
        ctx: &CallContext,
        r: &str,
        act: PressAction,
        ret: Option<ReturnMode>,
    ) -> Res<Done> {
        let res = self.prepare(ctx, r)?;
        let t = res.target.clone();
        let label = res.label();
        let audit_t = t.audit_el(Some(res.n), &res.fp.role, &res.fp.name);
        let audit = takeover_audit(&audit_t, "takeover-click");
        let el = res.el.clone();
        let frame = self
            .ax(&t.app.key, &t.app.name, move |b, _| {
                b.attrs(&el, &[attr::AXFrame, attr::AXPosition, attr::AXSize])
            })
            .map_err(|e| Fail::new(e, before_lease(&audit)))?
            .ok()
            .and_then(|v| crate::window::frame_of(&v))
            .filter(|f| !f.is_empty());
        let Some(f) = frame else {
            return Err(fail(
                ErrorCode::NeedsTakeover,
                format!(
                    "{label} in {} reports no place on screen, so the real mouse cannot find it.",
                    t.where_()
                ),
                &before_lease(&audit),
            ));
        };
        let p = (f.x + f.w / 2.0, f.y + f.h / 2.0);
        let button = if act == PressAction::ShowMenu {
            MouseButton::Right
        } else {
            MouseButton::Left
        };
        let mut evs = vec![GlobalEvent::Mouse(MouseEvent::at(
            MouseKind::Moved,
            p.0,
            p.1,
        ))];
        evs.extend(
            click_events(p, button, 1, Modifiers::default(), None)
                .into_iter()
                .map(GlobalEvent::Mouse),
        );
        let verb = if button == MouseButton::Right {
            "Right-clicked"
        } else {
            "Clicked"
        };
        let what = format!(
            "{} {label} in {}",
            if button == MouseButton::Right {
                "right-click"
            } else {
                "click"
            },
            t.where_()
        );
        let shown = format!("the centre of {label}");
        let took = self.take_over(ctx, &t.app, &what, &audit, false, |inp| {
            self.on_top(&t.app, p, &shown, &audit)?;
            let before = self.before(&t, &audit_t)?;
            inp.post_all(evs)?;
            Ok(self.effect(&t, &before))
        })?;
        let effect = took.value;
        let verdict = Self::verdict_of(
            &effect,
            &localize("Call mac_read to check the window before pressing again"),
        );
        let done = format!(
            "{verb} {label} in {} with the real mouse (take-over)",
            t.where_()
        );
        let mut notes: Vec<String> = res.note.clone().into_iter().collect();
        notes.extend(took.notes);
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
        Ok(Done {
            text,
            audit: AuditFacts {
                verdict: Some(verdict.code()),
                changes: lines,
                ..audit
            },
        })
    }

    /// `mac_key`: the background keys first; with `takeover: true` and keys
    /// the app did not take in the background, the real keyboard.
    pub(crate) fn mac_key(&self, ctx: &CallContext, a: &KeyArgs) -> Res<Done> {
        match self.mac_key_background(ctx, a) {
            Err(f) if a.takeover == Some(true) && f.takeover_route => self.key_takeover(ctx, a),
            r => r,
        }
    }

    fn key_takeover(&self, ctx: &CallContext, a: &KeyArgs) -> Res<Done> {
        let chords = input::parse_keys(&a.text)
            .map_err(|e| Fail::from(ToolError::new(ErrorCode::InvalidArgs, e)))?;
        let times = a.repeat.unwrap_or(1).clamp(1, 100);
        let (t, el, label, audit_t) = match &a.ref_ {
            Some(r) => {
                let res = self.prepare(ctx, r)?;
                let audit_t = res.target.audit_el(Some(res.n), &res.fp.role, &res.fp.name);
                if is_password(&res.fp) {
                    return Err(self.refuse_password(&res.label(), audit_t));
                }
                (
                    res.target.clone(),
                    Some(res.el.clone()),
                    Some(res.label()),
                    audit_t,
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
                        (t, None, Some(label), audit_t)
                    }
                    None => {
                        let audit_t = t.audit();
                        (t, None, None, audit_t)
                    }
                }
            }
        };
        let mut audit = takeover_audit(&audit_t, "takeover-keys");
        audit.text_target_checked = true;
        let place = match &label {
            Some(l) => format!("{l} in {}", t.where_()),
            None => t.where_(),
        };
        let keys = chords
            .iter()
            .map(Chord::label)
            .collect::<Vec<_>>()
            .join(" ");
        let events: Vec<KeyEvent> = chords.iter().flat_map(input::chord_events).collect();
        let what = format!("press {} in {place}", quoted(&keys, 80));
        let took = self.take_over(ctx, &t.app, &what, &audit, false, |inp| {
            if let Some(el) = &el {
                self.focus_or_fail(&t, el, &place, &audit)?;
            }
            let before = self.before(&t, &audit_t)?;
            // In parts cut after every key that may move focus, with the
            // guards read again before each (as for keys posted by pid).
            let parts = crate::keys::focus_parts(&events);
            for i in 0..times {
                for (j, part) in parts.iter().enumerate() {
                    if i > 0 || j > 0 {
                        self.clock.sleep(if j > 0 || parts.len() > 1 {
                            crate::keys::FOCUS_SETTLE
                        } else {
                            REPEAT_GAP
                        });
                    }
                    self.guard_keys(&t, i > 0 || j > 0, "takeover-keys")?;
                    inp.post_all(key_events_global(part))?;
                }
            }
            Ok(self.effect(&t, &before))
        })?;
        let effect = took.value;
        let verdict = Self::verdict_of(
            &effect,
            &localize("Call mac_read to check the window before sending the keys again"),
        );
        let times_word = if times > 1 {
            format!(" {times} times")
        } else {
            String::new()
        };
        let done = format!(
            "Pressed {}{times_word} in {place} with the real keyboard (take-over)",
            quoted(&keys, 80)
        );
        let (text, lines) = self.report(
            ctx,
            &t,
            done,
            &effect.changes,
            verdict.clone(),
            took.notes,
            el.as_ref(),
            a.return_mode.unwrap_or_default(),
        );
        Ok(Done {
            text,
            audit: AuditFacts {
                verdict: Some(verdict.code()),
                changes: lines,
                ..audit
            },
        })
    }

    /// `mac_type`: the background routes first; with `takeover: true` and
    /// key events the app ignored, the text on the real keyboard.
    pub(crate) fn mac_type(&self, ctx: &CallContext, a: &TypeArgs) -> Res<Done> {
        match self.mac_type_background(ctx, a) {
            Err(f) if a.takeover == Some(true) && f.takeover_route => self.type_takeover(ctx, a),
            r => r,
        }
    }

    fn type_takeover(&self, ctx: &CallContext, a: &TypeArgs) -> Res<Done> {
        let (t, el, n, fp) = match &a.element {
            Some(r) => {
                let res = self.prepare(ctx, r)?;
                (res.target.clone(), res.el.clone(), res.n, res.fp.clone())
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
                (t, f.el, f.n, f.fp)
            }
        };
        let label = format!("{} [m{n}]", fp.label());
        let audit_t = t.audit_el(Some(n), &fp.role, &fp.name);
        if is_password(&fp) {
            return Err(self.refuse_password(&label, audit_t));
        }
        let mut audit = takeover_audit(&audit_t, "takeover-type");
        audit.text_target_checked = true;
        let place = format!("{label} in {}", t.where_());
        let events = text_events(&a.text);
        let what = format!("type {} characters into {place}", a.text.chars().count());
        let took = self.take_over(ctx, &t.app, &what, &audit, false, |inp| {
            self.focus_or_fail(&t, &el, &place, &audit)?;
            let before = self.before(&t, &audit_t)?;
            for (j, part) in crate::keys::focus_parts(&events).iter().enumerate() {
                if j > 0 {
                    self.clock.sleep(crate::keys::FOCUS_SETTLE);
                }
                self.guard_keys(&t, j > 0, "takeover-type")?;
                inp.post_all(key_events_global(part))?;
            }
            Ok(self.effect(&t, &before))
        })?;
        let effect = took.value;
        let e = el.clone();
        let now = self
            .ax(&t.app.key, &t.app.name, move |b, _| {
                b.attr(&e, attr::AXValue)
            })
            .ok()
            .and_then(|r| r.ok())
            .flatten();
        let typed = a.text.replace("\r\n", "\n");
        let verdict = match value_text(now.as_ref()) {
            Some(v) if v.contains(&typed) => Verdict::Verified {
                evidence: format!("the field reads back {}", quoted(&v, 60)),
            },
            _ => Self::verdict_of(
                &effect,
                &localize("Call mac_read to check the field before typing again"),
            ),
        };
        let done = format!(
            "Typed {} characters into {place} with the real keyboard (take-over)",
            a.text.chars().count()
        );
        let (text, lines) = self.report(
            ctx,
            &t,
            done,
            &effect.changes,
            verdict.clone(),
            took.notes,
            Some(&el),
            a.return_mode.unwrap_or_default(),
        );
        Ok(Done {
            text,
            audit: AuditFacts {
                verdict: Some(verdict.code()),
                changes: lines,
                ..audit
            },
        })
    }

    /// Keyboard focus on `el` for real keys, or `needs_takeover` with
    /// nothing typed.
    fn focus_or_fail(
        &self,
        t: &Target<B::El>,
        el: &B::El,
        place: &str,
        audit: &AuditFacts,
    ) -> Res<()> {
        match self.focus_for_keys(t, el)? {
            KeyFocus::No => Err(fail(
                ErrorCode::NeedsTakeover,
                format!(
                    "{place} cannot take keyboard focus through accessibility, so the real keys would reach another element; nothing was typed. Click it first ({TOOL_PREFIX}computer left_click with takeover), then type."
                ),
                audit,
            )),
            _ => Ok(()),
        }
    }

    /// `mac_window` focus with `takeover: true`: the app is activated and
    /// the window raised within it; both stay in front.
    pub(crate) fn focus_takeover(&self, ctx: &CallContext, t: &Target<B::El>) -> Res<Done> {
        let audit = takeover_audit(&t.audit(), "takeover-focus");
        let what = format!("bring {} of {} to the front", t.win.label(), t.app.name);
        let took = self.take_over(ctx, &t.app, &what, &audit, true, |_| {
            let w = t.win.el.clone();
            let _ = self.ax(&t.app.key, &t.app.name, move |b, _| {
                b.perform(&w, action::AXRaise)
            });
            Ok(())
        })?;
        let front = self.platform.frontmost_pid() == Some(t.app.key.pid);
        let verdict = if front {
            Verdict::Verified {
                evidence: format!("{} is the frontmost app", t.app.name),
            }
        } else {
            Verdict::Unverifiable {
                why: format!("{} does not read as the frontmost app now", t.app.name),
            }
        };
        let done = format!(
            "Brought {} of {} to the front (take-over)",
            t.win.label(),
            t.app.name
        );
        let (text, lines) = self.report(
            ctx,
            t,
            done,
            &[],
            verdict.clone(),
            took.notes,
            None,
            ReturnMode::Changes,
        );
        Ok(Done {
            text,
            audit: AuditFacts {
                verdict: Some(verdict.code()),
                changes: lines,
                ..audit
            },
        })
    }

    /// `mac_open` with `activate: true` while take-over is off or cannot
    /// work: `takeover_disabled`, saying why.
    pub(crate) fn activate_refused(&self) -> Option<Fail> {
        if self.takeover_available() {
            return None;
        }
        let why = if self.refusals.takeover_gate() == fm_proto::approval::TakeoverGate::Never {
            format!("take-over is off in {PRODUCT}'s settings")
        } else {
            "this system cannot take over the mouse and keyboard".to_string()
        };
        Some(err(
            ErrorCode::TakeoverDisabled,
            format!(
                "activate: true brings the app to the front, which is a take-over, and {why}. Call {TOOL_PREFIX}open without activate to open it in the background."
            ),
        ))
    }

    /// `mac_open` with `activate: true`, after the app was opened in the
    /// background: brought to the front under the lease, where it stays.
    pub(crate) fn activate_opened(&self, ctx: &CallContext, opened: Done) -> Res<Done> {
        let Some(app) = opened
            .audit
            .target
            .as_ref()
            .and_then(|t| self.app_by_pid(t.pid))
        else {
            return Ok(opened);
        };
        let mut audit = opened.audit.clone();
        audit.mode = fm_proto::audit::Mode::Takeover;
        audit.route = Some("takeover-activate".into());
        let what = format!("bring {} to the front", app.name);
        let took = self.take_over(ctx, &app, &what, &audit, true, |_| Ok(()))?;
        let mut text = opened.text;
        let front = self.platform.frontmost_pid() == Some(app.key.pid);
        text.push_str(&format!(
            "\nNote: {} {} (take-over, as activate asked).",
            app.name,
            if front {
                "was brought to the front"
            } else {
                "was asked to come to the front, but does not read as frontmost"
            }
        ));
        for n in took.notes {
            text.push('\n');
            text.push_str(&n);
        }
        Ok(Done { text, audit })
    }
}
