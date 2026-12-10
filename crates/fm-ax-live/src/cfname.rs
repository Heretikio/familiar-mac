//! AX names as CFStrings, made once and shared (DESIGN 19.5). The names table
//! in `fm_ax_api::names` is plain `&'static str`; every AX call needs a
//! CFString, so each name is converted the first time it is used and kept for
//! the life of the process. The whole table is converted up front by
//! [`NameCache::with_table`], so a read on a worker thread normally only takes
//! a read lock.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

use fm_ax_api::names;
use objc2_core_foundation::{CFRetained, CFString};

/// An immutable CFString we created and never mutate.
///
/// Why `Send` and `Sync` are sound: objc2 leaves `CFString` unmarked because a
/// `CFMutableString` is also a `CFString`. These strings come only from
/// `CFString::from_str` (immutable), and Core Foundation documents immutable
/// objects as safe to use from any thread; we only read them and pass them to
/// AX calls, which do not modify their arguments.
#[derive(Debug, Clone)]
pub struct CfName(CFRetained<CFString>);

// SAFETY: see the type's documentation: immutable, never mutated, CF retain
// and release are thread-safe.
unsafe impl Send for CfName {}
// SAFETY: as above; shared references only read.
unsafe impl Sync for CfName {}

impl CfName {
    pub fn new(s: &str) -> CfName {
        CfName(CFString::from_str(s))
    }

    pub fn cf(&self) -> &CFString {
        &self.0
    }
}

/// Name to CFString, filled from the names table and on demand for anything
/// else passed as a `&'static str`.
#[derive(Debug, Default)]
pub struct NameCache {
    map: RwLock<HashMap<&'static str, CfName>>,
}

impl NameCache {
    /// A cache holding every name of `fm_ax_api::names`.
    pub fn with_table() -> NameCache {
        let groups = [
            names::attr::ALL,
            names::param::ALL,
            names::action::ALL,
            names::role::ALL,
            names::subrole::ALL,
            names::notification::ALL,
        ];
        let mut map = HashMap::new();
        for n in groups.into_iter().flatten() {
            map.entry(*n).or_insert_with(|| CfName::new(n));
        }
        NameCache {
            map: RwLock::new(map),
        }
    }

    /// The CFString for `name`, made once.
    pub fn get(&self, name: &'static str) -> CfName {
        if let Some(n) = self.map.read().unwrap_or_else(|p| p.into_inner()).get(name) {
            return n.clone();
        }
        let mut w = self.map.write().unwrap_or_else(|p| p.into_inner());
        w.entry(name).or_insert_with(|| CfName::new(name)).clone()
    }

    /// How many names are cached.
    pub fn len(&self) -> usize {
        self.map.read().unwrap_or_else(|p| p.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The process-wide cache.
pub fn shared() -> &'static NameCache {
    static CACHE: OnceLock<NameCache> = OnceLock::new();
    CACHE.get_or_init(NameCache::with_table)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_ax_api::names::{action, attr, param, role};

    #[test]
    fn the_table_is_converted_up_front() {
        let c = NameCache::with_table();
        let total = names::attr::ALL.len()
            + names::param::ALL.len()
            + names::action::ALL.len()
            + names::role::ALL.len()
            + names::subrole::ALL.len()
            + names::notification::ALL.len();
        // Some names appear in two groups (AXUnknown, AXMenuBar, ...): one entry each.
        assert!(c.len() <= total && c.len() > total / 2, "{}", c.len());
        for n in [
            attr::AXRole,
            action::AXPress,
            role::AXWindow,
            param::AXStringForRange,
        ] {
            assert_eq!(c.get(n).cf().to_string(), n);
        }
    }

    #[test]
    fn a_name_is_made_once_and_reused() {
        let c = NameCache::with_table();
        let a = c.get(attr::AXTitle);
        let b = c.get(attr::AXTitle);
        // Same CF object, not just an equal string.
        assert!(std::ptr::eq(a.cf(), b.cf()));
        let before = c.len();
        let odd: &'static str = "AXFamiliarTestOnly";
        let x = c.get(odd);
        let y = c.get(odd);
        assert!(std::ptr::eq(x.cf(), y.cf()));
        assert_eq!(x.cf().to_string(), odd);
        assert_eq!(c.len(), before + 1);
    }

    #[test]
    fn the_shared_cache_works_across_threads() {
        let handles: Vec<_> = (0..4)
            .map(|_| std::thread::spawn(|| shared().get(attr::AXValue).cf().to_string()))
            .collect();
        for h in handles {
            assert_eq!(h.join().unwrap(), "AXValue");
        }
    }
}
