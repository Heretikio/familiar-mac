//! The element handle (scaffold, fixed). An AT-SPI object is named by the
//! unique bus name of the app that owns it and its object path; equality and
//! hashing use both, so the same UI element is the same `El`.

use std::sync::Arc;

/// One accessible object: `(bus name, object path)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct El {
    /// The unique name of the app's connection on the accessibility bus
    /// (for example `:1.42`).
    pub bus: Arc<str>,
    /// The object path (for example `/org/a11y/atspi/accessible/root`).
    pub path: Arc<str>,
}

impl El {
    /// The path of an application's root object.
    pub const ROOT: &'static str = "/org/a11y/atspi/accessible/root";

    pub fn new(bus: impl Into<Arc<str>>, path: impl Into<Arc<str>>) -> El {
        El {
            bus: bus.into(),
            path: path.into(),
        }
    }

    /// The application root object of the app on `bus`.
    pub fn root(bus: impl Into<Arc<str>>) -> El {
        El::new(bus, El::ROOT)
    }

    /// An element that names nothing: every call on it fails with
    /// `InvalidElement` (what `app_element` returns for an unknown pid).
    pub fn none() -> El {
        El::new("", "")
    }

    pub fn is_none(&self) -> bool {
        self.bus.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn same_bus_and_path_is_the_same_element() {
        let a = El::new(":1.4", "/org/a11y/atspi/accessible/12");
        let b = El::new(String::from(":1.4"), "/org/a11y/atspi/accessible/12");
        let c = El::new(":1.5", "/org/a11y/atspi/accessible/12");
        assert_eq!(a, b);
        assert_ne!(a, c);
        let set: HashSet<El> = [a, b, c].into_iter().collect();
        assert_eq!(set.len(), 2);
        assert_eq!(El::root(":1.4").path.as_ref(), El::ROOT);
        assert!(El::none().is_none());
    }
}
