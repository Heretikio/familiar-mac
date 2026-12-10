//! Using a ref (DESIGN 7): same process (pid plus start time), then the
//! resolution ladder:
//! 1. the handle answers AXRole and the role matches: use it;
//! 2. else a unique AXIdentifier in the same window;
//! 3. else role plus name at or near the recorded path;
//! 4. else role plus name unique in the window;
//! 5. else `stale_ref` (nothing) or `ambiguous_ref` (several, with fresh refs).
//!
//! Steps 2 to 4 keep the number and say so. Never act on a guess: steps 2 to
//! 4 count as unique only when the walk saw the whole window, since an
//! element past a cut walk could match too.

use fm_ax_api::names::attr;
use fm_ax_api::{AxBackend, AxErr, AxValue, Clock, Platform};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::CallContext;
use fm_proto::ids::{ElementRef, SessionId, browser_ref_error, is_browser_ref};
use fm_proto::os::{PRODUCT, TOOL_PREFIX};

use crate::refs::{Dropped, Fingerprint, RefRecord};
use crate::roles::thousands;
use crate::target::{Target, Win};
use crate::walk::{RawNode, WalkLimits, walk};
use crate::{Engine, Fail, Res, ax_error, err};

/// A ref ready to use.
#[derive(Debug, Clone)]
pub(crate) struct Resolved<E> {
    pub n: u64,
    pub el: E,
    pub target: Target<E>,
    pub fp: Fingerprint,
    /// "m13 was found again by its name after the window changed."
    pub note: Option<String>,
}

impl<E> Resolved<E> {
    /// `button "Save" [m13]`.
    pub fn label(&self) -> String {
        format!("{} [m{}]", self.fp.label(), self.n)
    }
}

/// The fingerprint of a raw element.
pub(crate) fn fingerprint<E: Clone>(n: &RawNode<E>) -> Fingerprint {
    fingerprint_in(n, None)
}

/// The fingerprint of a raw element under `parent`: an item of a list is
/// named by its text, the way the read named it.
pub(crate) fn fingerprint_in<E: Clone>(n: &RawNode<E>, parent: Option<&RawNode<E>>) -> Fingerprint {
    Fingerprint {
        ax_role: n.ax_role.clone(),
        subrole: n.subrole.clone(),
        identifier: n.identifier.clone().filter(|s| !s.is_empty()),
        name: crate::table::fp_name(n, parent),
        value40: n
            .value_text()
            .map(|v| v.chars().take(40).collect())
            .unwrap_or_default(),
        path: n.path.clone(),
        frame: n.frame,
        role: n.role(),
        slot: None,
    }
}

enum Ladder<E> {
    Same,
    WindowGone,
    Found(E, Box<Fingerprint>, &'static str),
    Ambiguous(Vec<(E, Fingerprint)>),
    Gone,
    /// The handle is gone and the window could not be read in full, so
    /// neither a unique match nor its absence is known.
    Partial,
    Failed(AxErr),
}

fn near(a: &[u32], b: &[u32]) -> bool {
    if a == b {
        return true;
    }
    a.len() == b.len()
        && !a.is_empty()
        && a[..a.len() - 1] == b[..b.len() - 1]
        && a[a.len() - 1].abs_diff(b[b.len() - 1]) <= 2
}

fn ladder<B: AxBackend, C: Clock>(
    b: &B,
    c: &C,
    el: &B::El,
    window: &B::El,
    fp: &Fingerprint,
    lim: WalkLimits,
) -> Ladder<B::El> {
    match b.attr(el, attr::AXRole) {
        Ok(Some(AxValue::Str(r))) if r == fp.ax_role => return Ladder::Same,
        Err(e @ (AxErr::CannotComplete | AxErr::ApiDisabled)) => return Ladder::Failed(e),
        _ => {}
    }
    match b.attr(window, attr::AXRole) {
        Ok(Some(_)) => {}
        Err(e @ (AxErr::CannotComplete | AxErr::ApiDisabled)) => return Ladder::Failed(e),
        _ => return Ladder::WindowGone,
    }
    let tree = match walk(b, c, window, lim) {
        Ok(t) => t,
        Err(AxErr::InvalidElement) => return Ladder::WindowGone,
        Err(e) => return Ladder::Failed(e),
    };
    let partial = tree.partial();
    let mut all: Vec<(B::El, Fingerprint)> = Vec::new();
    tree.root.visit(&mut |n, chain| {
        if !chain.is_empty() {
            all.push((n.el.clone(), fingerprint_in(n, chain.last().copied())));
        }
    });
    if let Some(id) = &fp.identifier {
        let m: Vec<&(B::El, Fingerprint)> = all
            .iter()
            .filter(|(_, f)| f.identifier.as_ref() == Some(id) && f.ax_role == fp.ax_role)
            .collect();
        if let [one] = m[..]
            && !partial
        {
            return Ladder::Found(one.0.clone(), Box::new(one.1.clone()), "its identifier");
        }
    }
    let named: Vec<&(B::El, Fingerprint)> = all
        .iter()
        .filter(|(_, f)| f.ax_role == fp.ax_role && f.name == fp.name && !fp.name.is_empty())
        .collect();
    let close: Vec<&&(B::El, Fingerprint)> = named
        .iter()
        .filter(|(_, f)| near(&f.path, &fp.path))
        .collect();
    if let [one] = close[..]
        && !partial
    {
        return Ladder::Found(
            one.0.clone(),
            Box::new(one.1.clone()),
            "its name and position",
        );
    }
    match named.len() {
        0 | 1 if partial => Ladder::Partial,
        0 => Ladder::Gone,
        1 => Ladder::Found(named[0].0.clone(), Box::new(named[0].1.clone()), "its name"),
        _ => Ladder::Ambiguous(named.into_iter().take(3).cloned().collect()),
    }
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    /// Why an unknown ref number is stale.
    pub(crate) fn stale_message(&self, session: &SessionId, n: u64) -> String {
        let st = self.lock();
        if let Some(why) = st.sessions.get(session).and_then(|s| s.refs.dropped(n)) {
            return match why {
                Dropped::WindowClosed => {
                    format!("m{n} no longer matches an element: its window closed.")
                }
                Dropped::Evicted => format!(
                    "m{n} was dropped: a session keeps at most {} refs and the oldest windows go first.",
                    thousands(self.cfg.ref_cap)
                ),
                Dropped::AppQuit => {
                    format!("m{n} no longer matches an element: its app quit.")
                }
            };
        }
        if st
            .sessions
            .iter()
            .any(|(id, s)| id != session && s.refs.knows(n))
        {
            return format!("m{n} belongs to another agent session; refs are kept per session.");
        }
        if n < self.next_ref.base() {
            return format!(
                "m{n} is from before {PRODUCT} restarted; refs from an earlier run no longer match anything. Read the window again for fresh refs."
            );
        }
        if n >= self.next_ref.peek() {
            return format!("m{n} was never given out by {PRODUCT}.");
        }
        format!("m{n} is not a ref of this session.")
    }

    /// Parses and resolves a ref through the ladder.
    /// A mark number sent as a ref (`12`, `[12]`): `invalid_args` naming
    /// the ref that mark stands for in the session's latest marked
    /// screenshot. `None` when `s` is not a bare number or no such mark is
    /// known (the ref parser then explains marks in general).
    pub(crate) fn mark_number_error(&self, ctx: &CallContext, s: &str) -> Option<Fail> {
        let t = s.trim();
        let bare = t
            .strip_prefix('[')
            .and_then(|x| x.strip_suffix(']'))
            .map(str::trim)
            .unwrap_or(t);
        if bare.is_empty() || !bare.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n: usize = bare.parse().ok()?;
        let (shot, el) = self.with_session(&ctx.session, |ss| {
            ss.marks.as_ref().and_then(|(id, m)| {
                m.iter()
                    .find(|(k, _)| *k == n)
                    .map(|(_, e)| (*id, e.clone()))
            })
        })?;
        Some(err(
            ErrorCode::InvalidArgs,
            format!(
                "{t:?} is a screenshot mark number, not an element ref: mark [{n}] in s{shot} is {el}; send ref \"{el}\"."
            ),
        ))
    }

    pub(crate) fn resolve_ref(&self, ctx: &CallContext, s: &str) -> Res<Resolved<B::El>> {
        if is_browser_ref(s) {
            return Err(browser_ref_error(s).into());
        }
        if let Some(f) = self.mark_number_error(ctx, s) {
            return Err(f);
        }
        let r: ElementRef = s.parse().map_err(Fail::from)?;
        self.need_trust()?;
        let n = r.0;
        let rec: Option<RefRecord<B::El>> =
            self.with_session(&ctx.session, |ss| ss.refs.get(n).cloned());
        let Some(rec) = rec else {
            return Err(err(
                ErrorCode::StaleRef,
                self.stale_message(&ctx.session, n),
            ));
        };
        if !self.alive(&rec.app) {
            self.with_session(&ctx.session, |ss| {
                ss.refs.drop_app(rec.app, Dropped::AppQuit)
            });
            let msg = match self.platform.process_start(rec.app.pid) {
                Some(_) => format!(
                    "m{n} no longer matches an element: its app quit and pid {} now belongs to another process.",
                    rec.app.pid
                ),
                None => format!("m{n} no longer matches an element: its app quit."),
            };
            return Err(err(ErrorCode::StaleRef, msg));
        }
        let Some(app) = self.apps().into_iter().find(|a| a.key == rec.app) else {
            return Err(err(
                ErrorCode::StaleRef,
                format!("m{n} no longer matches an element: its app quit."),
            ));
        };
        let wins = self.windows_of(&app)?;
        let win = match wins.into_iter().find(|w| w.el == rec.window) {
            Some(w) => w,
            None => Win {
                el: rec.window.clone(),
                title: String::new(),
                frame: None,
                cg: None,
                id_ambiguous: false,
                minimized: false,
                focused: false,
                main: false,
                subrole: None,
                sheet: None,
            },
        };
        let target = Target { app, win };
        // Judged before the window is walked: what the walk finds (the
        // candidates of an ambiguous ref) is never shown from a refused
        // window.
        self.check_target(&target)?;
        let (el, w, fp) = (rec.el.clone(), rec.window.clone(), rec.fp.clone());
        let lim = WalkLimits {
            max_raw: self.cfg.max_raw,
            budget: self.cfg.walk_budget,
            prune_outside: None,
        };
        let name = target.app.name.clone();
        let step = self.ax(&target.app.key, &name, move |b, c| {
            ladder(b, c, &el, &w, &fp, lim)
        })?;
        let audit = Some(target.audit_el(Some(n), &rec.fp.role, &rec.fp.name));
        match step {
            Ladder::Same => {
                self.check_target(&target)?;
                Ok(Resolved {
                    n,
                    el: rec.el,
                    target,
                    fp: rec.fp,
                    note: None,
                })
            }
            Ladder::Found(el, fp, how) => {
                let fp = *fp;
                self.check_target(&target)?;
                let e2 = el.clone();
                let f2 = fp.clone();
                self.with_session(&ctx.session, |ss| ss.refs.rebind(n, e2, Some(f2)));
                Ok(Resolved {
                    n,
                    el,
                    target,
                    fp,
                    note: Some(format!(
                        "m{n} was found again by {how} after the window changed."
                    )),
                })
            }
            Ladder::WindowGone => {
                self.with_session(&ctx.session, |ss| {
                    ss.refs.drop_window(&rec.window, Dropped::WindowClosed)
                });
                Err(err(
                    ErrorCode::StaleRef,
                    format!("m{n} no longer matches an element: its window closed."),
                )
                .with_target(audit))
            }
            Ladder::Partial => Err(err(
                ErrorCode::StaleRef,
                format!(
                    "m{n} ({}) changed and {} is too large to read in full, so it cannot be found again safely. Use {TOOL_PREFIX}find for a fresh ref.",
                    rec.fp.label(),
                    target.win.label()
                ),
            )
            .with_target(audit)),
            Ladder::Gone => Err(err(
                ErrorCode::StaleRef,
                format!(
                    "m{n} no longer matches an element: {} is no longer in {}.",
                    rec.fp.label(),
                    target.win.label()
                ),
            )
            .with_target(audit)),
            Ladder::Ambiguous(cands) => {
                // Again: the window may have turned refused during the walk.
                self.check_target(&target)?;
                let app_key = target.app.key;
                let window = rec.window.clone();
                let lines: Vec<String> = cands
                    .into_iter()
                    .map(|(e, f)| {
                        let label = f.label();
                        let pos = match (f.frame, target.win.frame) {
                            (Some(r), Some(wf)) => format!(
                                " at ({}, {})",
                                (r.x + r.w / 2.0 - wf.x).round() as i64,
                                (r.y + r.h / 2.0 - wf.y).round() as i64
                            ),
                            _ => String::new(),
                        };
                        let m = {
                            let mut st = self.lock();
                            let ss = st.sessions.entry(ctx.session.clone()).or_default();
                            ss.refs
                                .assign(app_key, &window, &e, f, None, &mut || self.next_number())
                        };
                        format!("[m{m}] {label}{pos}")
                    })
                    .collect();
                Err(Fail::from(
                    ToolError::new(
                        ErrorCode::AmbiguousRef,
                        format!(
                            "m{n} ({}) changed and {} elements now match it.",
                            rec.fp.label(),
                            lines.len()
                        ),
                    )
                    .with_details(format!("Candidates:\n{}", lines.join("\n"))),
                )
                .with_target(audit))
            }
            Ladder::Failed(e) => Err(Fail::from(ax_error(e, &target.app.name)).with_target(audit)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::near;

    #[test]
    fn near_paths() {
        assert!(near(&[0, 3, 4], &[0, 3, 4]));
        assert!(near(&[0, 3, 4], &[0, 3, 6]));
        assert!(!near(&[0, 3, 4], &[0, 3, 7]));
        assert!(!near(&[0, 3, 4], &[0, 2, 4]));
        assert!(!near(&[0, 3], &[0, 3, 4]));
    }
}
