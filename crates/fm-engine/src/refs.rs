//! Element refs (DESIGN 7): `m<n>` numbers that are never reused, keyed by
//! element equality, with a fingerprint so a recreated element keeps its
//! number, per-window bookkeeping for closing and eviction, and tombstones
//! so a dropped ref says why it is stale.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;

use fm_ax_api::Rect;

/// Which app process a ref belongs to: pid plus start time, so a reused pid
/// never matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct AppKey {
    pub pid: i32,
    pub start: u64,
}

/// What identifies an element besides its handle.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Fingerprint {
    pub ax_role: String,
    pub subrole: Option<String>,
    pub identifier: Option<String>,
    pub name: String,
    /// The first 40 characters of the value.
    pub value40: String,
    /// Child-index path from the window.
    pub path: Vec<u32>,
    pub frame: Option<Rect>,
    /// The short role word, for messages.
    pub role: String,
    /// A row's or cell's place and text (`row 3: Invoice 1042 | 12 Mar`,
    /// `row 3 cell 2: 12 Mar`), when it was read in its table or list.
    pub slot: Option<String>,
}

impl Fingerprint {
    /// `button "Save"`.
    pub fn label(&self) -> String {
        if self.name.is_empty() {
            self.role.clone()
        } else {
            format!(
                "{} {}",
                self.role,
                crate::roles::quoted(&self.name, crate::shape::NAME_CUT)
            )
        }
    }

    /// Tier 1: the same identifier (and role).
    fn same_identifier(&self, other: &Fingerprint) -> bool {
        matches!((&self.identifier, &other.identifier), (Some(a), Some(b)) if !a.is_empty() && a == b)
            && self.ax_role == other.ax_role
    }

    /// Tier 2: the same role, name and path (identifiers, when both have
    /// one, agree).
    fn same_place(&self, other: &Fingerprint) -> bool {
        let ids_agree = match (&self.identifier, &other.identifier) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        ids_agree
            && self.ax_role == other.ax_role
            && self.subrole == other.subrole
            && self.name == other.name
            && self.path == other.path
    }

    /// Tier 3: the same row index and cell texts (rows and cells only).
    fn same_slot(&self, other: &Fingerprint) -> bool {
        self.slot.is_some() && self.slot == other.slot && self.ax_role == other.ax_role
    }
}

/// What one complete read covered, so the ladder takes over only refs
/// whose element the read would have seen: a recreated element leaves its
/// old ref unseen, while an element the read never looked at (outside the
/// part read, or below an element whose children were left out) proves
/// nothing.
#[derive(Debug, Clone)]
pub(crate) struct Coverage<E> {
    /// Every element the read saw or saw listed.
    pub seen: HashSet<E>,
    /// The path of the read's root: refs outside it were not looked at.
    pub root: Vec<u32>,
    /// Paths whose children the read left out.
    pub cut: HashSet<Vec<u32>>,
    /// How many elements of the read carry each identifier: tier 1 takes
    /// over a ref only for an identifier one element of the read carries
    /// (every cell of a table column shares the column's identifier). An
    /// identifier missing here counts as unique.
    pub ids: HashMap<String, usize>,
}

impl<E: Eq + Hash> Coverage<E> {
    /// A read of the whole window that left nothing out.
    #[cfg(test)]
    pub fn all(seen: HashSet<E>) -> Self {
        Coverage {
            seen,
            root: Vec::new(),
            cut: HashSet::new(),
            ids: HashMap::new(),
        }
    }

    /// True when no other element of the read carries `fp`'s identifier.
    fn unique_id(&self, fp: &Fingerprint) -> bool {
        fp.identifier
            .as_ref()
            .is_none_or(|id| self.ids.get(id).copied().unwrap_or(0) <= 1)
    }

    /// True when the read looked where `r` was and did not find it.
    fn missed(&self, el: &E, path: &[u32]) -> bool {
        !self.seen.contains(el)
            && path.starts_with(&self.root)
            && !(0..path.len()).any(|k| self.cut.contains(&path[..k]))
    }
}

/// One ref.
#[derive(Debug, Clone)]
pub(crate) struct RefRecord<E> {
    pub n: u64,
    pub app: AppKey,
    pub window: E,
    pub el: E,
    pub fp: Fingerprint,
}

/// Why a ref is no longer held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dropped {
    WindowClosed,
    Evicted,
    AppQuit,
}

/// One session's refs.
#[derive(Debug)]
pub(crate) struct RefStore<E> {
    by_el: HashMap<E, u64>,
    recs: BTreeMap<u64, RefRecord<E>>,
    dropped: HashMap<u64, Dropped>,
    /// Window handle to the order in which this session first saw it.
    windows: HashMap<E, u64>,
    next_window: u64,
}

impl<E> Default for RefStore<E> {
    fn default() -> Self {
        RefStore {
            by_el: HashMap::new(),
            recs: BTreeMap::new(),
            dropped: HashMap::new(),
            windows: HashMap::new(),
            next_window: 0,
        }
    }
}

impl<E: Clone + Eq + Hash> RefStore<E> {
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.recs.len()
    }

    pub fn get(&self, n: u64) -> Option<&RefRecord<E>> {
        self.recs.get(&n)
    }

    pub fn dropped(&self, n: u64) -> Option<Dropped> {
        self.dropped.get(&n).copied()
    }

    /// True while any ref belongs to `app`.
    pub fn has_app(&self, app: AppKey) -> bool {
        self.recs.values().any(|r| r.app == app)
    }

    pub fn knows(&self, n: u64) -> bool {
        self.recs.contains_key(&n) || self.dropped.contains_key(&n)
    }

    /// The ref for `el`, keeping the number of the same element or of a
    /// recreated one, else a new number from `next`. A recreated element is
    /// a ref of the same window that this read looked for and did not see
    /// (see [`Coverage`]), found by the first of these that matches exactly
    /// one candidate: the same identifier; the same role, name and path;
    /// the same row index and cell texts. `seen` is what the current read
    /// covered when it was complete; pass `None` after a partial read so no
    /// unseen ref is taken over.
    pub fn assign(
        &mut self,
        app: AppKey,
        window: &E,
        el: &E,
        fp: Fingerprint,
        seen: Option<&Coverage<E>>,
        next: &mut dyn FnMut() -> u64,
    ) -> u64 {
        if let Some(n) = self.by_el.get(el).copied() {
            if let Some(r) = self.recs.get_mut(&n) {
                // A read without the table's context keeps the known slot.
                let slot = fp.slot.clone().or_else(|| r.fp.slot.take());
                r.fp = fp;
                r.fp.slot = slot;
                r.window = window.clone();
                r.app = app;
            }
            return n;
        }
        if let Some(seen) = seen {
            let pool: Vec<&RefRecord<E>> = self
                .recs
                .values()
                .filter(|r| r.app == app && &r.window == window && seen.missed(&r.el, &r.fp.path))
                .collect();
            // Tier 1 only for an identifier no other element of this read
            // carries: else the first of several cells in a column would
            // take the ref of whichever cell the agent had.
            let unique = seen.unique_id(&fp);
            let tiers: [&dyn Fn(&Fingerprint) -> bool; 3] = [
                &|f| unique && f.same_identifier(&fp),
                &|f| f.same_place(&fp),
                &|f| f.same_slot(&fp),
            ];
            let mut found = None;
            for t in tiers {
                let m: Vec<u64> = pool.iter().filter(|r| t(&r.fp)).map(|r| r.n).collect();
                if let [n] = m[..] {
                    found = Some(n);
                    break;
                }
            }
            if let Some(n) = found {
                self.rebind(n, el.clone(), Some(fp));
                return n;
            }
        }
        let n = next();
        self.note_window(window);
        self.by_el.insert(el.clone(), n);
        self.recs.insert(
            n,
            RefRecord {
                n,
                app,
                window: window.clone(),
                el: el.clone(),
                fp,
            },
        );
        n
    }

    fn note_window(&mut self, window: &E) {
        if !self.windows.contains_key(window) {
            self.windows.insert(window.clone(), self.next_window);
            self.next_window += 1;
        }
    }

    /// Points ref `n` at a new handle (found again, or recreated).
    pub fn rebind(&mut self, n: u64, el: E, fp: Option<Fingerprint>) {
        if let Some(r) = self.recs.get_mut(&n) {
            self.by_el.remove(&r.el);
            r.el = el.clone();
            if let Some(fp) = fp {
                r.fp = fp;
            }
            self.by_el.insert(el, n);
        }
    }

    /// Drops every ref of a window.
    pub fn drop_window(&mut self, window: &E, why: Dropped) {
        let ns: Vec<u64> = self
            .recs
            .values()
            .filter(|r| &r.window == window)
            .map(|r| r.n)
            .collect();
        for n in ns {
            self.drop_one(n, why);
        }
        self.windows.remove(window);
    }

    /// Drops every ref of an app process.
    pub fn drop_app(&mut self, app: AppKey, why: Dropped) {
        let ns: Vec<u64> = self
            .recs
            .values()
            .filter(|r| r.app == app)
            .map(|r| r.n)
            .collect();
        for n in ns {
            self.drop_one(n, why);
        }
    }

    fn drop_one(&mut self, n: u64, why: Dropped) {
        if let Some(r) = self.recs.remove(&n) {
            self.by_el.remove(&r.el);
            self.dropped.insert(n, why);
        }
    }

    /// Keeps at most `cap` refs by dropping whole windows, oldest first,
    /// sparing `current` while any other window holds refs.
    pub fn evict(&mut self, cap: usize, current: &E) {
        while self.recs.len() > cap {
            let mut held: Vec<(u64, E)> = Vec::new();
            for r in self.recs.values() {
                let seq = self.windows.get(&r.window).copied().unwrap_or(0);
                if !held.iter().any(|(_, w)| *w == r.window) {
                    held.push((seq, r.window.clone()));
                }
            }
            held.sort_by_key(|(s, _)| *s);
            match held.into_iter().find(|(_, w)| w != current) {
                Some((_, w)) => {
                    let ns: Vec<u64> = self
                        .recs
                        .values()
                        .filter(|r| r.window == w)
                        .map(|r| r.n)
                        .collect();
                    for n in ns {
                        self.drop_one(n, Dropped::Evicted);
                    }
                    self.windows.remove(&w);
                }
                None => {
                    // Only the current window is left: drop its oldest refs.
                    let extra = self.recs.len() - cap;
                    let ns: Vec<u64> = self.recs.keys().take(extra).copied().collect();
                    for n in ns {
                        self.drop_one(n, Dropped::Evicted);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(name: &str, path: &[u32]) -> Fingerprint {
        Fingerprint {
            ax_role: "AXButton".into(),
            subrole: None,
            identifier: None,
            name: name.into(),
            value40: String::new(),
            path: path.to_vec(),
            frame: None,
            role: "button".into(),
            slot: None,
        }
    }

    const APP: AppKey = AppKey { pid: 1, start: 1 };

    #[test]
    fn same_element_same_number_and_new_numbers_count_up() {
        let mut s: RefStore<u32> = RefStore::default();
        let mut c = 0;
        let mut next = || {
            c += 1;
            c
        };
        let a = s.assign(APP, &100, &1, fp("A", &[0]), None, &mut next);
        let b = s.assign(APP, &100, &2, fp("B", &[1]), None, &mut next);
        let a2 = s.assign(APP, &100, &1, fp("A", &[0]), None, &mut next);
        assert_eq!((a, b, a2), (1, 2, 1));
        // A recreated element (new handle, same role, name and path) keeps its number.
        let seen = Coverage::all([2, 3].into_iter().collect());
        let a3 = s.assign(APP, &100, &3, fp("A", &[0]), Some(&seen), &mut next);
        assert_eq!(a3, 1);
        assert_eq!(s.get(1).unwrap().el, 3);
        // Not after a partial read.
        let d = s.assign(APP, &100, &4, fp("B", &[1]), None, &mut next);
        assert_eq!(d, 3);
    }

    #[test]
    fn recreation_tiers_identifier_then_place_then_row_slot() {
        let mut s: RefStore<u32> = RefStore::default();
        let mut c = 0;
        let mut next = || {
            c += 1;
            c
        };
        let cell = |path: &[u32], slot: &str| Fingerprint {
            ax_role: "AXCell".into(),
            identifier: Some("NameCell".into()),
            slot: Some(slot.into()),
            ..fp("", path)
        };
        // Two cells share a column identifier: tier 1 is not unique, so the
        // path decides (tier 2).
        let a = s.assign(
            APP,
            &100,
            &1,
            cell(&[0, 0], "row 1 cell 1: A"),
            None,
            &mut next,
        );
        let b = s.assign(
            APP,
            &100,
            &2,
            cell(&[1, 0], "row 2 cell 1: B"),
            None,
            &mut next,
        );
        let seen = Coverage::all([3, 4].into_iter().collect());
        assert_eq!(
            s.assign(
                APP,
                &100,
                &3,
                cell(&[1, 0], "row 2 cell 1: B"),
                Some(&seen),
                &mut next
            ),
            b
        );
        // The path moved: b was taken over already, so a is the only ref
        // left with this identifier, and tier 1 (unique in this read: the
        // map is empty) takes it before the row slot is looked at.
        assert_eq!(
            s.assign(
                APP,
                &100,
                &4,
                cell(&[5, 0], "row 1 cell 1: A"),
                Some(&seen),
                &mut next
            ),
            a
        );
        // Nothing left to match: a new number.
        let seen = Coverage::all([3, 4, 5].into_iter().collect());
        assert_eq!(
            s.assign(
                APP,
                &100,
                &5,
                cell(&[9, 0], "row 9 cell 1: Z"),
                Some(&seen),
                &mut next
            ),
            3
        );
    }

    #[test]
    fn a_column_identifier_shared_in_the_read_does_not_move_a_ref_to_another_row() {
        let mut s: RefStore<u32> = RefStore::default();
        let mut c = 0;
        let mut next = || {
            c += 1;
            c
        };
        let cell = |path: &[u32], slot: &str| Fingerprint {
            ax_role: "AXCell".into(),
            identifier: Some("NameCell".into()),
            slot: Some(slot.into()),
            ..fp(slot, path)
        };
        // Only Ada's cell has a ref (from a mac_find).
        let ada = s.assign(
            APP,
            &100,
            &1,
            cell(&[0, 4, 0], "row 5 cell 1: Ada"),
            None,
            &mut next,
        );
        // A reload recreates every cell; the read sees Bob's first.
        let seen = Coverage {
            ids: [("NameCell".to_string(), 2)].into_iter().collect(),
            ..Coverage::all([10, 11].into_iter().collect())
        };
        let bob = s.assign(
            APP,
            &100,
            &10,
            cell(&[0, 0, 0], "row 1 cell 1: Bob"),
            Some(&seen),
            &mut next,
        );
        assert_ne!(bob, ada, "Bob's cell took Ada's ref");
        let ada2 = s.assign(
            APP,
            &100,
            &11,
            cell(&[0, 4, 0], "row 5 cell 1: Ada"),
            Some(&seen),
            &mut next,
        );
        assert_eq!(ada2, ada);
        // A unique identifier in the read still decides at tier 1.
        let mut s: RefStore<u32> = RefStore::default();
        let a = s.assign(APP, &100, &1, cell(&[0, 4, 0], "x"), None, &mut next);
        let seen = Coverage {
            ids: [("NameCell".to_string(), 1)].into_iter().collect(),
            ..Coverage::all([20].into_iter().collect())
        };
        assert_eq!(
            s.assign(APP, &100, &20, cell(&[9], "y"), Some(&seen), &mut next),
            a
        );
    }

    #[test]
    fn only_refs_the_read_looked_for_are_taken_over() {
        let mut s: RefStore<u32> = RefStore::default();
        let mut c = 0;
        let mut next = || {
            c += 1;
            c
        };
        let cell = |path: &[u32]| Fingerprint {
            ax_role: "AXCell".into(),
            identifier: Some("NameCell".into()),
            ..fp("", path)
        };
        // Row 2's cell has a ref; then row 3 is read on its own.
        let a = s.assign(APP, &100, &1, cell(&[4, 1, 0]), None, &mut next);
        let row3 = Coverage {
            seen: [7].into_iter().collect(),
            root: vec![4, 2],
            cut: HashSet::new(),
            ids: HashMap::new(),
        };
        let b = s.assign(APP, &100, &7, cell(&[4, 2, 0]), Some(&row3), &mut next);
        assert_ne!(a, b, "row 3's cell took row 2's ref");
        // A window read that left row 2's cells out does not take them over.
        let win = Coverage {
            seen: [8].into_iter().collect(),
            root: Vec::new(),
            cut: [vec![4, 1], vec![4, 2]].into_iter().collect(),
            ids: HashMap::new(),
        };
        let d = s.assign(APP, &100, &8, cell(&[4, 5, 0]), Some(&win), &mut next);
        assert!(d != a && d != b);
        // Row 2 read again with a recreated cell: the ref comes back.
        let row2 = Coverage {
            seen: [9].into_iter().collect(),
            root: vec![4, 1],
            cut: HashSet::new(),
            ids: HashMap::new(),
        };
        assert_eq!(
            s.assign(APP, &100, &9, cell(&[4, 1, 0]), Some(&row2), &mut next),
            a
        );
    }

    #[test]
    fn eviction_drops_the_oldest_window_first() {
        let mut s: RefStore<u32> = RefStore::default();
        let mut c = 0;
        let mut next = || {
            c += 1;
            c
        };
        for i in 0..4 {
            s.assign(
                APP,
                &100,
                &(10 + i),
                fp(&format!("a{i}"), &[i]),
                None,
                &mut next,
            );
        }
        for i in 0..4 {
            s.assign(
                APP,
                &200,
                &(20 + i),
                fp(&format!("b{i}"), &[i]),
                None,
                &mut next,
            );
        }
        s.evict(5, &200);
        assert_eq!(s.len(), 4);
        assert_eq!(s.dropped(1), Some(Dropped::Evicted));
        assert!(s.get(5).is_some());
        s.drop_window(&200, Dropped::WindowClosed);
        assert_eq!(s.len(), 0);
        assert_eq!(s.dropped(5), Some(Dropped::WindowClosed));
        assert!(s.knows(5) && !s.knows(99));
    }
}
