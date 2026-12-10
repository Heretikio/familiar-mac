//! The connection handle (package 1 owns this file; the scaffold fixed the
//! public surface `connect`, `from_connections`, `a11y`, `session`,
//! `timeout`, `set_timeout` and `map_err`, which package 2 uses).
//!
//! The accessibility bus is a separate D-Bus bus: its address comes from
//! `org.a11y.Bus.GetAddress` on the session bus (LINUX-VIABILITY 4.3). Every
//! AT-SPI call goes to [`Conn::a11y`]; `org.gtk.Actions` and
//! `org.freedesktop.Application` calls go to [`Conn::session`] (LINUX-SPIKES
//! spike 4). zbus's blocking API runs one small executor thread and no
//! async runtime (DESIGN 19.2).
//!
//! # Timeouts
//!
//! Every call made through [`Conn::call`], [`Conn::prop`] and
//! [`Conn::call_session`] waits at most [`Conn::timeout`] for its reply and
//! then answers [`AxErr::CannotComplete`] (the Mac's "the app did not
//! answer in time"). The deadline is applied per call by polling the reply
//! on the calling thread with a parked wait, so `set_timeout` takes effect
//! at once for every later call and no timer thread or async runtime is
//! added. Connections made by [`Conn::connect`] carry no method timeout of
//! their own, so the per-call deadline is the only one. A late reply is
//! dropped by zbus.

use std::collections::HashMap;
use std::future::Future;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use fm_ax_api::{AxErr, Pid};
use serde::de::DeserializeOwned;
use zbus::blocking::Connection;
use zbus::zvariant::{DynamicType, OwnedValue, Type};

/// The default per-call timeout (DESIGN 19.2: 2 s, as on the Mac).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(2);

/// The registry daemon's bus name on the accessibility bus.
pub const REGISTRY: &str = "org.a11y.atspi.Registry";

/// How long [`Conn::alive`] waits for the bus to answer its ping.
pub const PING_TIMEOUT: Duration = Duration::from_secs(1);

/// The message bus itself (`GetConnectionUnixProcessID`).
const DBUS: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";

/// Both buses this backend talks to.
pub struct Conn {
    a11y: Connection,
    session: Option<Connection>,
    timeout_ms: AtomicU64,
    /// Set once a call on the accessibility bus failed because the
    /// connection itself is gone (the bus launcher or its bus exited): a
    /// closed connection never comes back, so the daemon builds a new one
    /// ([`Conn::alive`]).
    closed: AtomicBool,
    /// Unique bus name to pid. A unique name is never reused while the bus
    /// lives, so an entry never goes stale; it only outlives its app.
    pids: Mutex<HashMap<Arc<str>, Pid>>,
}

impl std::fmt::Debug for Conn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Conn")
            .field("a11y", &self.a11y.unique_name())
            .field("session", &self.session.as_ref().map(|s| s.unique_name()))
            .finish()
    }
}

impl Conn {
    /// Connects to the session bus, asks it for the accessibility bus
    /// address and connects there. Untested on a live desktop until package
    /// 1 runs it through package 5's test session.
    pub fn connect() -> Result<Conn, AxErr> {
        let session = Connection::session().map_err(|_| AxErr::ApiDisabled)?;
        let address: String = call_on(
            &session,
            DEFAULT_TIMEOUT,
            "org.a11y.Bus",
            "/org/a11y/bus",
            "org.a11y.Bus",
            "GetAddress",
            &(),
        )
        .map_err(|_| AxErr::ApiDisabled)?;
        let a11y = zbus::blocking::connection::Builder::address(address.as_str())
            .map_err(|_| AxErr::ApiDisabled)?
            .build()
            .map_err(|_| AxErr::ApiDisabled)?;
        Ok(Conn::from_connections(a11y, Some(session)))
    }

    /// From connections made elsewhere: tests serve a fake AT-SPI peer on a
    /// private socket and pass its connection here.
    pub fn from_connections(a11y: Connection, session: Option<Connection>) -> Conn {
        Conn {
            a11y,
            session,
            timeout_ms: AtomicU64::new(DEFAULT_TIMEOUT.as_millis() as u64),
            closed: AtomicBool::new(false),
            pids: Mutex::new(HashMap::new()),
        }
    }

    /// The accessibility bus.
    pub fn a11y(&self) -> &Connection {
        &self.a11y
    }

    /// The session bus, when connected (not in most tests).
    pub fn session(&self) -> Option<&Connection> {
        self.session.as_ref()
    }

    /// The per-call timeout (`AxBackend::set_timeout`).
    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms.load(Ordering::Relaxed))
    }

    /// Sets the per-call timeout; it applies to every later call (see the
    /// module documentation).
    pub fn set_timeout(&self, d: Duration) {
        self.timeout_ms
            .store(d.as_millis().max(1) as u64, Ordering::Relaxed);
    }

    /// A method call on the accessibility bus with the per-call timeout,
    /// its reply body deserialized as `R`.
    pub fn call<B, R>(
        &self,
        dest: &str,
        path: &str,
        iface: &str,
        method: &str,
        body: &B,
    ) -> Result<R, AxErr>
    where
        B: serde::Serialize + DynamicType,
        R: DeserializeOwned + Type,
    {
        call_watched(
            &self.a11y,
            self.timeout(),
            dest,
            path,
            iface,
            method,
            body,
            Some(&self.closed),
        )
    }

    /// Whether the accessibility bus connection is known to be gone: a
    /// call on it failed with a broken connection. Cheap; asks nothing.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    /// Whether the accessibility bus connection still works: not known to
    /// be closed, and a `Peer.Ping` to the bus (at most [`PING_TIMEOUT`])
    /// does not fail with a broken connection. A slow or odd answer counts
    /// as alive: only a connection that is gone is given up, so a busy bus
    /// never costs the sessions their refs.
    pub fn alive(&self) -> bool {
        if self.is_closed() {
            return false;
        }
        let _ = call_watched::<_, ()>(
            &self.a11y,
            PING_TIMEOUT,
            DBUS,
            DBUS_PATH,
            "org.freedesktop.DBus.Peer",
            "Ping",
            &(),
            Some(&self.closed),
        );
        !self.is_closed()
    }

    /// A method call on the session bus ([`AxErr::ApiDisabled`] when there
    /// is none).
    pub fn call_session<B, R>(
        &self,
        dest: &str,
        path: &str,
        iface: &str,
        method: &str,
        body: &B,
    ) -> Result<R, AxErr>
    where
        B: serde::Serialize + DynamicType,
        R: DeserializeOwned + Type,
    {
        let s = self.session.as_ref().ok_or(AxErr::ApiDisabled)?;
        call_on(s, self.timeout(), dest, path, iface, method, body)
    }

    /// A D-Bus property on the accessibility bus. An unknown property is
    /// [`AxErr::AttributeUnsupported`] whichever error name the app uses.
    pub fn prop(
        &self,
        dest: &str,
        path: &str,
        iface: &str,
        name: &str,
    ) -> Result<OwnedValue, AxErr> {
        match self.call::<_, OwnedValue>(
            dest,
            path,
            "org.freedesktop.DBus.Properties",
            "Get",
            &(iface, name),
        ) {
            Err(AxErr::IllegalArgument) => Err(AxErr::AttributeUnsupported),
            other => other,
        }
    }

    /// The pid of the process behind a unique name on the accessibility
    /// bus (`GetConnectionUnixProcessID`), cached per name.
    pub fn pid_of_bus(&self, bus: &str) -> Result<Pid, AxErr> {
        if bus.is_empty() {
            return Err(AxErr::InvalidElement);
        }
        if let Some(p) = self.pids.lock().ok().and_then(|m| m.get(bus).copied()) {
            return Ok(p);
        }
        let pid: u32 = self.call(DBUS, DBUS_PATH, DBUS, "GetConnectionUnixProcessID", &(bus,))?;
        let pid = Pid::try_from(pid).map_err(|_| AxErr::Failure(-1))?;
        if let Ok(mut m) = self.pids.lock() {
            m.insert(Arc::from(bus), pid);
        }
        Ok(pid)
    }
}

fn call_on<B, R>(
    conn: &Connection,
    timeout: Duration,
    dest: &str,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> Result<R, AxErr>
where
    B: serde::Serialize + DynamicType,
    R: DeserializeOwned + Type,
{
    call_watched(conn, timeout, dest, path, iface, method, body, None)
}

/// Whether a zbus error means the connection itself is gone (not a timeout
/// and not an answer from the other end).
pub fn connection_gone(e: &zbus::Error) -> bool {
    match e {
        zbus::Error::InputOutput(io) => io.kind() != std::io::ErrorKind::TimedOut,
        _ => false,
    }
}

/// [`call_on`], setting `closed` when the call fails because the connection
/// is gone.
#[allow(clippy::too_many_arguments)]
fn call_watched<B, R>(
    conn: &Connection,
    timeout: Duration,
    dest: &str,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
    closed: Option<&AtomicBool>,
) -> Result<R, AxErr>
where
    B: serde::Serialize + DynamicType,
    R: DeserializeOwned + Type,
{
    if dest.is_empty() || path.is_empty() {
        return Err(AxErr::InvalidElement);
    }
    let fut = conn
        .inner()
        .call_method(Some(dest), path, Some(iface), method, body);
    let msg = match block_on_until(fut, Instant::now() + timeout) {
        Some(Ok(m)) => m,
        Some(Err(e)) => {
            if let Some(flag) = closed
                && connection_gone(&e)
            {
                flag.store(true, Ordering::Relaxed);
            }
            return Err(map_err(e));
        }
        None => return Err(AxErr::CannotComplete),
    };
    msg.body()
        .deserialize::<R>()
        .map_err(|_| AxErr::Failure(-1))
}

struct ThreadWaker(std::thread::Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

/// Polls `fut` on this thread until it is ready or `deadline` passes
/// (`None`). zbus reads the socket on its own executor thread, which wakes
/// this one when the reply arrives.
fn block_on_until<F: Future>(fut: F, deadline: Instant) -> Option<F::Output> {
    let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut fut = pin!(fut);
    loop {
        if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
            return Some(v);
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        std::thread::park_timeout(deadline - now);
    }
}

/// A zbus error as the engine's [`AxErr`] (fm-ax-api's mapping note): no
/// reply or a timeout is `CannotComplete`, an unknown object or a vanished
/// peer `InvalidElement`, an unknown interface, method or property
/// `AttributeUnsupported`, bad arguments `IllegalArgument`, a broken
/// connection `ApiDisabled`, anything else `Failure`. Package 2 uses it as
/// is.
pub fn map_err(e: zbus::Error) -> AxErr {
    match &e {
        zbus::Error::InputOutput(io) if io.kind() == std::io::ErrorKind::TimedOut => {
            AxErr::CannotComplete
        }
        zbus::Error::InputOutput(_) => AxErr::ApiDisabled,
        zbus::Error::MethodError(name, _, _) => method_error(name.as_str()),
        zbus::Error::FDO(f) => match f.as_ref() {
            zbus::fdo::Error::NoReply(_) | zbus::fdo::Error::Timeout(_) => AxErr::CannotComplete,
            zbus::fdo::Error::UnknownObject(_)
            | zbus::fdo::Error::ServiceUnknown(_)
            | zbus::fdo::Error::NameHasNoOwner(_) => AxErr::InvalidElement,
            zbus::fdo::Error::UnknownInterface(_)
            | zbus::fdo::Error::UnknownMethod(_)
            | zbus::fdo::Error::UnknownProperty(_)
            | zbus::fdo::Error::NotSupported(_) => AxErr::AttributeUnsupported,
            zbus::fdo::Error::InvalidArgs(_) => AxErr::IllegalArgument,
            _ => AxErr::Failure(-1),
        },
        _ => AxErr::Failure(-1),
    }
}

/// A D-Bus error name as an [`AxErr`].
pub fn method_error(name: &str) -> AxErr {
    match name {
        "org.freedesktop.DBus.Error.NoReply"
        | "org.freedesktop.DBus.Error.Timeout"
        | "org.freedesktop.DBus.Error.TimedOut" => AxErr::CannotComplete,
        "org.freedesktop.DBus.Error.UnknownObject"
        | "org.freedesktop.DBus.Error.ServiceUnknown"
        | "org.freedesktop.DBus.Error.NameHasNoOwner"
        | "org.freedesktop.DBus.Error.Disconnected" => AxErr::InvalidElement,
        "org.freedesktop.DBus.Error.UnknownInterface"
        | "org.freedesktop.DBus.Error.UnknownMethod"
        | "org.freedesktop.DBus.Error.UnknownProperty"
        | "org.freedesktop.DBus.Error.NotSupported" => AxErr::AttributeUnsupported,
        "org.freedesktop.DBus.Error.InvalidArgs" => AxErr::IllegalArgument,
        "org.freedesktop.DBus.Error.AccessDenied" | "org.freedesktop.DBus.Error.AuthFailed" => {
            AxErr::ApiDisabled
        }
        _ => AxErr::Failure(-1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_names_map_to_ax_errors() {
        assert_eq!(
            method_error("org.freedesktop.DBus.Error.NoReply"),
            AxErr::CannotComplete
        );
        assert_eq!(
            method_error("org.freedesktop.DBus.Error.UnknownObject"),
            AxErr::InvalidElement
        );
        assert_eq!(
            method_error("org.freedesktop.DBus.Error.ServiceUnknown"),
            AxErr::InvalidElement
        );
        assert_eq!(
            method_error("org.freedesktop.DBus.Error.UnknownMethod"),
            AxErr::AttributeUnsupported
        );
        assert_eq!(
            method_error("org.freedesktop.DBus.Error.InvalidArgs"),
            AxErr::IllegalArgument
        );
        assert_eq!(method_error("org.example.Whatever"), AxErr::Failure(-1));
        let timed_out = zbus::Error::from(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "timed out",
        ));
        assert_eq!(map_err(timed_out), AxErr::CannotComplete);
        let broken = zbus::Error::from(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "gone"));
        assert_eq!(map_err(broken), AxErr::ApiDisabled);
    }

    #[test]
    fn a_future_that_never_finishes_times_out() {
        let start = Instant::now();
        let r = block_on_until(
            std::future::pending::<()>(),
            start + Duration::from_millis(30),
        );
        assert!(r.is_none());
        assert!(start.elapsed() >= Duration::from_millis(30));
        assert_eq!(
            block_on_until(async { 7 }, Instant::now() + Duration::from_secs(1)),
            Some(7)
        );
    }
}
