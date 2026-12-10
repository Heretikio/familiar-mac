//! Notifications to every served connection at once
//! (`notifications/tools/list_changed` after an update that changes tools).

use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};

use fm_proto::jsonrpc::{Message, Notification};
use serde_json::Value;

#[derive(Default)]
struct Inner {
    next: u64,
    conns: HashMap<u64, Sender<String>>,
}

/// A set of live connections that can all be sent one notification.
/// [`crate::serve_connection`] registers each connection with the
/// broadcaster in its [`crate::ServeConfig`] (the process-wide one unless a
/// test gives its own) and removes it when the connection ends.
#[derive(Clone, Default)]
pub struct Broadcaster(Arc<Mutex<Inner>>);

impl std::fmt::Debug for Broadcaster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Broadcaster")
            .field("connections", &self.connections())
            .finish()
    }
}

impl Broadcaster {
    /// A new, empty set (tests).
    pub fn new() -> Broadcaster {
        Broadcaster::default()
    }

    /// The process-wide set every connection joins by default.
    pub fn global() -> &'static Broadcaster {
        static GLOBAL: OnceLock<Broadcaster> = OnceLock::new();
        GLOBAL.get_or_init(Broadcaster::new)
    }

    /// Sends `notifications/tools/list_changed` to every live connection.
    /// Returns how many it reached.
    pub fn tools_list_changed(&self) -> usize {
        self.notify("notifications/tools/list_changed", None)
    }

    /// Sends one notification to every live connection. Returns how many it reached.
    pub fn notify(&self, method: &str, params: Option<Value>) -> usize {
        let line = Message::Notification(Notification::new(method, params)).to_line();
        let mut inner = self.lock();
        inner.conns.retain(|_, tx| tx.send(line.clone()).is_ok());
        inner.conns.len()
    }

    /// How many connections are registered.
    pub fn connections(&self) -> usize {
        self.lock().conns.len()
    }

    pub(crate) fn register(&self, tx: Sender<String>) -> u64 {
        let mut inner = self.lock();
        inner.next += 1;
        let id = inner.next;
        inner.conns.insert(id, tx);
        id
    }

    pub(crate) fn unregister(&self, id: u64) {
        self.lock().conns.remove(&id);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // A panic while holding this lock cannot leave the map inconsistent.
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn reaches_every_registered_connection_and_drops_dead_ones() {
        let b = Broadcaster::new();
        let (tx1, rx1) = channel();
        let (tx2, rx2) = channel();
        let id1 = b.register(tx1);
        b.register(tx2);
        assert_eq!(b.tools_list_changed(), 2);
        let want = r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#;
        assert_eq!(rx1.recv().unwrap(), want);
        assert_eq!(rx2.recv().unwrap(), want);
        drop(rx2);
        assert_eq!(b.tools_list_changed(), 1, "a closed connection is dropped");
        b.unregister(id1);
        assert_eq!(b.connections(), 0);
        assert_eq!(b.tools_list_changed(), 0);
    }
}
