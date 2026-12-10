//! Take-over (DESIGN 8.2, M3): the only mode that moves the real cursor,
//! posts to the global event stream and activates an app across apps.
//!
//! The order, for every step that takes over:
//!
//! 1. The gate (`Refusals::takeover_gate`): Never answers `needs_takeover`
//!    saying take-over is off in settings. A platform that cannot post to
//!    the global stream answers the same way.
//! 2. Guards before anything moves: secure input on (`secure_input_active`),
//!    a refused app in front (`needs_foreground`: the user may be typing a
//!    password), the user active (the last real input less than the
//!    setting's idle time ago, `user_active`), or a platform that cannot tell
//!    when the user last gave input (`needs_takeover`).
//! 3. AskFirst: `Refusals::ask_takeover`, right before the lease; then a
//!    wait until the user is idle (the answer was a real click) and the
//!    guards again.
//! 4. The lease: one session at a time, scoped to one app and a time
//!    budget. Another session, or another call of the same session, waits
//!    up to 10 s, then gets `takeover_busy`. A lease taken inside a batch
//!    is held until the batch ends; a later step of the batch on the same
//!    app goes on under it without steps 2 and 3. A stop since the call
//!    began answers `paused`.
//! 5. The indicator (`TakeoverWatch`): the menu bar state, the pill and the
//!    border, shown a moment before the first event.
//! 6. The target app is brought to the front (`needs_foreground` when macOS
//!    does not).
//! 7. Events one at a time ([`Input::post`]). Before each: the stop key or
//!    Pause agents (`paused`), the time budget, real input from the user
//!    (`user_active`: input less than 0.5 s ago that did not come within
//!    100 ms after one of Familiar's own posts) and the target still in front
//!    (`needs_foreground`). Before each key or button goes down, what is down
//!    is written to `takeover-pressed.json`.
//! 8. Every exit path (success, error, panic) brings every key and button up
//!    and removes the file; a crash leaves the file, and the next start
//!    brings them up ([`Engine::recover_pressed`]).
//! 9. When the lease ends: the previous frontmost app gets the front back
//!    and the cursor goes back where it was (setting "Restore focus and
//!    cursor", on by default), never under the user's hands.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use fm_ax_api::global::{GlobalEvent, Held};
use fm_ax_api::{AxBackend, Clock, Platform};
use fm_proto::approval::TakeoverGate;
use fm_proto::audit::AuditTarget;
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{AuditFacts, CallContext, TakeoverShown, TakeoverWatch};
use fm_proto::ids::SessionId;
use fm_proto::os::PRODUCT;

use crate::activate::Front;
use crate::target::App;
use crate::{Engine, Fail, Res};

/// Real input this recent stops a take-over (DESIGN 8.2: under 0.5 s).
pub(crate) const USER_WINS: Duration = Duration::from_millis(500);

/// Input within this long after one of Familiar's own posts is taken for
/// that post (provisional 11). The platform reads IOHIDSystem's idle time,
/// which pid posts do not reset (measured on macOS 27.2, 2026-12-09); the
/// window covers the take-over's own global posts.
pub(crate) const OWN_POST: Duration = Duration::from_millis(100);

/// How often a session waiting for the lease looks again, on the Clock.
const LEASE_POLL: Duration = Duration::from_millis(50);

/// The pressed-keys file's name in the app's state folder.
pub const PRESSED_FILE: &str = fm_proto::paths::TAKEOVER_PRESSED_FILE;

/// The lease, while a session holds it.
struct Lease {
    /// Tells this lease from any other: a step checks before each event
    /// that the lease it took is still the one in force.
    id: u64,
    session: SessionId,
    app: App,
    started: Instant,
    /// The stop counter when the lease was taken: a stop since ends it.
    stop_gen: u64,
    /// The app in front before, to give the front back to.
    prev: Option<App>,
    /// The target was hidden before it was brought forward.
    was_hidden: bool,
    /// The real cursor before, to put it back.
    cursor: Option<(f64, f64)>,
    /// The step means to leave its app in front (`mac_window` focus,
    /// `mac_open` activate): the front is not given back.
    keep_front: bool,
    /// A step is running under the lease now.
    running: bool,
    shown: TakeoverShown,
}

/// The engine's take-over state.
#[derive(Default)]
pub(crate) struct Takeovers {
    lease: Mutex<Option<Lease>>,
    /// Counts stops (the stop key, Pause agents, quit).
    stops: AtomicU64,
    watch: Mutex<Option<Arc<dyn TakeoverWatch>>>,
    /// Sessions in a batch: their lease is held until the batch ends.
    batches: Mutex<HashSet<SessionId>>,
    /// When Familiar's own recent posts went out, on the Clock: from the
    /// first event to the last (one instant for a single global post).
    posts: Mutex<VecDeque<(Instant, Instant)>>,
    /// The last lease id given out.
    lease_ids: AtomicU64,
}

/// What a step got from the lease: which lease, the stop counter it checks
/// against, and when the lease's budget started.
struct Granted {
    id: u64,
    stop_gen: u64,
    started: Instant,
}

/// After the person answers an AskFirst prompt (a real click or key), how
/// long the step waits at most for the user to be idle before it gives up
/// with `user_active`.
const SETTLE_AFTER_ASK: Duration = Duration::from_secs(5);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn secs(d: Duration) -> String {
    fm_proto::results::seconds(Duration::from_millis(
        (d.as_millis().min(u128::from(u64::MAX)) as u64) / 100 * 100,
    ))
}

/// What a step that took over gives back besides its own value: the notes
/// for its result (the front given back, the cursor put back).
pub(crate) struct Took<R> {
    pub value: R,
    pub notes: Vec<String>,
}

/// The audit facts every take-over line carries.
pub(crate) fn takeover_audit(target: &AuditTarget, route: &str) -> AuditFacts {
    AuditFacts {
        target: Some(target.clone()),
        route: Some(route.into()),
        mode: fm_proto::audit::Mode::Takeover,
        ..AuditFacts::default()
    }
}

/// The same facts for a refusal before the lease was taken: nothing was
/// taken over, so the line's mode is background.
pub(crate) fn before_lease(audit: &AuditFacts) -> AuditFacts {
    AuditFacts {
        mode: fm_proto::audit::Mode::Background,
        ..audit.clone()
    }
}

fn fail(code: ErrorCode, msg: String, audit: &AuditFacts) -> Fail {
    Fail::new(ToolError::new(code, msg), audit.clone())
}

/// Posts events for one step under the lease; checks the guards before
/// each, and knows what is down.
pub(crate) struct Input<'a, B: AxBackend, P: Platform, C: Clock> {
    e: &'a Engine<B, P, C>,
    pid: i32,
    app: String,
    held: Held,
    /// The lease this step took.
    lease: u64,
    stop_gen: u64,
    started: Instant,
    audit: AuditFacts,
    /// Events posted so far.
    pub posted: usize,
    /// Where this step's last two mouse events put the cursor (newest
    /// last): the cursor anywhere else means the user moved the mouse.
    put: Vec<(f64, f64)>,
}

/// How far (points) the cursor may be from where the step put it before it
/// counts as the user's: the step's own last two positions are accepted, as
/// the window server may still be catching up with the newest.
const MOVED_BY_USER: f64 = 3.0;

impl<B: AxBackend, P: Platform, C: Clock> Input<'_, B, P, C> {
    /// The guards before an event.
    fn check(&self) -> Res<()> {
        let e = self.e;
        let ours = lock(&e.takeovers.lease)
            .as_ref()
            .is_some_and(|l| l.id == self.lease);
        if !ours {
            return Err(fail(
                ErrorCode::NeedsTakeover,
                format!(
                    "the take-over lease this step held ended after {} event(s), so nothing more was sent; the step may be partly done: read the window before going on.",
                    self.posted
                ),
                &self.audit,
            ));
        }
        if e.takeovers.stops.load(Ordering::SeqCst) != self.stop_gen {
            return Err(fail(
                ErrorCode::Paused,
                format!(
                    "the user stopped the take-over (Control-Option-Command-period or Pause agents) after {} event(s); the step may be partly done.",
                    self.posted
                ),
                &self.audit,
            ));
        }
        let used = e.clock.now().saturating_duration_since(self.started);
        if used > e.cfg.takeover_budget {
            return Err(fail(
                ErrorCode::NeedsTakeover,
                format!(
                    "the take-over lease's time budget ({}) ran out after {} event(s); the step may be partly done: read the window before going on.",
                    fm_proto::results::seconds(e.cfg.takeover_budget),
                    self.posted
                ),
                &self.audit,
            ));
        }
        // The user moved the mouse: the cursor is not where the step put it.
        // The idle counter is not enough on its own: on macOS 27.2 moving
        // the mouse while the step holds the button down did not stop a
        // slow drag (live, 2026-12-09).
        if !self.put.is_empty()
            && let Some(at) = e.platform.cursor_position()
            && !self
                .put
                .iter()
                .any(|p| (p.0 - at.0).abs() <= MOVED_BY_USER && (p.1 - at.1).abs() <= MOVED_BY_USER)
        {
            return Err(fail(
                ErrorCode::UserActive,
                format!(
                    "the user moved the mouse (the cursor is at ({:.0}, {:.0}), not where the take-over put it), so the take-over stopped after {} event(s) (the user wins); the step may be partly done: read the window before repeating.",
                    at.0, at.1, self.posted
                ),
                &self.audit,
            ));
        }
        if let Some(d) = e.user_active_during() {
            return Err(fail(
                ErrorCode::UserActive,
                format!(
                    "the user used the mouse or keyboard {} ago, so the take-over stopped after {} event(s) (the user wins); the step may be partly done: read the window before repeating.",
                    secs(d),
                    self.posted
                ),
                &self.audit,
            ));
        }
        if e.platform.frontmost_pid() != Some(self.pid) {
            let other = e
                .platform
                .frontmost_pid()
                .and_then(|p| e.app_by_pid(p))
                .map(|a| a.name)
                .unwrap_or_else(|| "another app".into());
            return Err(fail(
                ErrorCode::NeedsForeground,
                format!(
                    "{other} came to the front during the take-over, so nothing more was sent to {} after {} event(s).",
                    self.app, self.posted
                ),
                &self.audit,
            ));
        }
        Ok(())
    }

    /// Posts one event, after the guards. A key or button going down is
    /// recorded (in memory and in the file) before it is posted, so it is
    /// brought up on every path, even when the post itself fails or panics.
    pub fn post(&mut self, ev: GlobalEvent) -> Res<()> {
        self.check()?;
        let down = Held::is_down(&ev);
        if down {
            self.held.note(&ev);
            self.e.write_pressed(&self.held);
        }
        self.e.own_post();
        let r = self.e.platform.post_global(&ev);
        if r.is_ok()
            && let GlobalEvent::Mouse(m) = &ev
        {
            self.put.push((m.x, m.y));
            if self.put.len() > 2 {
                self.put.remove(0);
            }
        }
        if let Err(why) = r {
            return Err(fail(
                ErrorCode::NeedsTakeover,
                format!(
                    "an event could not be posted to the global event stream after {} event(s): {why}.",
                    self.posted
                ),
                &self.audit,
            ));
        }
        if !down {
            let before = self.held.is_empty();
            self.held.note(&ev);
            if !before {
                self.e.write_pressed(&self.held);
            }
        }
        self.posted += 1;
        self.e.clock.sleep(self.e.cfg.takeover_gap);
        Ok(())
    }

    /// Posts every event in order; stops at the first that fails.
    pub fn post_all(&mut self, evs: impl IntoIterator<Item = GlobalEvent>) -> Res<()> {
        for ev in evs {
            self.post(ev)?;
        }
        Ok(())
    }

    /// Brings every key and button that is down up, without the guards
    /// (the user wins, but nothing may stay stuck), and removes the file.
    fn release(&mut self) {
        if self.held.is_empty() {
            return;
        }
        let at = self.e.platform.cursor_position();
        for ev in self.held.release_events(at) {
            self.e.own_post();
            let _ = self.e.platform.post_global(&ev);
        }
        self.held = Held::default();
        self.e.write_pressed(&self.held);
    }
}

/// Ends the step on every path: releases what is down, and ends the lease
/// unless a batch holds it.
struct StepGuard<'a, B: AxBackend, P: Platform, C: Clock> {
    input: Option<Input<'a, B, P, C>>,
    session: SessionId,
    done: bool,
}

impl<B: AxBackend, P: Platform, C: Clock> StepGuard<'_, B, P, C> {
    fn finish(&mut self) -> Vec<String> {
        self.done = true;
        let Some(mut inp) = self.input.take() else {
            return Vec::new();
        };
        inp.release();
        inp.e.step_over(&self.session, inp.lease)
    }
}

impl<B: AxBackend, P: Platform, C: Clock> Drop for StepGuard<'_, B, P, C> {
    fn drop(&mut self) {
        if !self.done {
            self.finish();
        }
    }
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    /// Whether a step that needs take-over can have it now (the gate is
    /// not Never and the platform can post globally): retry lines are given
    /// only then.
    pub(crate) fn takeover_available(&self) -> bool {
        self.refusals.takeover_gate() != TakeoverGate::Never && self.platform.can_post_global()
    }

    /// The gate's state in words, for `mac_context`.
    pub(crate) fn takeover_state(&self) -> &'static str {
        match (
            self.refusals.takeover_gate(),
            self.platform.can_post_global(),
        ) {
            (TakeoverGate::Never, _) => "take-over off",
            (_, false) => "take-over not available on this system",
            (TakeoverGate::AskFirst, true) => "take-over asks first",
            (TakeoverGate::Allowed, true) => "take-over on",
        }
    }

    /// Records that Familiar posted an event now (for the user-active guard).
    fn own_post(&self) {
        self.own_posts_since(self.clock.now());
    }

    /// Records that Familiar posted events from `start` until now: the
    /// background route's pid posts count as input for the HID idle counter
    /// on macOS 27.2, so the take-over that follows them must not take them
    /// for the user.
    pub(crate) fn own_posts_since(&self, start: Instant) {
        let now = self.clock.now();
        let mut p = lock(&self.takeovers.posts);
        p.push_back((start, now));
        while p.len() > 256 {
            p.pop_front();
        }
    }

    /// `Some(time since the last real input)` when the user gave input less
    /// than 0.5 s ago that is not one of Familiar's own posts.
    pub(crate) fn user_active_during(&self) -> Option<Duration> {
        let since = self.platform.since_user_input()?;
        if since >= USER_WINS {
            return None;
        }
        (!self.input_is_own(since)).then_some(since)
    }

    /// Whether the last input, `since` ago, came within 100 ms after one of
    /// Familiar's own posts (and is taken for that post).
    fn input_is_own(&self, since: Duration) -> bool {
        let now = self.clock.now();
        let Some(at) = now.checked_sub(since) else {
            return false;
        };
        let slack = Duration::from_millis(5);
        lock(&self.takeovers.posts)
            .iter()
            .any(|(from, to)| at + slack >= *from && at <= *to + OWN_POST)
    }

    fn write_pressed(&self, held: &Held) {
        let Some(path) = &self.cfg.takeover_pressed else {
            return;
        };
        if held.is_empty() {
            let _ = std::fs::remove_file(path);
            return;
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string(held) {
            let _ = std::fs::write(path, json);
        }
    }

    /// At start: the keys and buttons a take-over left down when the app
    /// last ended without cleaning up (a crash) are brought up, and the
    /// file is removed. A log line when there was something.
    pub fn recover_pressed(&self) -> Option<String> {
        let path = self.cfg.takeover_pressed.as_ref()?;
        let text = std::fs::read_to_string(path).ok()?;
        let _ = std::fs::remove_file(path);
        let held: Held = match serde_json::from_str(&text) {
            Ok(h) => h,
            Err(e) => {
                return Some(format!(
                    "take-over: {} could not be read ({e}); removed",
                    path.display()
                ));
            }
        };
        if held.is_empty() {
            return None;
        }
        let what = format!(
            "{} key(s) and {} button(s)",
            held.keys.len(),
            held.buttons.len()
        );
        if !self.platform.can_post_global() {
            return Some(format!(
                "take-over: {what} were left down when the app last ended, and this system cannot post events to bring them up"
            ));
        }
        let at = self.platform.cursor_position();
        let mut failed = 0;
        for ev in held.release_events(at) {
            if self.platform.post_global(&ev).is_err() {
                failed += 1;
            }
        }
        Some(if failed == 0 {
            format!("take-over: brought up {what} left down when the app last ended")
        } else {
            format!(
                "take-over: {what} were left down when the app last ended; {failed} release event(s) could not be posted"
            )
        })
    }

    /// The display the app's frontmost on-screen window is on.
    fn display_of(&self, app: &App) -> Option<[f64; 4]> {
        let w = self
            .platform
            .windows()
            .into_iter()
            .filter(|w| w.pid == app.key.pid && w.on_screen && w.layer == 0)
            .min_by_key(|w| w.order)?;
        let (cx, cy) = (w.bounds.x + w.bounds.w / 2.0, w.bounds.y + w.bounds.h / 2.0);
        self.platform
            .displays()
            .into_iter()
            .find(|d| d.frame.contains(cx, cy))
            .map(|d| [d.frame.x, d.frame.y, d.frame.w, d.frame.h])
    }

    fn tell_watch(&self, shown: Option<&TakeoverShown>) {
        let w = lock(&self.takeovers.watch).clone();
        if let Some(w) = w {
            w.changed(shown);
        }
    }

    pub(crate) fn set_watch(&self, watch: Arc<dyn TakeoverWatch>) {
        *lock(&self.takeovers.watch) = Some(watch);
    }

    /// Runs `f` with the real mouse and keyboard on `app`, under the gate,
    /// the guards and the lease (the module comment has the order).
    /// `what` names the step in words for a prompt; `keep_front` leaves the
    /// app in front at the end (focus and activate mean to).
    pub(crate) fn take_over<R>(
        &self,
        ctx: &CallContext,
        app: &App,
        what: &str,
        audit: &AuditFacts,
        keep_front: bool,
        f: impl FnOnce(&mut Input<'_, B, P, C>) -> Res<R>,
    ) -> Res<Took<R>> {
        let name = &app.name;
        // Refusals before the lease are background lines in the audit:
        // nothing was taken over.
        let pre = before_lease(audit);
        // The stop counter when the call began: a stop (the stop key, Pause
        // agents, quitting) while this call waits on its prompt or on the
        // lease stops it too.
        let stop_gen = self.takeovers.stops.load(Ordering::SeqCst);
        let gate = self.refusals.takeover_gate();
        if gate == TakeoverGate::Never {
            return Err(fail(
                ErrorCode::NeedsTakeover,
                format!(
                    "{what} needs the real mouse and keyboard, and take-over is off in {PRODUCT}'s settings; only the user can turn it on."
                ),
                &pre,
            ));
        }
        if !self.platform.can_post_global() {
            return Err(fail(
                ErrorCode::NeedsTakeover,
                format!(
                    "{what} needs the real mouse and keyboard, and this system cannot post them."
                ),
                &pre,
            ));
        }
        // A later step of a batch on the app the batch's lease is for goes
        // on under that lease (no guards, no prompt). Anything else (the
        // first step, a step on another app, a call of the same session
        // outside the batch or while another of its steps runs) is judged
        // like a new take-over.
        let granted = match self.claim_batch_lease(ctx, app, stop_gen) {
            Some(g) => g,
            None => {
                self.takeover_guards(app, what, &pre)?;
                if gate == TakeoverGate::AskFirst {
                    self.refusals
                        .ask_takeover(ctx, Some(&app.identity()), what)
                        .map_err(|e| Fail::new(e, pre.clone()))?;
                    // The answer was a real click or key press: wait until
                    // the user's hands are off, then judge the guards again
                    // (the front app may have changed during the prompt).
                    self.settle_after_ask(stop_gen);
                    self.stopped_since(stop_gen, &pre)?;
                    self.takeover_guards(app, what, &pre)?;
                }
                self.acquire(ctx, app, keep_front, stop_gen, &pre)?
            }
        };
        let input = Input {
            e: self,
            pid: app.key.pid,
            app: name.clone(),
            held: Held::default(),
            lease: granted.id,
            stop_gen: granted.stop_gen,
            started: granted.started,
            audit: audit.clone(),
            posted: 0,
            put: Vec::new(),
        };
        let mut guard = StepGuard {
            input: Some(input),
            session: ctx.session.clone(),
            done: false,
        };
        self.bring_to_front(app, audit)?;
        let inp = guard.input.as_mut().expect("set above");
        let value = f(inp)?;
        let notes = guard.finish();
        Ok(Took { value, notes })
    }

    /// `paused` when a stop came since `stop_gen` was read.
    fn stopped_since(&self, stop_gen: u64, audit: &AuditFacts) -> Res<()> {
        if self.takeovers.stops.load(Ordering::SeqCst) == stop_gen {
            return Ok(());
        }
        Err(fail(
            ErrorCode::Paused,
            "the user stopped take-overs (Control-Option-Command-period or Pause agents) before this one began; nothing was moved.".into(),
            audit,
        ))
    }

    /// After an AskFirst answer: waits (on the Clock, up to
    /// [`SETTLE_AFTER_ASK`]) until the user has given no input for the
    /// setting's idle time, so the click on Allow is not taken for the user
    /// taking the mouse back. Returns early on a stop; the guards that
    /// follow refuse when the user is still active.
    fn settle_after_ask(&self, stop_gen: u64) {
        let need = self.idle_needed();
        let start = self.clock.now();
        loop {
            let Some(since) = self.platform.since_user_input() else {
                return;
            };
            if since >= need || self.input_is_own(since) {
                return;
            }
            if self.takeovers.stops.load(Ordering::SeqCst) != stop_gen {
                return;
            }
            let waited = self.clock.now().saturating_duration_since(start);
            if waited >= SETTLE_AFTER_ASK {
                return;
            }
            let left = (need - since).min(SETTLE_AFTER_ASK - waited);
            self.clock
                .sleep(left.clamp(LEASE_POLL, Duration::from_millis(250)));
        }
    }

    /// The idle time the guards ask for: the activation setting's, at
    /// least 0.5 s.
    fn idle_needed(&self) -> Duration {
        Duration::from_millis(self.refusals.activation().user_idle_ms).max(USER_WINS)
    }

    /// A later step of a batch: the session's batch holds the lease for
    /// this same app, no step runs under it now and nothing stopped it.
    /// Marks it running.
    fn claim_batch_lease(&self, ctx: &CallContext, app: &App, stop_gen: u64) -> Option<Granted> {
        if !lock(&self.takeovers.batches).contains(&ctx.session) {
            return None;
        }
        let stops = self.takeovers.stops.load(Ordering::SeqCst);
        let mut g = lock(&self.takeovers.lease);
        let l = g.as_mut()?;
        if l.session != ctx.session
            || l.running
            || l.app.key != app.key
            || l.stop_gen != stops
            || stop_gen != stops
        {
            return None;
        }
        l.running = true;
        Some(Granted {
            id: l.id,
            stop_gen: l.stop_gen,
            started: l.started,
        })
    }

    /// Step 2 of the order: nothing moves while one of these holds.
    fn takeover_guards(&self, app: &App, what: &str, audit: &AuditFacts) -> Res<()> {
        if self.platform.secure_input() != fm_ax_api::SecureInput::Off {
            return Err(fail(
                ErrorCode::SecureInputActive,
                format!(
                    "secure input is on (a password prompt or the lock screen holds the keyboard), so {PRODUCT} did not take over the mouse and keyboard for {what}."
                ),
                audit,
            ));
        }
        if let Some(front) = self
            .platform
            .frontmost_pid()
            .filter(|p| *p != app.key.pid)
            .and_then(|p| self.app_by_pid(p))
            && self.app_refusal(&front).is_some()
        {
            return Err(fail(
                ErrorCode::NeedsForeground,
                format!(
                    "{} is in front, and {PRODUCT} never takes over while it is (it may be asking for a password).",
                    front.name
                ),
                audit,
            ));
        }
        let Some(mut idle) = self.platform.since_user_input() else {
            return Err(fail(
                ErrorCode::NeedsTakeover,
                format!(
                    "{PRODUCT} cannot tell whether the user is using the Mac, so it does not take over the mouse and keyboard for {what}."
                ),
                audit,
            ));
        };
        let need = self.idle_needed();
        if idle < need && self.input_is_own(idle) {
            // The last input was one of Familiar's own posts (an earlier
            // step of the batch): the user has not touched anything since.
            idle = need;
        }
        if idle < need {
            return Err(fail(
                ErrorCode::UserActive,
                format!(
                    "the user is using the mouse or keyboard (last input {} ago), so {PRODUCT} did not take them over for {what}; it does that only after {} without input. Nothing was moved.",
                    secs(idle),
                    fm_proto::results::seconds(need)
                ),
                audit,
            ));
        }
        Ok(())
    }

    /// Step 4: takes the lease, or waits for it up to the wait; in a batch
    /// of this session whose lease no step uses now, moves that lease to
    /// `app`. Shows the indicator. A stop since `stop_gen` (the call's
    /// start) answers `paused`, also while waiting.
    fn acquire(
        &self,
        ctx: &CallContext,
        app: &App,
        keep_front: bool,
        stop_gen: u64,
        audit: &AuditFacts,
    ) -> Res<Granted> {
        let start = self.clock.now();
        loop {
            self.stopped_since(stop_gen, audit)?;
            let in_batch = lock(&self.takeovers.batches).contains(&ctx.session);
            let mut changed = None;
            let got = {
                let mut g = lock(&self.takeovers.lease);
                match g.as_mut() {
                    None => {
                        let prev = self
                            .platform
                            .frontmost_pid()
                            .filter(|p| *p != app.key.pid)
                            .and_then(|p| self.app_by_pid(p));
                        let was_hidden = self
                            .platform
                            .running_apps()
                            .iter()
                            .any(|a| a.pid == app.key.pid && a.hidden);
                        let shown = TakeoverShown {
                            session: ctx.session.clone(),
                            client: ctx.client.display_name.clone(),
                            app: app.name.clone(),
                            display: self.display_of(app),
                        };
                        let id = self.takeovers.lease_ids.fetch_add(1, Ordering::SeqCst) + 1;
                        let started = self.clock.now();
                        changed = Some(shown.clone());
                        *g = Some(Lease {
                            id,
                            session: ctx.session.clone(),
                            app: app.clone(),
                            started,
                            stop_gen,
                            prev,
                            was_hidden,
                            cursor: self.platform.cursor_position(),
                            keep_front,
                            running: true,
                            shown,
                        });
                        Some(Granted {
                            id,
                            stop_gen,
                            started,
                        })
                    }
                    Some(l)
                        if l.session == ctx.session
                            && in_batch
                            && !l.running
                            && l.stop_gen == stop_gen =>
                    {
                        if l.app.key != app.key {
                            l.app = app.clone();
                            l.shown.app = app.name.clone();
                            l.shown.display = self.display_of(app);
                            changed = Some(l.shown.clone());
                        }
                        l.keep_front |= keep_front;
                        l.running = true;
                        Some(Granted {
                            id: l.id,
                            stop_gen: l.stop_gen,
                            started: l.started,
                        })
                    }
                    Some(_) => None,
                }
            };
            if let Some(granted) = got {
                if let Some(shown) = changed {
                    self.tell_watch(Some(&shown));
                    // The indicator shows before the first event.
                    self.clock.sleep(self.cfg.takeover_show);
                }
                return Ok(granted);
            }
            if self.clock.now().saturating_duration_since(start) >= self.cfg.takeover_wait {
                let (who, on, same) = lock(&self.takeovers.lease)
                    .as_ref()
                    .map(|l| {
                        (
                            l.shown.client.clone(),
                            l.app.name.clone(),
                            l.session == ctx.session,
                        )
                    })
                    .unwrap_or_default();
                let holder = if same {
                    "another call of this same session".to_string()
                } else {
                    format!("another agent session ({who})")
                };
                return Err(fail(
                    ErrorCode::TakeoverBusy,
                    format!(
                        "{holder} holds the take-over lease (the mouse and keyboard, in {on}); this one waited {} for it.",
                        fm_proto::results::seconds(self.cfg.takeover_wait)
                    ),
                    audit,
                ));
            }
            self.clock.sleep(LEASE_POLL);
        }
    }

    /// Step 6: the target app in front, or `needs_foreground`.
    fn bring_to_front(&self, app: &App, audit: &AuditFacts) -> Res<()> {
        if self.platform.frontmost_pid() == Some(app.key.pid) {
            return Ok(());
        }
        if self.make_front(app, true) == Front::Yes {
            return Ok(());
        }
        Err(fail(
            ErrorCode::NeedsForeground,
            format!(
                "{PRODUCT} took over the mouse and keyboard to bring {} to the front, but macOS did not bring it forward, so nothing was sent.",
                app.name
            ),
            audit,
        ))
    }

    /// A step under the lease is over: the lease ends unless a batch of the
    /// session holds it. Only the step's own lease (`id`) is touched. The
    /// notes for the result.
    fn step_over(&self, session: &SessionId, id: u64) -> Vec<String> {
        let in_batch = lock(&self.takeovers.batches).contains(session);
        let lease = {
            let mut g = lock(&self.takeovers.lease);
            match g.as_mut() {
                Some(l) if &l.session == session && l.id == id => {
                    l.running = false;
                    if in_batch && l.stop_gen == self.takeovers.stops.load(Ordering::SeqCst) {
                        return vec![format!(
                            "Note: the take-over of {} stays on until the batch ends.",
                            l.app.name
                        )];
                    }
                    g.take()
                }
                _ => None,
            }
        };
        match lease {
            Some(l) => self.end_lease(l),
            None => Vec::new(),
        }
    }

    /// Ends a lease: the front and the cursor go back (unless the user is
    /// active, the user switched apps, or the setting is off), and the
    /// indicator goes.
    fn end_lease(&self, l: Lease) -> Vec<String> {
        let name = l.app.name.clone();
        let restore = self.refusals.restore_after_takeover();
        let active = self.user_active_during();
        let mut parts: Vec<String> = Vec::new();
        if restore && !l.keep_front {
            if let Some(prev) = &l.prev {
                let now = self.platform.frontmost_pid();
                if now != Some(l.app.key.pid) {
                    let other = now
                        .and_then(|p| self.app_by_pid(p))
                        .map(|a| a.name)
                        .unwrap_or_else(|| "another app".into());
                    parts.push(format!(
                        "{other} came to the front meanwhile, so focus was left there"
                    ));
                } else if !self.alive(&prev.key) {
                    parts.push(format!(
                        "{} has quit since, so {name} stays in front",
                        prev.name
                    ));
                } else if active.is_some() {
                    parts.push(format!(
                        "the user is using the Mac, so focus was left on {name} rather than switched back to {} under their hands",
                        prev.name
                    ));
                } else if self.make_front(prev, self.app_refusal(prev).is_none()) == Front::Yes {
                    let hidden = if l.was_hidden && self.platform.hide(l.app.key.pid).is_ok() {
                        format!(", and {name} was hidden again")
                    } else {
                        String::new()
                    };
                    parts.push(format!("gave the front back to {}{hidden}", prev.name));
                } else {
                    parts.push(format!(
                        "could not give the front back to {}: macOS did not bring it back",
                        prev.name
                    ));
                }
            }
        } else if l.keep_front && l.prev.is_some() {
            parts.push(format!("{name} stays in front, as asked"));
        }
        if restore && let Some((x, y)) = l.cursor {
            let moved = self
                .platform
                .cursor_position()
                .is_some_and(|(cx, cy)| (cx - x).abs() > 0.5 || (cy - y).abs() > 0.5);
            if moved {
                if active.is_some() {
                    parts
                        .push("the cursor was left where it is, since the user is using it".into());
                } else if self.platform.warp_cursor(x, y).is_ok() {
                    parts.push("put the cursor back".into());
                }
            }
        }
        self.tell_watch(None);
        let mut note =
            format!("Note: {PRODUCT} took over the mouse and keyboard in {name} for this step");
        if parts.is_empty() {
            note.push('.');
        } else {
            note.push_str(&format!(", then {}.", parts.join(", and ")));
        }
        vec![note]
    }

    /// The stop key, Pause agents or quitting: the running step stops
    /// before its next event; a lease no step uses now ends at once.
    pub(crate) fn stop_all_takeovers(&self) {
        self.takeovers.stops.fetch_add(1, Ordering::SeqCst);
        let idle = {
            let mut g = lock(&self.takeovers.lease);
            if g.as_ref().is_some_and(|l| !l.running) {
                g.take()
            } else {
                None
            }
        };
        if let Some(l) = idle {
            self.end_lease(l);
        }
    }

    pub(crate) fn batch_begins(&self, session: &SessionId) {
        lock(&self.takeovers.batches).insert(session.clone());
    }

    /// The batch is over: a lease it held ends.
    pub(crate) fn batch_ends(&self, session: &SessionId) {
        lock(&self.takeovers.batches).remove(session);
        let lease = {
            let mut g = lock(&self.takeovers.lease);
            if g.as_ref()
                .is_some_and(|l| &l.session == session && !l.running)
            {
                g.take()
            } else {
                None
            }
        };
        if let Some(l) = lease {
            self.end_lease(l);
        }
    }

    /// The session ended: whatever it held ends with it.
    pub(crate) fn takeover_session_ended(&self, session: &SessionId) {
        self.batch_ends(session);
    }

    /// Whether `session` holds the lease now (tests, the indicator).
    pub fn takeover_holder(&self) -> Option<SessionId> {
        lock(&self.takeovers.lease)
            .as_ref()
            .map(|l| l.session.clone())
    }

    /// Takes the lease for `session` without a step (tests: another session
    /// holding it). Not for the app.
    #[doc(hidden)]
    pub fn hold_takeover_for_test(&self, session: &SessionId, app_name: &str) {
        let pid = self
            .platform
            .running_apps()
            .into_iter()
            .find(|a| a.name == app_name)
            .map(|a| App::from_running(&a));
        if let Some(app) = pid {
            let id = self.takeovers.lease_ids.fetch_add(1, Ordering::SeqCst) + 1;
            *lock(&self.takeovers.lease) = Some(Lease {
                id,
                session: session.clone(),
                shown: TakeoverShown {
                    session: session.clone(),
                    client: "another agent".into(),
                    app: app.name.clone(),
                    display: None,
                },
                app,
                started: self.clock.now(),
                stop_gen: self.takeovers.stops.load(Ordering::SeqCst),
                prev: None,
                was_hidden: false,
                cursor: None,
                keep_front: false,
                running: true,
            });
        }
    }
}
