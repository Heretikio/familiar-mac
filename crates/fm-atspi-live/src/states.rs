//! AT-SPI state sets to the engine's booleans (package 1): ENABLED and
//! SENSITIVE to `AXEnabled`, FOCUSED, SELECTED, EXPANDED, CHECKED. In a
//! headless session ACTIVE and FOCUSED are stale or missing (LINUX-SPIKES
//! spike 2 finding 8), so frontmost is unknown unless proven: nothing here
//! reads ACTIVE.
//!
//! The Rust backend talks to the bus directly (no libatspi), so there is no
//! state cache to clear: every read is a fresh `GetState` (spike 2 finding
//! 9 matters only for Python harness code).

use atspi::{State, StateSet};
use fm_ax_api::AxErr;

use crate::{Conn, El};

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";

/// The element's state set (`GetState`). A `defunct` element is gone:
/// [`AxErr::InvalidElement`].
pub fn state_set(c: &Conn, el: &El) -> Result<StateSet, AxErr> {
    if el.is_none() {
        return Err(AxErr::InvalidElement);
    }
    let words: Vec<u32> = c.call(&el.bus, &el.path, ACCESSIBLE, "GetState", &())?;
    let set = from_words(&words);
    if set.contains(State::Defunct) {
        return Err(AxErr::InvalidElement);
    }
    Ok(set)
}

/// The state set from `GetState`'s two 32-bit words (low word first).
/// Bits this crate does not know are dropped.
pub fn from_words(words: &[u32]) -> StateSet {
    let lo = words.first().copied().unwrap_or(0) as u64;
    let hi = words.get(1).copied().unwrap_or(0) as u64;
    let bits = lo | (hi << 32);
    if let Ok(set) = StateSet::from_bits(bits) {
        return set;
    }
    // Keep the bits this crate knows, one at a time.
    let mut set = StateSet::empty();
    for i in 0..64u32 {
        if bits & (1u64 << i) != 0
            && let Ok(one) = StateSet::from_bits(1u64 << i)
        {
            set |= one;
        }
    }
    set
}

/// The element's AT-SPI state names (lower case, as `atspi::State` prints
/// them), for package 2's checks before and after an action.
pub fn state_names(c: &Conn, el: &El) -> Result<Vec<String>, AxErr> {
    Ok(names(state_set(c, el)?))
}

/// The names of a state set, in bit order.
pub fn names(set: StateSet) -> Vec<String> {
    set.iter().map(|s| s.to_static_str().to_string()).collect()
}

/// `AXEnabled`: either ENABLED or SENSITIVE. Toolkits set both together;
/// GTK4 clears both on an insensitive widget.
pub fn enabled(set: StateSet) -> bool {
    set.contains(State::Enabled) || set.contains(State::Sensitive)
}

/// `AXSelected`, only for an element that can be selected.
pub fn selected(set: StateSet) -> Option<bool> {
    (set.contains(State::Selectable) || set.contains(State::Selected))
        .then(|| set.contains(State::Selected))
}

/// `AXExpanded`, only for an element that can expand.
pub fn expanded(set: StateSet) -> Option<bool> {
    (set.contains(State::Expandable) || set.contains(State::Expanded))
        .then(|| set.contains(State::Expanded))
}

/// The AX value of a checkable element: 1 checked, 2 mixed, 0 off.
pub fn check_value(set: StateSet) -> i64 {
    if set.contains(State::Indeterminate) {
        2
    } else if set.contains(State::Checked) || set.contains(State::Pressed) {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(set: StateSet) -> [u32; 2] {
        let b = set.bits();
        [b as u32, (b >> 32) as u32]
    }

    #[test]
    fn words_round_trip() {
        let set =
            StateSet::new(State::Enabled | State::Sensitive | State::Focused | State::Checked);
        assert_eq!(from_words(&words(set)), set);
        // A high-word state survives (bits above 31).
        let high = StateSet::new(State::ReadOnly | State::Checkable);
        assert_eq!(from_words(&words(high)), high);
        assert_eq!(from_words(&[]), StateSet::empty());
    }

    #[test]
    fn unknown_bits_are_dropped_not_fatal() {
        let set = StateSet::new(State::Focused);
        let w = words(set);
        // Bit 63 is not a state.
        let got = from_words(&[w[0], w[1] | 0x8000_0000]);
        assert!(got.contains(State::Focused));
    }

    #[test]
    fn engine_booleans() {
        assert!(enabled(StateSet::new(State::Sensitive)));
        assert!(enabled(StateSet::new(State::Enabled)));
        assert!(!enabled(StateSet::new(State::Visible | State::Showing)));
        assert_eq!(selected(StateSet::new(State::Visible)), None);
        assert_eq!(selected(StateSet::new(State::Selectable)), Some(false));
        assert_eq!(
            selected(StateSet::new(State::Selectable | State::Selected)),
            Some(true)
        );
        assert_eq!(expanded(StateSet::empty()), None);
        assert_eq!(expanded(StateSet::new(State::Expandable)), Some(false));
        assert_eq!(
            expanded(StateSet::new(State::Expandable | State::Expanded)),
            Some(true)
        );
        assert_eq!(check_value(StateSet::new(State::Checked)), 1);
        assert_eq!(check_value(StateSet::new(State::Indeterminate)), 2);
        assert_eq!(check_value(StateSet::new(State::Checkable)), 0);
    }

    #[test]
    fn names_are_lower_case_words() {
        let n = names(StateSet::new(State::Focused | State::MultiLine));
        assert!(n.contains(&"focused".to_string()));
        assert!(n.contains(&"multi-line".to_string()));
    }
}
