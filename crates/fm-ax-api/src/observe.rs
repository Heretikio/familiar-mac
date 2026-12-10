//! AX notifications (DESIGN 19.2 "Observer", M2): what a backend delivers
//! after [`crate::AxBackend::subscribe`], and the notifications the engine
//! asks for when it waits for an app to settle.
//!
//! A [`Subscription`] is a channel of [`AxEvent`]s plus a drop guard. The
//! backend sends events from wherever it learns about them (the live
//! backend's observer thread, or FakeAx synchronously inside the call that
//! changed the tree); the engine drains them on its own thread. Dropping the
//! subscription drops the guard, which unregisters the notifications.
//!
//! Backends make the channel with [`queue`]: it holds at most [`QUEUE_CAP`]
//! events and drops new ones while full, so an app that posts all the time
//! cannot grow it while nobody drains (the engine only needs to know that
//! something happened, and when).

use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};

use crate::Pid;
use crate::names::notification as n;

/// One notification from an app.
#[derive(Debug, Clone, PartialEq)]
pub struct AxEvent<E> {
    pub pid: Pid,
    /// The element the notification is about, when the backend knows it.
    pub element: Option<E>,
    /// One of `names::notification`.
    pub notification: &'static str,
}

/// How many undrained events a subscription's queue holds.
pub const QUEUE_CAP: usize = 256;

/// The sending side of a subscription's queue; see [`queue`].
pub struct EventTx<E>(SyncSender<AxEvent<E>>);

impl<E> Clone for EventTx<E> {
    fn clone(&self) -> Self {
        EventTx(self.0.clone())
    }
}

impl<E> EventTx<E> {
    /// Queues `ev` without blocking; while the queue is full it is dropped.
    /// False once the subscription is gone (nobody will read it).
    pub fn send(&self, ev: AxEvent<E>) -> bool {
        !matches!(self.0.try_send(ev), Err(TrySendError::Disconnected(_)))
    }
}

/// A bounded queue for a [`Subscription`] (at most [`QUEUE_CAP`] events).
pub fn queue<E>() -> (EventTx<E>, Receiver<AxEvent<E>>) {
    let (tx, rx) = mpsc::sync_channel(QUEUE_CAP);
    (EventTx(tx), rx)
}

/// A live registration for notifications from one app. Events queue in the
/// channel until drained; dropping the subscription stops them.
pub struct Subscription<E> {
    rx: Receiver<AxEvent<E>>,
    // Dropped after `rx`: the guard unregisters, and nothing reads the
    // channel any more by then.
    _guard: Box<dyn Send + Sync>,
}

impl<E> Subscription<E> {
    /// A subscription reading `rx`; `guard` is dropped with it and should
    /// undo the registration that feeds `rx`.
    pub fn new(rx: Receiver<AxEvent<E>>, guard: Box<dyn Send + Sync>) -> Self {
        Subscription { rx, _guard: guard }
    }

    /// The next queued event, without waiting.
    pub fn try_next(&self) -> Option<AxEvent<E>> {
        self.rx.try_recv().ok()
    }

    /// Every queued event, oldest first, without waiting.
    pub fn drain(&self) -> Vec<AxEvent<E>> {
        self.rx.try_iter().collect()
    }
}

impl<E> std::fmt::Debug for Subscription<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription").finish_non_exhaustive()
    }
}

/// What the engine subscribes to per app: every notification that says the
/// UI changed in a way an action's verdict or `mac_wait_for` may care about.
pub const SETTLE_NOTIFICATIONS: &[&str] = &[
    n::AXValueChanged,
    n::AXTitleChanged,
    n::AXFocusedUIElementChanged,
    n::AXCreated,
    n::AXUIElementDestroyed,
    n::AXWindowCreated,
    n::AXWindowMoved,
    n::AXWindowResized,
    n::AXWindowMiniaturized,
    n::AXSheetCreated,
    n::AXLayoutChanged,
    n::AXSelectedRowsChanged,
    n::AXSelectedChildrenChanged,
    n::AXRowCountChanged,
    n::AXMenuOpened,
    n::AXMenuClosed,
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn settle_notifications_are_known_names() {
        for x in SETTLE_NOTIFICATIONS {
            assert!(n::ALL.contains(x), "{x}");
        }
    }

    #[test]
    fn the_queue_is_bounded_and_drops_while_full() {
        let (tx, rx) = queue::<u8>();
        let s = Subscription::new(rx, Box::new(()));
        let ev = |name| AxEvent {
            pid: 1,
            element: None,
            notification: name,
        };
        for _ in 0..QUEUE_CAP {
            assert!(tx.send(ev(n::AXCreated)));
        }
        // Full: dropped, but the subscription is still there.
        assert!(tx.send(ev(n::AXValueChanged)));
        let got = s.drain();
        assert_eq!(got.len(), QUEUE_CAP);
        assert!(got.iter().all(|e| e.notification == n::AXCreated));
        assert!(tx.send(ev(n::AXValueChanged)));
        assert_eq!(s.drain().len(), 1);
        drop(s);
        assert!(!tx.send(ev(n::AXCreated)));
    }

    #[test]
    fn a_subscription_drains_in_order_and_drops_its_guard() {
        struct Flag(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let s: Subscription<u8> = Subscription::new(rx, Box::new(Flag(dropped.clone())));
        assert!(s.try_next().is_none());
        for name in [n::AXCreated, n::AXValueChanged, n::AXLayoutChanged] {
            tx.send(AxEvent {
                pid: 1,
                element: Some(7),
                notification: name,
            })
            .unwrap();
        }
        assert_eq!(s.try_next().unwrap().notification, n::AXCreated);
        let rest: Vec<_> = s.drain().into_iter().map(|e| e.notification).collect();
        assert_eq!(rest, vec![n::AXValueChanged, n::AXLayoutChanged]);
        assert!(s.drain().is_empty());
        drop(s);
        assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
        assert!(
            tx.send(AxEvent {
                pid: 1,
                element: None,
                notification: n::AXCreated
            })
            .is_err()
        );
    }
}
