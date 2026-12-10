//! The live AX observer (DESIGN 19.2 "Observer", M2): AXObserver run loop
//! sources on one thread of their own.
//!
//! One thread, started the first time anything subscribes, runs a CFRunLoop
//! for the life of the process. [`subscribe`] makes an `AXObserver` for the
//! app's pid on the calling thread (the app's worker), registers each
//! notification on the application element, and asks the observer thread to
//! add the observer's run loop source. The `extern "C"` callback runs on the
//! observer thread and forwards the notification's name into the
//! subscription's bounded queue (the element is not kept: the engine only
//! needs to know what happened, and a busy app must not pile up retained
//! elements nobody reads). Dropping the [`Subscription`] unregisters the
//! notifications and asks the observer thread to remove the source and free
//! the callback's context.
//!
//! Like everything else in this crate that sends AX messages, this runs only
//! inside the app (DESIGN 19.8); `cargo test` compiles it but never calls it.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::sync::mpsc;

use block2::RcBlock;
use fm_ax_api::names::notification;
use fm_ax_api::observe::{AxEvent, EventTx, Subscription, queue};
use fm_ax_api::{AxErr, Pid};
use objc2_application_services::{AXError, AXObserver, AXUIElement};
use objc2_core_foundation::{
    CFRetained, CFRunLoop, CFRunLoopMode, CFRunLoopSource, CFRunLoopTimer, CFString, CFType,
    kCFRunLoopDefaultMode,
};

use crate::ax::map_err;
use crate::cfname::{CfName, shared};
use crate::el::LiveEl;

/// The observer thread's run loop.
struct Loop(CFRetained<CFRunLoop>);

// Why `Send` and `Sync` are sound: other threads use this handle only for
// `CFRunLoopPerformBlock` and `CFRunLoopWakeUp`, which Apple documents as
// safe to call on another thread's run loop (that is their purpose). Every
// change to the run loop's sources is made inside a performed block, so on
// the observer thread itself. Retain and release of the CFRunLoop are atomic.
//
// SAFETY: as argued above.
unsafe impl Send for Loop {}
// SAFETY: as above; `&Loop` only performs blocks and wakes the loop.
unsafe impl Sync for Loop {}

fn default_mode() -> &'static CFRunLoopMode {
    // SAFETY: a constant CFString exported by CoreFoundation, set before any
    // Rust code runs and never changed.
    unsafe { kCFRunLoopDefaultMode }.expect("kCFRunLoopDefaultMode is set")
}

impl Loop {
    /// Runs `f` on the observer thread, after every block queued before it.
    ///
    /// The closure crosses to the observer thread, which block2 does not
    /// check. Callers keep what they hand over in a `Cell<Option<..>>` that
    /// the closure empties when it runs, so only the observer thread uses
    /// it; whichever thread releases the block last then drops an empty
    /// cell. What is handed over is CF objects (atomic retain and release)
    /// and the callback context, which only the observer thread reads.
    fn perform(&self, f: impl Fn() + 'static) {
        let mode: &CFType = default_mode();
        let block = RcBlock::new(f);
        // SAFETY: the mode is a valid CFString; CFRunLoopPerformBlock copies
        // the block, so it may be dropped here. The block runs on the
        // observer thread, which runs the default mode forever.
        unsafe { self.0.perform_block(Some(mode), Some(&block)) };
        self.0.wake_up();
    }
}

/// The observer thread's run loop, started on first use. `None` if the
/// thread could not start.
fn observer_loop() -> Option<&'static Loop> {
    static LOOP: OnceLock<Option<Loop>> = OnceLock::new();
    LOOP.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        let started = std::thread::Builder::new()
            .name("fm-ax-observer".into())
            .spawn(move || {
                let Some(rl) = CFRunLoop::current() else {
                    let _ = tx.send(None);
                    return;
                };
                // A one-shot timer set thousands of years ahead keeps the run
                // loop from returning at once while no source is attached.
                let noop = RcBlock::new(|_: *mut CFRunLoopTimer| {});
                // SAFETY: default allocator; the block is valid and copied.
                let keep =
                    unsafe { CFRunLoopTimer::with_handler(None, 1.0e12, 0.0, 0, 0, Some(&noop)) };
                rl.add_timer(keep.as_deref(), Some(default_mode()));
                let _ = tx.send(Some(Loop(rl.clone())));
                loop {
                    CFRunLoop::run_in_mode(Some(default_mode()), 1.0e10, false);
                    // Only reached if the loop is stopped or emptied; do not spin.
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            });
        if started.is_err() {
            return None;
        }
        rx.recv().ok().flatten()
    })
    .as_ref()
}

/// What the callback needs: whose events, and where they go. Owned by the
/// registration; read only on the observer thread (in callbacks) and freed
/// there.
struct Ctx {
    pid: Pid,
    tx: EventTx<LiveEl>,
}

/// Called by the observer's run loop source on the observer thread.
unsafe extern "C-unwind" fn on_notification(
    _observer: NonNull<AXObserver>,
    _element: NonNull<AXUIElement>,
    name: NonNull<CFString>,
    refcon: *mut c_void,
) {
    // No panic may cross back into CoreFoundation.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `refcon` is the `Ctx` registered with this observer. It is
        // freed only by a block on this same thread, queued after the source
        // was removed, so it is alive for every callback that can run.
        let ctx = unsafe { &*(refcon as *const Ctx) };
        // SAFETY: AX passes a valid CFString for the duration of the call.
        let name = unsafe { name.as_ref() }.to_string();
        let Some(n) = notification::ALL.iter().find(|x| **x == name) else {
            return;
        };
        // Dropped while the queue is full; see fm_ax_api::observe::queue.
        ctx.tx.send(AxEvent {
            pid: ctx.pid,
            element: None,
            notification: n,
        });
    }));
}

/// The context pointer, moved into the teardown block.
struct CtxPtr(*mut Ctx);

/// Undoes one registration when the subscription is dropped.
struct Guard {
    observer: CFRetained<AXObserver>,
    source: CFRetained<CFRunLoopSource>,
    app: LiveEl,
    names: Vec<CfName>,
    ctx: *mut Ctx,
    lp: &'static Loop,
}

// Why `Send` and `Sync` are sound: the guard is touched only by `drop`,
// which has it exclusively. There it calls AXObserverRemoveNotification
// (an AX client call, which Apple's API accepts from any thread, like every
// other AX call this crate makes from app workers) and hands the observer,
// its source and the context pointer to the observer thread, which removes
// the source and frees them. CF retain and release are atomic. `&Guard`
// exposes nothing.
//
// SAFETY: as argued above.
unsafe impl Send for Guard {}
// SAFETY: as above.
unsafe impl Sync for Guard {}

impl Drop for Guard {
    fn drop(&mut self) {
        for n in &self.names {
            // SAFETY: valid observer, element and name. A dead app answers
            // with an error, which changes nothing here.
            let _ = unsafe { self.observer.remove_notification(self.app.ax(), n.cf()) };
        }
        let held = Cell::new(Some((
            self.observer.clone(),
            self.source.clone(),
            CtxPtr(self.ctx),
        )));
        self.lp.perform(move || {
            let Some((observer, source, ctx)) = held.take() else {
                return;
            };
            if let Some(rl) = CFRunLoop::current() {
                rl.remove_source(Some(&source), Some(default_mode()));
            }
            // On this thread no callback for this observer can be running
            // now, and with its source removed none can start, so the
            // context can go.
            // SAFETY: made by Box::into_raw in `subscribe`, freed only here.
            drop(unsafe { Box::from_raw(ctx.0) });
            drop(observer);
        });
    }
}

fn check(e: AXError) -> Result<(), AxErr> {
    if e == AXError::Success {
        Ok(())
    } else {
        Err(map_err(e))
    }
}

/// Registers `notifications` from app `pid`; see the module documentation.
/// Notifications the app does not support are skipped; if none can be
/// registered, the first error is returned (or `NotImplemented`). When the
/// app cannot be reached at all (still launching, busy, gone, or
/// Accessibility off), what was registered is undone and that error is
/// returned, so the caller can try again later instead of keeping a
/// partial set.
pub(crate) fn subscribe(
    pid: Pid,
    notifications: &[&'static str],
) -> Result<Subscription<LiveEl>, AxErr> {
    let lp = observer_loop().ok_or(AxErr::Failure(AXError::Failure.0))?;
    let mut out: *mut AXObserver = std::ptr::null_mut();
    // SAFETY: the callback has the signature AX expects; `out` is a valid
    // pointer for the new observer.
    check(unsafe { AXObserver::create(pid, Some(on_notification), NonNull::from(&mut out)) })?;
    let observer = NonNull::new(out)
        // SAFETY: AXObserverCreate returns a +1 reference we now own.
        .map(|p| unsafe { CFRetained::from_raw(p) })
        .ok_or(AxErr::Failure(AXError::Failure.0))?;
    let (tx, rx) = queue();
    let ctx = Box::into_raw(Box::new(Ctx { pid, tx }));
    let app = LiveEl::application(pid);
    let mut names = Vec::new();
    let mut first_err = None;
    let mut unreachable = None;
    for n in notifications {
        let name = shared().get(n);
        // SAFETY: valid observer, element and name; `ctx` stays valid until
        // the guard's teardown block frees it.
        let e = unsafe { observer.add_notification(app.ax(), name.cf(), ctx.cast()) };
        match e {
            AXError::Success | AXError::NotificationAlreadyRegistered => names.push(name),
            AXError::NotificationUnsupported => {}
            other => {
                first_err.get_or_insert(map_err(other));
                // The app cannot be reached at all; do not ask 15 more times.
                if matches!(
                    other,
                    AXError::APIDisabled | AXError::CannotComplete | AXError::InvalidUIElement
                ) {
                    unreachable = Some(map_err(other));
                    break;
                }
            }
        }
    }
    if names.is_empty() || unreachable.is_some() {
        for n in &names {
            // SAFETY: valid observer, element and name; an error changes
            // nothing here.
            let _ = unsafe { observer.remove_notification(app.ax(), n.cf()) };
        }
        // The source was never added to a run loop, so no callback can run.
        // SAFETY: made just above and never shared.
        drop(unsafe { Box::from_raw(ctx) });
        return Err(unreachable.or(first_err).unwrap_or(AxErr::NotImplemented));
    }
    // SAFETY: valid observer.
    let source = unsafe { observer.run_loop_source() };
    let s = source.clone();
    let add = Cell::new(Some(s));
    lp.perform(move || {
        if let (Some(s), Some(rl)) = (add.take(), CFRunLoop::current()) {
            rl.add_source(Some(&s), Some(default_mode()));
        }
    });
    let guard = Guard {
        observer,
        source,
        app,
        names,
        ctx,
        lp,
    };
    Ok(Subscription::new(rx, Box::new(guard)))
}
