//! `mac_wait_for` (DESIGN 6.2): checks the target window until every given
//! condition holds, or the timeout (default 10 s, at most 30 s) passes. It
//! re-checks at once on the first AX notification from the app, then on
//! notifications at most once per 250 ms, so a busy app is read no more
//! often than it is polled (M2, through crate::settle), and also every
//! 250 ms on the Clock, so an app that sends no notifications is polled as
//! in M1. The answer names the notification that let the condition be
//! seen, when one did.

use fm_proto::os::localize;
use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::Duration;

use fm_ax_api::names::attr;
use fm_ax_api::{AxBackend, AxErr, AxValue, Clock, Platform};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{AuditFacts, CallContext};
use fm_proto::ids::{ElementRef, browser_ref_error, is_browser_ref};
use fm_proto::results::{VerdictCode, seconds};
use fm_proto::tools::{ReadFilter, WaitForArgs};

use crate::find;
use crate::read::{fp_of, window_point};
use crate::roles::quoted;
use crate::settle::Woke;
use crate::shape::{self, ShapeOpts};
use crate::target::Target;
use crate::walk::{RawTree, value_text};
use crate::{Done, Engine, Fail, Res};

/// `idle`: no notification and no visible change for this long.
const IDLE: Duration = Duration::from_millis(500);

/// A hash of what is visible, to tell whether anything changed.
fn signature<E: Clone>(raw: &RawTree<E>) -> u64 {
    let mut h = DefaultHasher::new();
    raw.root.visit(&mut |n, chain| {
        chain.len().hash(&mut h);
        n.ax_role.hash(&mut h);
        n.name().hash(&mut h);
        n.value_text().hash(&mut h);
        n.enabled.hash(&mut h);
        n.focused.hash(&mut h);
        n.selected.hash(&mut h);
    });
    h.finish()
}

fn contains_text<E: Clone>(raw: &RawTree<E>, text: &str) -> bool {
    let want = text.to_lowercase();
    let mut hit = false;
    raw.root.visit(&mut |n, _| {
        if hit || n.is_password() {
            return;
        }
        hit = n.name().to_lowercase().contains(&want)
            || n.value_text()
                .is_some_and(|v| v.to_lowercase().contains(&want));
    });
    hit
}

fn parse_ref(s: &str) -> Result<u64, ToolError> {
    if is_browser_ref(s) {
        return Err(browser_ref_error(s));
    }
    s.parse::<ElementRef>().map(|r| r.0)
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    pub(crate) fn mac_wait_for(&self, ctx: &CallContext, a: &WaitForArgs) -> Res<Done> {
        let def = fm_proto::tools::find("mac_wait_for").expect("in the table");
        let invalid = |m: &str| {
            Fail::from(
                ToolError::new(ErrorCode::InvalidArgs, m)
                    .with_details(fm_proto::tools::expected_details(def)),
            )
        };
        let any = a.text.is_some()
            || a.text_gone.is_some()
            || a.element.is_some()
            || a.ref_gone.is_some()
            || a.watch_ref.is_some()
            || a.new_window == Some(true)
            || a.title_contains.is_some()
            || a.idle == Some(true);
        if !any {
            return Err(invalid(&localize(
                "mac_wait_for needs at least one condition.",
            )));
        }
        if a.value_is.is_some() != a.watch_ref.is_some() {
            return Err(invalid(
                "ref and value_is go together: the ref whose value to watch and the value it should reach.",
            ));
        }
        if let Some(r) = &a.ref_gone {
            if let Some(f) = self.mark_number_error(ctx, r) {
                return Err(f);
            }
            parse_ref(r).map_err(Fail::from)?;
        }
        // The target: window or app, else the watched ref's window, else the default.
        let watched = match &a.watch_ref {
            Some(r) => Some(self.resolve_ref(ctx, r)?),
            None => None,
        };
        // Password fields are never read (DESIGN 11.4): not even to say
        // whether they hold a value, which would let guesses be tested.
        if let Some(w) = &watched
            && w.fp.subrole.as_deref() == Some(fm_ax_api::names::subrole::AXSecureTextField)
        {
            return Err(Fail::new(
                ToolError::new(
                    ErrorCode::RefusedField,
                    format!(
                        "{} [m{}] is a password field; agents never type or read passwords, so its value cannot be watched.",
                        w.fp.label(),
                        w.n
                    ),
                ),
                AuditFacts {
                    target: Some(w.target.audit_el(Some(w.n), &w.fp.role, &w.fp.name)),
                    password_input: true,
                    ..AuditFacts::default()
                },
            ));
        }
        let gone_ref = match (
            &a.ref_gone,
            a.window.is_none() && a.app.is_none() && watched.is_none(),
        ) {
            (Some(r), true) => self.resolve_ref(ctx, r).ok(),
            _ => None,
        };
        let mut t: Target<B::El> = if a.window.is_some() || a.app.is_some() {
            self.target_window(ctx, a.window.as_deref(), a.app.as_deref())?
        } else if let Some(w) = &watched {
            w.target.clone()
        } else if let Some(g) = &gone_ref {
            g.target.clone()
        } else {
            self.target_window(ctx, None, None)?
        };
        self.remember(ctx, &t);
        let timeout = Duration::from_secs_f64(a.timeout_s.unwrap_or(10.0).clamp(0.1, 30.0));
        let initial: HashSet<B::El> = self
            .windows_of(&t.app)
            .map(|ws| ws.into_iter().map(|w| w.el).collect())
            .unwrap_or_default();
        // Notifications queued before the wait began are not news.
        let mut mark = self.mark(&t.app.key);
        let start = self.clock.now();
        let mut last_sig: Option<u64> = None;
        let mut last_change = start;
        // What reset `idle` last: a notification (named), else a visible change.
        let mut reset_by: Option<&'static str> = None;
        // `idle` is unmet only because the app keeps sending notifications.
        let mut noisy = false;
        let mut next_progress = Duration::from_secs(5);
        let mut window_gone = false;
        // The notification that woke this check, if one did.
        let mut trigger: Option<&'static str> = None;
        loop {
            let elapsed = self.clock.now().saturating_duration_since(start);
            if ctx.cancel.is_cancelled() {
                return Ok(self.wait_done(
                    &t,
                    false,
                    format!(
                        "Stopped: the wait was cancelled after {}.",
                        seconds(round(elapsed))
                    ),
                ));
            }
            let raw = if window_gone {
                None
            } else {
                match self.read_raw(&t, None, false) {
                    // The window may have turned refused since the wait
                    // began (a System Settings pane switched under it):
                    // judged on every read, before any condition uses it.
                    Ok((raw, _)) => {
                        if let Some(why) = self.read_refusal(&t.app, &t.win, &raw.root) {
                            return Err(self.refused(why, Some(t.audit())));
                        }
                        Some(raw)
                    }
                    Err(f) if f.err.code == ErrorCode::WindowNotFound => {
                        window_gone = true;
                        None
                    }
                    Err(f) => return Err(f),
                }
            };
            let wins = self.windows_of(&t.app).unwrap_or_default();
            let mut met: Vec<String> = Vec::new();
            let mut unmet: Vec<String> = Vec::new();
            let mut check = |ok: bool, yes: String, no: String| {
                if ok {
                    met.push(yes);
                } else {
                    unmet.push(no);
                }
            };
            if let Some(x) = &a.text {
                let ok = raw.as_ref().is_some_and(|r| contains_text(r, x));
                check(
                    ok,
                    format!("text {} is shown", quoted(x, 60)),
                    format!("text {} not shown", quoted(x, 60)),
                );
            }
            if let Some(x) = &a.text_gone {
                // A partial read that misses the text does not show it is
                // gone: it may be in the part that was not read.
                let shown = raw.as_ref().is_some_and(|r| contains_text(r, x));
                let unknown = !shown && raw.as_ref().is_some_and(|r| r.partial());
                check(
                    !shown && !unknown,
                    format!("text {} is gone", quoted(x, 60)),
                    if unknown {
                        format!(
                            "text {} not found, but the window could not be read in full",
                            quoted(x, 60)
                        )
                    } else {
                        format!("text {} still shown", quoted(x, 60))
                    },
                );
            }
            if let Some(q) = &a.element {
                let lines = match &raw {
                    Some(r) => self.hits(ctx, &t, r, q),
                    None => Vec::new(),
                };
                check(
                    !lines.is_empty(),
                    format!(
                        "{} matches {}:\n{}",
                        lines.len(),
                        quoted(q, 60),
                        lines.join("\n")
                    ),
                    format!("nothing matches {}", quoted(q, 60)),
                );
            }
            if let Some(r) = &a.ref_gone {
                let n = parse_ref(r).map_err(Fail::from)?;
                let ok = self.ref_gone(ctx, &t, n, raw.as_ref(), window_gone);
                check(ok, format!("{r} is gone"), format!("{r} is still there"));
            }
            if let (Some(w), Some(v)) = (&watched, &a.value_is) {
                let e = w.el.clone();
                let (secure, now) = self.ax(&t.app.key, &t.app.name, move |b, _| {
                    let secure = b
                        .attr(&e, attr::AXSubrole)
                        .ok()
                        .flatten()
                        .and_then(|v| v.as_str().map(String::from))
                        .as_deref()
                        == Some(fm_ax_api::names::subrole::AXSecureTextField);
                    // A field that turned into a password field is not read.
                    let now = if secure {
                        None
                    } else {
                        b.attr(&e, attr::AXValue).ok().flatten()
                    };
                    (secure, now)
                })?;
                if secure {
                    // It turned into a password field while watched: stop,
                    // and keep the guess out of the audit.
                    return Err(Fail::new(
                        ToolError::new(
                            ErrorCode::RefusedField,
                            format!(
                                "{} [m{}] became a password field; agents never type or read passwords, so its value cannot be watched.",
                                w.fp.label(),
                                w.n
                            ),
                        ),
                        AuditFacts {
                            target: Some(w.target.audit_el(Some(w.n), &w.fp.role, &w.fp.name)),
                            password_input: true,
                            ..AuditFacts::default()
                        },
                    ));
                }
                let now_s = value_text(now.as_ref());
                let ok = now_s.as_deref().is_some_and(|x| x.trim() == v.trim())
                    || (matches!(now, Some(AxValue::Int(_)) | Some(AxValue::Bool(_)))
                        && now
                            .as_ref()
                            .and_then(|x| x.as_bool())
                            .map(|b| b.to_string())
                            == Some(v.trim().to_lowercase()));
                check(
                    ok,
                    format!("{} [m{}] value is {}", w.fp.label(), w.n, quoted(v, 60)),
                    format!(
                        "{} [m{}] value is {}",
                        w.fp.label(),
                        w.n,
                        match now_s {
                            Some(s) => quoted(&s, 60),
                            None => "(none)".into(),
                        }
                    ),
                );
            }
            if a.new_window == Some(true) {
                let fresh: Vec<String> = wins
                    .iter()
                    .filter(|w| !initial.contains(&w.el))
                    .map(|w| w.label())
                    .collect();
                check(
                    !fresh.is_empty(),
                    format!("new {}", fresh.join(", new ")),
                    "no new window".into(),
                );
            }
            if let Some(x) = &a.title_contains {
                let want = x.to_lowercase();
                let titles: Vec<String> = match &raw {
                    Some(r) => vec![r.root.title.clone().unwrap_or_default()],
                    None => wins.iter().map(|w| w.title.clone()).collect(),
                };
                let hit = titles
                    .iter()
                    .find(|s| s.to_lowercase().contains(&want))
                    .cloned();
                check(
                    hit.is_some(),
                    format!(
                        "window title {} contains {}",
                        quoted(hit.as_deref().unwrap_or(""), 80),
                        quoted(x, 60)
                    ),
                    format!(
                        "window title is {}",
                        quoted(titles.first().map(String::as_str).unwrap_or(""), 80)
                    ),
                );
            }
            if a.idle == Some(true) {
                let sig = raw.as_ref().map(signature);
                if sig != last_sig {
                    last_sig = sig;
                    last_change = self.clock.now();
                    reset_by = None;
                }
                let quiet = self.clock.now().saturating_duration_since(last_change);
                noisy = quiet < IDLE && reset_by.is_some();
                check(
                    quiet >= IDLE,
                    format!("nothing changed for {}", seconds(IDLE)),
                    match reset_by {
                        Some(n) => format!(
                            "the window looked the same, but the app kept sending AX notifications (such as {n}; the latest {} ago)",
                            seconds(round(quiet))
                        ),
                        None => "the window kept changing".into(),
                    },
                );
            }
            if unmet.is_empty() {
                let on = trigger.map(|n| format!(" on {n}")).unwrap_or_default();
                let mut s = format!(
                    "Condition met after {} in {}{on}: {}.",
                    seconds(round(elapsed)),
                    t.where_(),
                    met.join("; ")
                );
                if window_gone {
                    s.push_str(" The window closed.");
                }
                return Ok(self.wait_done(&t, true, s));
            }
            if elapsed >= timeout {
                let next = if noisy {
                    localize(
                        "This app never goes quiet, so idle cannot be met here; wait for something concrete instead (text, text_gone, element or title_contains), or call mac_read to see the window now.",
                    )
                } else {
                    localize(
                        "Call mac_read to see the window now, or wait again with a longer timeout_s (up to 30).",
                    )
                };
                return Ok(self.wait_done(
                    &t,
                    false,
                    format!(
                        "Condition not met within {} in {}: {}. {next}",
                        seconds(round(timeout)),
                        t.where_(),
                        unmet.join("; ")
                    ),
                ));
            }
            if elapsed >= next_progress {
                ctx.progress.progress(
                    elapsed.as_secs_f64(),
                    Some(timeout.as_secs_f64()),
                    Some("waiting for the condition"),
                );
                next_progress += Duration::from_secs(5);
            }
            if window_gone && raw.is_none() && wins.is_empty() && a.new_window != Some(true) {
                // Nothing left to watch but the app's windows.
                if let Some(w) = self
                    .windows_of(&t.app)
                    .ok()
                    .and_then(|w| w.into_iter().next())
                {
                    if let Some(why) = self.window_refusal(&t.app, &w) {
                        return Err(self.refused(why, Some(t.audit())));
                    }
                    t.win = w;
                    window_gone = false;
                }
            }
            // Until the next poll, or sooner when idle could be reached.
            let now = self.clock.now();
            let mut until = now + self.cfg.poll;
            let idle_due = last_change + IDLE;
            if a.idle == Some(true) && mark.is_some() && idle_due > now {
                until = until.min(idle_due);
            }
            trigger = match self.wake(mark.as_mut(), until, || ctx.cancel.is_cancelled()) {
                Woke::Event(n, latest) => {
                    // A notification is a change, even when nothing visible moved.
                    if latest >= last_change {
                        last_change = latest;
                        reset_by = Some(n);
                    }
                    Some(n)
                }
                Woke::Time | Woke::Stopped => None,
            };
        }
    }

    /// The result of a wait. Its verdict says whether the condition held:
    /// Verified when it did, NoChange on a timeout or a cancel, so a batch
    /// stops at a wait that ran out instead of running the next step early.
    fn wait_done(&self, t: &Target<B::El>, met: bool, text: String) -> Done {
        Done {
            text,
            audit: AuditFacts {
                target: Some(t.audit()),
                route: Some("ax-wait".into()),
                verdict: Some(if met {
                    VerdictCode::Verified
                } else {
                    VerdictCode::NoChange
                }),
                ..AuditFacts::default()
            },
        }
    }

    /// Find hits as lines with refs (at most 5).
    fn hits(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
        raw: &RawTree<B::El>,
        q: &str,
    ) -> Vec<String> {
        let found = find::search(&raw.root, q, None, 5);
        if found.relaxed {
            return Vec::new();
        }
        let opts = ShapeOpts {
            filter: ReadFilter::All,
            visible_only: false,
            window: t.win.frame,
            focused: None,
        };
        let mut st = self.lock();
        let ss = st.sessions.entry(ctx.session.clone()).or_default();
        found
            .hits
            .iter()
            .map(|h| {
                let n = shape::single(h.node, &opts);
                let k = ss
                    .refs
                    .assign(t.app.key, &t.win.el, &n.el, fp_of(&n), None, &mut || {
                        self.next_ref.next()
                    });
                let mut l = format!("[m{k}] {}", n.label());
                if let Some(f) = n.frame {
                    let (x, y) = window_point(&f, t.win.frame.as_ref());
                    l.push_str(&format!(" at ({x}, {y})"));
                }
                l
            })
            .collect()
    }

    /// True when ref `n` no longer points at an element. `raw` is the read
    /// of the wait's target window `t` (None when that window is gone).
    /// The read only settles it when it covers the ref's own window in full;
    /// otherwise the element itself is asked, and an element that still
    /// answers, or that cannot be asked, counts as still there.
    fn ref_gone(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
        n: u64,
        raw: Option<&RawTree<B::El>>,
        window_gone: bool,
    ) -> bool {
        let rec = self.with_session(&ctx.session, |s| s.refs.get(n).cloned());
        let Some(rec) = rec else { return true };
        if !self.alive(&rec.app) {
            return true;
        }
        if rec.app == t.app.key && rec.window == t.win.el {
            if window_gone {
                return true;
            }
            if let Some(r) = raw.filter(|r| !r.partial()) {
                let mut found = false;
                r.root.visit(&mut |x, _| found |= x.el == rec.el);
                return !found;
            }
        }
        let (e, w) = (rec.el.clone(), rec.window.clone());
        let asked = self.ax(&rec.app, &t.app.name, move |b, _| {
            let answers = |x: &B::El| match b.attr(x, attr::AXRole) {
                Ok(Some(_)) => Some(true),
                Ok(None) | Err(AxErr::InvalidElement) => Some(false),
                Err(_) => None,
            };
            match (answers(&w), answers(&e)) {
                (Some(false), _) | (_, Some(false)) => Some(true),
                (Some(true), Some(true)) => Some(false),
                _ => None,
            }
        });
        matches!(asked, Ok(Some(true)))
    }
}

/// Elapsed time to the poll interval, for display.
fn round(d: Duration) -> Duration {
    Duration::from_millis((d.as_millis() as u64 / 50) * 50)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_parse_for_waiting() {
        assert_eq!(parse_ref("m3").unwrap(), 3);
        assert_eq!(parse_ref("ref_2").unwrap_err().code, ErrorCode::BrowserRef);
        assert_eq!(parse_ref("x").unwrap_err().code, ErrorCode::InvalidArgs);
    }
}
