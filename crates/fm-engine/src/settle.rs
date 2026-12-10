//! Settling on AX notifications (M2, DESIGN 6.2 and 19.2 "Observer").
//!
//! Each app (pid plus start time) gets one [`Subscription`] to
//! [`SETTLE_NOTIFICATIONS`], made lazily on the app's worker. It lives as
//! long as that worker: a thread-local guard on the worker drops it when the
//! worker idles out, and it is also dropped once the app is no longer
//! running. An app whose backend cannot subscribe at all (`NotImplemented`,
//! or Accessibility off) is remembered as unobserved until its worker exits;
//! any other failure (the app still launching or busy, a timeout) is tried
//! again `RETRY` later. Meanwhile the app is polled exactly as in M1.
//!
//! Calls never take events from each other: the subscription's queue is
//! moved into a short list of recent notifications with sequence numbers,
//! and each call reads it through its own [`Mark`], which sees only what
//! came after the mark was made.
//!
//! - [`Settler`] paces the verdict checks after an action: one check at
//!   once, then, once a notification has arrived, the next check waits
//!   until none has come for `settle_quiet`; without notifications the
//!   window is still checked every `poll`, and nothing runs past
//!   `verify_window`. Its mark is made with the before snapshot, so what
//!   the app sent before the action does not count.
//! - [`Engine::wake`] paces `mac_wait_for`: it returns at the first
//!   notification, then for notifications at most once per `poll`, so a
//!   busy app is read no more often than when it is polled; it also returns
//!   at a given time, or when the call is cancelled.
//!
//! Everything waits on the Clock in steps of `settle_tick`, so FakeClock
//! tests never sleep.

use std::any::Any;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use fm_ax_api::observe::{SETTLE_NOTIFICATIONS, Subscription};
use fm_ax_api::{AxBackend, AxErr, Clock, Platform};

use crate::Engine;
use crate::refs::AppKey;

/// How long after a failed subscribe (other than "cannot be observed at
/// all") the next call tries again.
pub(crate) const RETRY: Duration = Duration::from_secs(2);

/// How many recent notifications a watch keeps for its readers.
const RECENT: usize = 64;

/// One app's notifications, as its readers see them.
struct Feed<E> {
    sub: Subscription<E>,
    /// How many notifications have been moved out of `sub` so far.
    seq: u64,
    /// The latest of them: sequence number, name, when it was moved.
    recent: VecDeque<(u64, &'static str, Instant)>,
}

/// One app's subscription, shared by the calls that watch it.
pub(crate) struct Watch<E>(Arc<Mutex<Feed<E>>>);

impl<E> Clone for Watch<E> {
    fn clone(&self) -> Self {
        Watch(self.0.clone())
    }
}

impl<E> Watch<E> {
    fn new(sub: Subscription<E>) -> Self {
        Watch(Arc::new(Mutex::new(Feed {
            sub,
            seq: 0,
            recent: VecDeque::new(),
        })))
    }

    /// The feed with everything the backend queued moved in, seen at `now`.
    fn pumped(&self, now: Instant) -> MutexGuard<'_, Feed<E>> {
        let mut f = self.0.lock().unwrap_or_else(|p| p.into_inner());
        for e in f.sub.drain() {
            f.seq += 1;
            let seq = f.seq;
            f.recent.push_back((seq, e.notification, now));
            if f.recent.len() > RECENT {
                f.recent.pop_front();
            }
        }
        f
    }

    /// A reader that sees only what comes after `now`.
    pub fn mark(&self, now: Instant) -> Mark<E> {
        let seq = self.pumped(now).seq;
        Mark {
            watch: self.clone(),
            seq,
            woke: None,
        }
    }
}

/// One call's place in an app's notifications; see [`Watch::mark`].
pub(crate) struct Mark<E> {
    watch: Watch<E>,
    seq: u64,
    /// When [`Engine::wake`] last returned for a notification on it.
    woke: Option<Instant>,
}

impl<E> Clone for Mark<E> {
    fn clone(&self) -> Self {
        Mark {
            watch: self.watch.clone(),
            seq: self.seq,
            woke: self.woke,
        }
    }
}

impl<E> std::fmt::Debug for Mark<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mark").field("seq", &self.seq).finish()
    }
}

impl<E> Mark<E> {
    /// What came since this mark last asked: the first notification's name
    /// and when the latest was seen. Moves the mark past them.
    pub fn news(&mut self, now: Instant) -> Option<(&'static str, Instant)> {
        let f = self.watch.pumped(now);
        if f.seq == self.seq {
            return None;
        }
        let after = self.seq;
        self.seq = f.seq;
        // A mark older than the list gets its oldest entry as the first.
        let first = f
            .recent
            .iter()
            .find(|(s, _, _)| *s > after)
            .or(f.recent.front())?;
        let latest = f.recent.back()?;
        Some((first.1, latest.2))
    }
}

enum Slot<E> {
    Live(Watch<E>),
    /// The app cannot be observed; it is polled until its worker exits.
    Unobserved,
    /// Subscribing failed at this time; tried again `RETRY` later.
    Failed(Instant),
}

/// Each slot with the generation of the attempt that made it, so a worker
/// that exits late cannot evict a newer worker's slot.
type Table<E> = HashMap<AppKey, (u64, Slot<E>)>;

/// Every app's subscription.
pub(crate) struct Observers<E> {
    map: Arc<Mutex<Table<E>>>,
    next_gen: AtomicU64,
}

impl<E> Default for Observers<E> {
    fn default() -> Self {
        Observers {
            map: Arc::new(Mutex::new(HashMap::new())),
            next_gen: AtomicU64::new(1),
        }
    }
}

/// What the table says about one app.
enum Seen<E> {
    Live(Watch<E>),
    /// Unobserved, or failed too recently to try again.
    No,
    /// Nothing yet, or a failure old enough to retry (with its generation).
    Try(Option<u64>),
}

impl<E> Observers<E> {
    fn lock(&self) -> MutexGuard<'_, Table<E>> {
        self.map.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn seen(&self, app: &AppKey, now: Instant) -> Seen<E> {
        match self.lock().get(app) {
            None => Seen::Try(None),
            Some((_, Slot::Live(w))) => Seen::Live(w.clone()),
            Some((_, Slot::Unobserved)) => Seen::No,
            Some((g, Slot::Failed(at))) => {
                if now.saturating_duration_since(*at) >= RETRY {
                    Seen::Try(Some(*g))
                } else {
                    Seen::No
                }
            }
        }
    }

    /// How many apps have a live subscription (tests).
    #[cfg(test)]
    pub fn live(&self) -> usize {
        self.lock()
            .values()
            .filter(|(_, s)| matches!(s, Slot::Live(_)))
            .count()
    }
}

thread_local! {
    /// Guards that run when this thread (an app worker) exits.
    static ON_EXIT: RefCell<Vec<Box<dyn Any>>> = const { RefCell::new(Vec::new()) };
}

/// Drops an app's slot when the worker that made it exits (idle or app gone).
struct Evict<E: 'static> {
    map: Weak<Mutex<Table<E>>>,
    key: AppKey,
    generation: u64,
}

impl<E: 'static> Drop for Evict<E> {
    fn drop(&mut self) {
        if let Some(m) = self.map.upgrade() {
            let slot = {
                let mut t = m.lock().unwrap_or_else(|p| p.into_inner());
                match t.get(&self.key) {
                    Some((g, _)) if *g == self.generation => t.remove(&self.key),
                    _ => None,
                }
            };
            // Dropped unlocked: the subscription's guard may message the app.
            drop(slot);
        }
    }
}

/// True for the errors that mean the app cannot be observed at all, as
/// opposed to not now.
fn never(e: &AxErr) -> bool {
    matches!(e, AxErr::NotImplemented | AxErr::ApiDisabled)
}

/// What a verdict check follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Check {
    /// A poll: right after the action, or `poll` after the last check. A
    /// change found here gets one more read, as in M1.
    Poll,
    /// Notifications arrived (the first one named) and then went quiet for
    /// `settle_quiet`.
    Settled(&'static str),
}

/// How [`Engine::wake`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Woke {
    /// Notifications arrived: the first one, and when the latest was seen.
    Event(&'static str, Instant),
    /// The time asked for came.
    Time,
    /// `stop` said so.
    Stopped,
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    /// The app's subscription, made on its worker the first time. `None`
    /// when the app cannot be observed now (the caller polls).
    pub(crate) fn observe(&self, app: &AppKey) -> Option<Watch<B::El>> {
        // Apps that exited lose their slot (dropped unlocked).
        let gone: Vec<(u64, Slot<B::El>)> = {
            let mut m = self.observers.lock();
            let dead: Vec<AppKey> = m.keys().filter(|k| !self.alive(k)).copied().collect();
            dead.iter().filter_map(|k| m.remove(k)).collect()
        };
        drop(gone);
        let seen_gen = match self.observers.seen(app, self.clock.now()) {
            Seen::Live(w) => return Some(w),
            Seen::No => return None,
            Seen::Try(g) => g,
        };
        let generation = self.observers.next_gen.fetch_add(1, Ordering::Relaxed);
        let weak = Arc::downgrade(&self.observers.map);
        let key = *app;
        let made = self.ax(app, "the app", move |b, _| {
            let r = b.subscribe(key.pid, SETTLE_NOTIFICATIONS);
            // Runs on the app's worker, so the slot goes when the worker
            // does. A failure that is tried again needs no guard.
            if r.as_ref().err().is_none_or(never) {
                ON_EXIT.with(|v| {
                    v.borrow_mut().push(Box::new(Evict::<B::El> {
                        map: weak,
                        key,
                        generation,
                    }));
                });
            }
            r
        });
        let slot = match made {
            Ok(Ok(sub)) => Slot::Live(Watch::new(sub)),
            Ok(Err(e)) if never(&e) => Slot::Unobserved,
            _ => Slot::Failed(self.clock.now()),
        };
        let mut m = self.observers.lock();
        let theirs = match m.get(app) {
            Some((g, Slot::Live(w))) if Some(*g) != seen_gen => Some(w.clone()),
            _ => None,
        };
        if let Some(w) = theirs {
            // Another call subscribed meanwhile: keep theirs, drop ours unlocked.
            drop(m);
            drop(slot);
            return Some(w);
        }
        let out = match &slot {
            Slot::Live(w) => Some(w.clone()),
            _ => None,
        };
        let old = m.insert(*app, (generation, slot));
        drop(m);
        drop(old);
        out
    }

    /// A mark on the app's notifications from now, made with an action's
    /// before snapshot; `None` when the app cannot be observed now.
    pub(crate) fn mark(&self, app: &AppKey) -> Option<Mark<B::El>> {
        self.observe(app).map(|w| w.mark(self.clock.now()))
    }

    /// Paces the verdict checks after an action, from now. `mark` is the
    /// one made with the before snapshot (`None`: polled as in M1).
    pub(crate) fn settler(&self, mark: Option<Mark<B::El>>) -> Settler<'_, B, P, C> {
        let start = self.clock.now();
        Settler {
            e: self,
            mark,
            start,
            last_check: None,
            pending: None,
        }
    }

    /// Waits on the Clock until a notification arrives on `mark`, `until`
    /// comes, or `stop` returns true (asked every tick), whichever is
    /// first, but at least one tick. The first notification wakes it at
    /// once; after that it wakes for notifications at most once per `poll`
    /// (a busy app is read no more often than it is polled), and what came
    /// meanwhile wakes it at `until` at the latest. Without a mark it is
    /// one plain sleep until `until`, as in M1.
    pub(crate) fn wake(
        &self,
        mark: Option<&mut Mark<B::El>>,
        until: Instant,
        stop: impl Fn() -> bool,
    ) -> Woke {
        let Some(m) = mark else {
            let now = self.clock.now();
            self.clock.sleep(until.saturating_duration_since(now));
            return Woke::Time;
        };
        let cfg = &self.cfg;
        // Woken for notifications no sooner than this.
        let allowed = m.woke.map(|t| t + cfg.poll);
        // The first notification so far, and when the latest was seen.
        let mut got: Option<(&'static str, Instant)> = None;
        loop {
            let now = self.clock.now();
            let due = match (got, allowed) {
                (Some(_), Some(a)) => a.min(until),
                _ => until,
            };
            self.clock.sleep(
                cfg.settle_tick
                    .min(due.saturating_duration_since(now))
                    .max(Duration::from_millis(1)),
            );
            let now = self.clock.now();
            if let Some((n, at)) = m.news(now) {
                got = Some((got.map_or(n, |(f, _)| f), at));
            }
            if stop() {
                return Woke::Stopped;
            }
            if let Some((n, at)) = got
                && (allowed.is_none_or(|a| now >= a) || now >= until)
            {
                m.woke = Some(now);
                return Woke::Event(n, at);
            }
            if now >= until {
                return Woke::Time;
            }
        }
    }
}

/// Paces verdict checks; see [`Engine::settler`].
pub(crate) struct Settler<'e, B: AxBackend, P: Platform, C: Clock> {
    e: &'e Engine<B, P, C>,
    mark: Option<Mark<B::El>>,
    start: Instant,
    /// When the window was last checked (`None`: not yet).
    last_check: Option<Instant>,
    /// The first notification since the last check, and when the latest came.
    pending: Option<(&'static str, Instant)>,
}

impl<B: AxBackend, P: Platform, C: Clock> Settler<'_, B, P, C> {
    /// True when checks are paced by notifications.
    pub fn observed(&self) -> bool {
        self.mark.is_some()
    }

    /// Notes what came since the last look.
    fn take_news(&mut self, now: Instant) {
        if let Some((n, at)) = self.mark.as_mut().and_then(|m| m.news(now)) {
            let first = self.pending.map_or(n, |(f, _)| f);
            self.pending = Some((first, at));
        }
    }

    /// Waits until the window should be checked again. `None` once
    /// `verify_window` has passed and the last check came at or after it.
    ///
    /// Unobserved, this is M1's loop: check at once, then every `poll`, with
    /// the last check at the first poll at or past `verify_window`.
    /// Observed, the first check is at once too; then a check comes
    /// `settle_quiet` after the last of a burst of notifications, else
    /// `poll` after the last check, and one last check at `verify_window`.
    pub fn next(&mut self) -> Option<Check> {
        let e = self.e;
        let (cfg, clock) = (&e.cfg, &e.clock);
        let deadline = self.start + cfg.verify_window;
        if self.mark.is_none() {
            if self.last_check.is_some() {
                if clock.now().saturating_duration_since(self.start) >= cfg.verify_window {
                    return None;
                }
                clock.sleep(cfg.poll);
            }
            self.last_check = Some(clock.now());
            return Some(Check::Poll);
        }
        if self.last_check.is_none() {
            // A change that sends no notification is seen at once, as in M1.
            let now = clock.now();
            self.take_news(now);
            self.last_check = Some(now);
            return Some(Check::Poll);
        }
        loop {
            let now = clock.now();
            self.take_news(now);
            let last = self.last_check.unwrap_or(self.start);
            let mut due = vec![last + cfg.poll, deadline];
            if let Some((first, at)) = self.pending {
                if now.saturating_duration_since(at) >= cfg.settle_quiet {
                    self.pending = None;
                    self.last_check = Some(now);
                    return Some(Check::Settled(first));
                }
                due.push(at + cfg.settle_quiet);
            }
            if now >= deadline && self.last_check.is_some_and(|l| l >= deadline) {
                return None;
            }
            if now.saturating_duration_since(last) >= cfg.poll || now >= deadline {
                self.pending = None;
                self.last_check = Some(now);
                return Some(Check::Poll);
            }
            let next = due.into_iter().min().unwrap_or(deadline);
            clock.sleep(
                cfg.settle_tick
                    .min(next.saturating_duration_since(now))
                    .max(Duration::from_millis(1)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EngineConfig;
    use fm_ax_api::fake::{FakeAx, FakeClock, FakePlatform};
    use fm_ax_api::names::notification as n;
    use fm_ax_api::snapshot::{SnapNode, Snapshot, SnapshotApp};
    use fm_proto::policy::RefusedRules;
    use std::time::Duration;

    const PID: i32 = 77;
    const KEY: AppKey = AppKey { pid: PID, start: 5 };

    fn setup(
        observable: bool,
        cfg: EngineConfig,
    ) -> (
        Arc<FakeAx>,
        Arc<FakePlatform>,
        Engine<FakeAx, FakePlatform, FakeClock>,
    ) {
        let ax = Arc::new(FakeAx::new());
        ax.set_observable(observable);
        let app = SnapshotApp {
            pid: PID,
            bundle_id: Some("com.example.t".into()),
            name: "T".into(),
        };
        ax.load(Snapshot {
            app: app.clone(),
            root: SnapNode::new(1, "AXApplication").child(SnapNode::new(2, "AXWindow")),
        })
        .unwrap();
        let p = Arc::new(FakePlatform::new());
        p.add_app(FakePlatform::app_for(&app, 5));
        let e = Engine::with_config(
            ax.clone(),
            p.clone(),
            ax.clock(),
            Arc::new(RefusedRules::defaults()),
            cfg,
        );
        (ax, p, e)
    }

    fn ms(e: &Engine<FakeAx, FakePlatform, FakeClock>, t0: Instant) -> u128 {
        e.clock.now().duration_since(t0).as_millis()
    }

    #[test]
    fn one_subscription_per_app_and_none_when_unobservable() {
        let (ax, _, e) = setup(true, EngineConfig::default());
        assert!(e.observe(&KEY).is_some());
        assert!(e.observe(&KEY).is_some());
        assert_eq!(e.observers.live(), 1);
        assert_eq!(ax.subscribes(), 1);
        // Cannot be observed at all: asked once, then polled.
        let (ax, _, e) = setup(false, EngineConfig::default());
        assert!(e.observe(&KEY).is_none());
        ax.clock().advance(RETRY * 5);
        assert!(e.observe(&KEY).is_none());
        assert_eq!(e.observers.live(), 0);
        assert_eq!(ax.subscribes(), 1);
    }

    #[test]
    fn a_transient_subscribe_failure_is_tried_again_after_a_pause() {
        for err in [AxErr::CannotComplete, AxErr::Failure(-25200)] {
            let (ax, _, e) = setup(true, EngineConfig::default());
            ax.fail_subscribe(Some(err));
            assert!(e.observe(&KEY).is_none());
            // Not again at once: the app is polled meanwhile.
            ax.fail_subscribe(None);
            assert!(e.observe(&KEY).is_none());
            assert_eq!(ax.subscribes(), 1);
            ax.clock().advance(RETRY);
            assert!(e.observe(&KEY).is_some(), "{err:?}");
            assert_eq!(ax.subscribes(), 2);
            assert_eq!(e.observers.live(), 1);
        }
        // Accessibility off is not transient.
        let (ax, _, e) = setup(true, EngineConfig::default());
        ax.fail_subscribe(Some(AxErr::ApiDisabled));
        assert!(e.observe(&KEY).is_none());
        ax.fail_subscribe(None);
        ax.clock().advance(RETRY * 5);
        assert!(e.observe(&KEY).is_none());
        assert_eq!(ax.subscribes(), 1);
    }

    #[test]
    fn a_subscribe_that_times_out_is_tried_again() {
        let cfg = EngineConfig {
            ax_deadline: Duration::from_millis(30),
            ..EngineConfig::default()
        };
        let (ax, _, e) = setup(true, cfg);
        // Hold the worker past the deadline with a slow job ahead of it.
        let slow = e.ax_submit(&KEY, |_, _| std::thread::sleep(Duration::from_millis(200)));
        assert!(e.observe(&KEY).is_none());
        let _ = slow.wait_for(Duration::from_secs(5), "slow");
        ax.clock().advance(RETRY);
        assert!(e.observe(&KEY).is_some());
        assert_eq!(e.observers.live(), 1);
    }

    #[test]
    fn the_subscription_goes_when_the_app_exits() {
        let (ax, p, e) = setup(true, EngineConfig::default());
        let mut m = e.mark(&KEY).unwrap();
        ax.emit(2, n::AXValueChanged);
        assert_eq!(m.news(e.clock.now()).map(|x| x.0), Some(n::AXValueChanged));
        p.remove_app(PID);
        assert!(e.observe(&AppKey { pid: 1, start: 1 }).is_none());
        assert_eq!(e.observers.live(), 0);
    }

    #[test]
    fn the_subscription_goes_when_the_worker_idles_out() {
        let cfg = EngineConfig {
            worker_idle: Duration::from_millis(2),
            ..EngineConfig::default()
        };
        let (ax, _, e) = setup(true, cfg);
        assert!(e.observe(&KEY).is_some());
        for _ in 0..400 {
            if e.observers.live() == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(e.observers.live(), 0);
        // A new worker subscribes again.
        assert!(e.observe(&KEY).is_some());
        assert_eq!(ax.subscribes(), 2);
    }

    #[test]
    fn each_reader_sees_every_notification_after_its_mark() {
        let (ax, _, e) = setup(true, EngineConfig::default());
        let now = e.clock.now();
        let mut a = e.mark(&KEY).unwrap();
        ax.emit(2, n::AXCreated);
        let mut b = e.mark(&KEY).unwrap();
        ax.emit(2, n::AXValueChanged);
        // `a` reading first takes nothing from `b`.
        assert_eq!(a.news(now).map(|x| x.0), Some(n::AXCreated));
        assert_eq!(b.news(now).map(|x| x.0), Some(n::AXValueChanged));
        assert_eq!(a.news(now), None);
        assert_eq!(b.news(now), None);
        // A reader far behind still hears that something came.
        let mut c = e.mark(&KEY).unwrap();
        for _ in 0..(RECENT * 3) {
            ax.emit(2, n::AXLayoutChanged);
        }
        assert_eq!(c.news(now).map(|x| x.0), Some(n::AXLayoutChanged));
    }

    #[test]
    fn unobserved_settling_is_m1_polling() {
        let (_, _, e) = setup(false, EngineConfig::default());
        let t0 = e.clock.now();
        let mut s = e.settler(e.mark(&KEY));
        let mut at = Vec::new();
        while let Some(c) = s.next() {
            assert_eq!(c, Check::Poll);
            at.push(ms(&e, t0));
        }
        assert_eq!(at, vec![0, 250, 500, 750, 1000, 1250, 1500]);
    }

    #[test]
    fn observed_settling_checks_at_once_then_waits_for_quiet_then_polls() {
        let (ax, _, e) = setup(true, EngineConfig::default());
        let mark = e.mark(&KEY);
        let t0 = e.clock.now();
        let mut s = e.settler(mark);
        ax.emit(2, n::AXCreated);
        ax.emit(2, n::AXLayoutChanged);
        assert_eq!(s.next(), Some(Check::Poll));
        assert_eq!(ms(&e, t0), 0);
        assert_eq!(s.next(), Some(Check::Settled(n::AXCreated)));
        assert_eq!(ms(&e, t0), 150);
        // No more events: polls every 250 ms from the last check, then the end.
        let mut at = Vec::new();
        while let Some(c) = s.next() {
            assert_eq!(c, Check::Poll);
            at.push(ms(&e, t0));
        }
        assert_eq!(at, vec![400, 650, 900, 1150, 1400, 1500]);
    }

    #[test]
    fn observed_settling_without_notifications_is_as_quick_as_m1() {
        let (_, _, e) = setup(true, EngineConfig::default());
        let t0 = e.clock.now();
        let mut s = e.settler(e.mark(&KEY));
        assert_eq!(s.next(), Some(Check::Poll));
        assert_eq!(ms(&e, t0), 0);
        assert_eq!(s.next(), Some(Check::Poll));
        assert_eq!(ms(&e, t0), 250);
    }

    #[test]
    fn notifications_before_the_mark_do_not_pace_the_action() {
        let (ax, _, e) = setup(true, EngineConfig::default());
        e.observe(&KEY).unwrap();
        // Sent between calls, long before the action.
        ax.emit(2, n::AXValueChanged);
        e.clock.advance(Duration::from_secs(10));
        let mark = e.mark(&KEY);
        let t0 = e.clock.now();
        let mut s = e.settler(mark);
        assert_eq!(s.next(), Some(Check::Poll));
        // Nothing since the mark: the next check is a poll, not a settle.
        assert_eq!(s.next(), Some(Check::Poll));
        assert_eq!(ms(&e, t0), 250);
    }

    #[test]
    fn a_wait_and_an_action_on_one_app_both_hear_its_notifications() {
        let (ax, _, e) = setup(true, EngineConfig::default());
        let mut wait = e.mark(&KEY).unwrap();
        let mut s = e.settler(e.mark(&KEY));
        assert_eq!(s.next(), Some(Check::Poll));
        ax.emit(2, n::AXSheetCreated);
        // The action's settler reads first; the wait still hears it.
        assert_eq!(s.next(), Some(Check::Settled(n::AXSheetCreated)));
        let until = e.clock.now() + Duration::from_secs(1);
        assert!(matches!(
            e.wake(Some(&mut wait), until, || false),
            Woke::Event(n::AXSheetCreated, _)
        ));
    }

    #[test]
    fn wake_answers_the_first_notification_at_once() {
        let (ax, _, e) = setup(true, EngineConfig::default());
        let mut m = e.mark(&KEY).unwrap();
        let t0 = e.clock.now();
        ax.emit(2, n::AXTitleChanged);
        let until = t0 + Duration::from_secs(5);
        assert_eq!(
            e.wake(Some(&mut m), until, || false),
            Woke::Event(n::AXTitleChanged, t0 + Duration::from_millis(25))
        );
        assert_eq!(ms(&e, t0), 25);
        // Nothing: the time asked for.
        let t1 = e.clock.now();
        let until = t1 + Duration::from_millis(250);
        assert_eq!(e.wake(Some(&mut m), until, || false), Woke::Time);
        assert_eq!(ms(&e, t1), 250);
    }

    #[test]
    fn wake_rechecks_a_busy_app_no_more_often_than_it_polls() {
        let (ax, _, e) = setup(true, EngineConfig::default());
        let mut m = e.mark(&KEY).unwrap();
        let t0 = e.clock.now();
        let until = t0 + Duration::from_secs(30);
        // The app posts on every tick.
        let busy = || {
            ax.emit(2, n::AXValueChanged);
            false
        };
        busy();
        let mut wakes = Vec::new();
        while ms(&e, t0) < 1000 {
            match e.wake(Some(&mut m), until, busy) {
                Woke::Event(name, at) => {
                    assert_eq!(name, n::AXValueChanged);
                    // The latest is the one seen on this tick.
                    assert_eq!(at, e.clock.now());
                }
                other => panic!("{other:?}"),
            }
            wakes.push(ms(&e, t0));
        }
        assert_eq!(wakes, vec![25, 275, 525, 775, 1025]);
    }
}
