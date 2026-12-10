//! The live element handle (DESIGN 7, 19.5, 19.7 item 4).

use std::fmt;
use std::hash::{Hash, Hasher};

use fm_ax_api::Pid;
use objc2_application_services::AXUIElement;
use objc2_core_foundation::{CFEqual, CFHash, CFRetained, CFType};

/// A retained `AXUIElement`. Equality and hashing go through `CFEqual` and
/// `CFHash`, so two handles to the same UI element (read at different times)
/// compare equal and the engine keeps the same ref for them.
#[derive(Clone)]
pub struct LiveEl(pub(crate) CFRetained<AXUIElement>);

// Why `Send` and `Sync` are sound: objc2 does not mark `AXUIElement` as either,
// because it cannot know the type's threading rules. An AXUIElementRef is an
// immutable CF object (a pid plus an opaque element token) whose retain and
// release are atomic, and Apple's AX client API accepts it from any thread;
// every call is an IPC message to the target app, not a touch of local
// mutable state. Our engine also keeps each app's elements on that app's own
// worker thread (DESIGN 19.2), so in practice a handle crosses threads only
// when it is handed to or from that worker.
//
// SAFETY: as argued above.
unsafe impl Send for LiveEl {}
// SAFETY: as argued above; `&LiveEl` only allows reads and AX calls.
unsafe impl Sync for LiveEl {}

impl LiveEl {
    /// The application element for `pid`. Creating it sends no AX message.
    pub fn application(pid: Pid) -> LiveEl {
        // SAFETY: AXUIElementCreateApplication takes any pid and returns a new
        // retained handle; no message is sent until the handle is used.
        LiveEl(unsafe { AXUIElement::new_application(pid) })
    }

    /// The system-wide element (hit testing across apps).
    pub fn system_wide() -> LiveEl {
        // SAFETY: returns a new retained handle; no message is sent.
        LiveEl(unsafe { AXUIElement::new_system_wide() })
    }

    pub fn ax(&self) -> &AXUIElement {
        &self.0
    }

    fn cf(&self) -> &CFType {
        &self.0
    }
}

impl PartialEq for LiveEl {
    fn eq(&self, other: &LiveEl) -> bool {
        CFEqual(Some(self.cf()), Some(other.cf()))
    }
}

impl Eq for LiveEl {}

impl Hash for LiveEl {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Equal elements (CFEqual) have equal CFHash values.
        CFHash(Some(self.cf())).hash(state);
    }
}

impl fmt::Debug for LiveEl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "LiveEl({:#x})", CFHash(Some(self.cf())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    // These tests only create handles and compare them; no AX message is sent,
    // so they neither need nor borrow any grant (DESIGN 19.8).

    #[test]
    fn equal_handles_are_equal_and_hash_alike() {
        let me = std::process::id() as Pid;
        let a = LiveEl::application(me);
        let b = LiveEl::application(me);
        assert!(!std::ptr::eq(a.ax(), b.ax()), "two separate CF objects");
        assert_eq!(a, b);
        let mut set = HashSet::new();
        set.insert(a.clone());
        assert!(set.contains(&b));
        let other = LiveEl::application(1);
        assert_ne!(a, other);
        set.insert(other);
        assert_eq!(set.len(), 2);
        assert_ne!(a, LiveEl::system_wide());
        assert!(format!("{a:?}").starts_with("LiveEl(0x"));
    }

    #[test]
    fn handles_cross_threads() {
        let a = LiveEl::application(std::process::id() as Pid);
        let b = a.clone();
        let back = std::thread::spawn(move || b).join().unwrap();
        assert_eq!(a, back);
    }
}
