//! What an action changed (DESIGN 6.1): two shaped snapshots of the target
//! window, plus the app's window list, compared into change items that the
//! action report renders as `Changes:` and turns into a verdict.
//!
//! Also what a window shows now against this session's last read of it
//! (`mac_read diff`): the rendered lines compared by ref.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::Hash;

use crate::roles::quoted;
use crate::shape::{SNode, Shown};

/// The target window at one moment.
#[derive(Debug, Clone)]
pub(crate) struct Snap<E> {
    /// The window still exists.
    pub alive: bool,
    pub title: String,
    pub root: Option<SNode<E>>,
    /// The app's windows: handle, title, window id.
    pub windows: Vec<(E, String, Option<u32>)>,
    pub focused: Option<E>,
    /// The walk did not see the whole window (see `RawTree::partial`).
    pub partial: bool,
    /// The app's notifications from this moment, on a before snapshot
    /// (crate::settle); `None` on others and for apps not observed.
    pub mark: Option<crate::settle::Mark<E>>,
}

/// One observed change.
#[derive(Debug, Clone)]
pub(crate) enum Change<E> {
    WindowClosed(String),
    DialogClosed(SNode<E>),
    DialogOpened(SNode<E>),
    WindowOpened(String, Option<u32>),
    OtherWindowClosed(String),
    TitleNow(String),
    FocusMoved(SNode<E>),
    ValueNow(SNode<E>, String),
    /// The element's name (a static text's text) changed; the node is the
    /// new one, the string the old name.
    NameNow(SNode<E>, String),
    CheckedNow(SNode<E>, i64),
    EnabledNow(SNode<E>, bool),
    SelectedNow(SNode<E>, bool),
    ExpandedNow(SNode<E>, bool),
    Appeared(usize),
    Disappeared(usize),
}

impl<E: Clone> Change<E> {
    /// The verdict evidence when this is the first change.
    pub fn evidence(&self) -> String {
        match self {
            Change::WindowClosed(_) => "the window closed".into(),
            Change::DialogClosed(n) => format!("the {} is gone", n.role),
            Change::DialogOpened(n) => format!("a {} opened", n.role),
            Change::WindowOpened(..) => "a new window opened".into(),
            Change::OtherWindowClosed(_) => "a window closed".into(),
            Change::TitleNow(_) => "the window title changed".into(),
            Change::FocusMoved(_) => "focus moved".into(),
            Change::ValueNow(..) => "the value changed".into(),
            Change::NameNow(n, _) if n.ax_role == fm_ax_api::names::role::AXStaticText => {
                "the text changed".into()
            }
            Change::NameNow(..) => "the element's name changed".into(),
            Change::CheckedNow(..) => "the state changed".into(),
            Change::EnabledNow(..) | Change::SelectedNow(..) | Change::ExpandedNow(..) => {
                "the element's state changed".into()
            }
            Change::Appeared(_) | Change::Disappeared(_) => "the window content changed".into(),
        }
    }
}

/// A shaped node without its children.
pub(crate) fn shallow<E: Clone>(n: &SNode<E>) -> SNode<E> {
    let mut c = n.clone();
    c.children = Vec::new();
    c.more = 0;
    c
}

fn flatten<E: Clone + Eq + Hash>(root: &SNode<E>) -> (Vec<E>, HashMap<E, SNode<E>>) {
    let mut order = Vec::new();
    let mut map = HashMap::new();
    root.visit(&mut |n, _| {
        if !map.contains_key(&n.el) {
            order.push(n.el.clone());
            map.insert(n.el.clone(), shallow(n));
        }
    });
    (order, map)
}

fn subtree_els<E: Clone + Eq + Hash>(n: &SNode<E>) -> HashSet<E> {
    let mut s = HashSet::new();
    n.visit(&mut |c, _| {
        s.insert(c.el.clone());
    });
    s
}

fn find<'a, E: Eq>(root: &'a SNode<E>, el: &E) -> Option<&'a SNode<E>> {
    if &root.el == el {
        return Some(root);
    }
    root.children.iter().find_map(|c| find(c, el))
}

/// Compares two snapshots of one window.
pub(crate) fn diff<E: Clone + Eq + Hash>(before: &Snap<E>, after: &Snap<E>) -> Vec<Change<E>> {
    let mut out = Vec::new();
    let before_wins: HashSet<&E> = before.windows.iter().map(|w| &w.0).collect();
    let after_wins: HashSet<&E> = after.windows.iter().map(|w| &w.0).collect();
    let target_el = before.root.as_ref().map(|r| r.el.clone());
    if !after.alive {
        out.push(Change::WindowClosed(before.title.clone()));
    }
    for (e, t, id) in &after.windows {
        if !before_wins.contains(e) {
            out.push(Change::WindowOpened(t.clone(), *id));
        }
    }
    for (e, t, _) in &before.windows {
        if !after_wins.contains(e) && Some(e) != target_el.as_ref() {
            out.push(Change::OtherWindowClosed(t.clone()));
        }
    }
    let (Some(b), Some(a)) = (&before.root, &after.root) else {
        return out;
    };
    if !after.alive {
        return out;
    }
    // With a partial walk on either side, an element missing from one side
    // may simply not have been read, so appearing and disappearing (dialogs
    // included) prove nothing. Elements seen on both sides still compare.
    let complete = !before.partial && !after.partial;
    let (b_order, b_map) = flatten(b);
    let (a_order, a_map) = flatten(a);
    let mut skip_before: HashSet<E> = HashSet::new();
    let mut skip_after: HashSet<E> = HashSet::new();
    for el in &b_order {
        let n = &b_map[el];
        if complete && n.is_dialog() && !a_map.contains_key(el) {
            out.push(Change::DialogClosed(n.clone()));
            if let Some(full) = find(b, el) {
                skip_before.extend(subtree_els(full));
            }
        }
    }
    for el in &a_order {
        let n = &a_map[el];
        if complete && n.is_dialog() && !b_map.contains_key(el) {
            out.push(Change::DialogOpened(n.clone()));
            if let Some(full) = find(a, el) {
                skip_after.extend(subtree_els(full));
            }
        }
    }
    if after.title != before.title {
        out.push(Change::TitleNow(after.title.clone()));
    }
    if after.focused.is_some()
        && after.focused != before.focused
        && let Some(f) = after.focused.as_ref().and_then(|f| a_map.get(f))
    {
        out.push(Change::FocusMoved(f.clone()));
    }
    let mut appeared = 0;
    let mut disappeared = 0;
    for el in &a_order {
        let n = &a_map[el];
        let Some(o) = b_map.get(el) else {
            if !skip_after.contains(el) {
                appeared += 1;
            }
            continue;
        };
        // A label's text is its name (static text has no shown value), so
        // a label that changes after a press shows up here.
        if n.name != o.name {
            out.push(Change::NameNow(n.clone(), o.name.clone()));
        }
        if n.value != o.value {
            match &n.value {
                Shown::Toggle(t) => out.push(Change::CheckedNow(n.clone(), *t)),
                Shown::Text(s) | Shown::Num(s) => out.push(Change::ValueNow(n.clone(), s.clone())),
                Shown::None => out.push(Change::ValueNow(n.clone(), String::new())),
                Shown::Hidden => {}
            }
        }
        if n.disabled != o.disabled {
            out.push(Change::EnabledNow(n.clone(), !n.disabled));
        }
        if n.selected != o.selected {
            out.push(Change::SelectedNow(n.clone(), n.selected));
        }
        if n.expanded != o.expanded {
            out.push(Change::ExpandedNow(n.clone(), n.expanded));
        }
    }
    for el in &b_order {
        if !a_map.contains_key(el) && !skip_before.contains(el) {
            disappeared += 1;
        }
    }
    if complete && appeared > 0 {
        out.push(Change::Appeared(appeared));
    }
    if complete && disappeared > 0 {
        out.push(Change::Disappeared(disappeared));
    }
    out
}

/// One change as text; `label` gives an element's `[m<n>]`, `target` is the
/// element acted on (its own changes skip the element's name).
pub(crate) fn render_change<E: Clone + Eq>(
    c: &Change<E>,
    target: Option<&E>,
    label: &mut dyn FnMut(&SNode<E>) -> String,
) -> String {
    let who = |n: &SNode<E>, label: &mut dyn FnMut(&SNode<E>) -> String| -> String {
        if Some(&n.el) == target {
            String::new()
        } else {
            format!("{} [{}] ", n.label(), label(n))
        }
    };
    match c {
        Change::WindowClosed(t) => format!("window {} closed", quoted(t, 60)),
        Change::DialogClosed(n) => format!("{} closed", n.label()),
        Change::DialogOpened(n) => format!("{} [{}] opened", n.label(), label(n)),
        Change::WindowOpened(t, id) => match id {
            Some(id) => format!("window {} opened (w{id})", quoted(t, 60)),
            None => format!("window {} opened", quoted(t, 60)),
        },
        Change::OtherWindowClosed(t) => format!("window {} closed", quoted(t, 60)),
        Change::TitleNow(t) => format!("window title now {}", quoted(t, 80)),
        Change::FocusMoved(n) => format!("focus moved to {} [{}]", n.label(), label(n)),
        Change::ValueNow(n, v) => format!("{}value now {}", who(n, label), quoted(v, 80)),
        Change::NameNow(n, old) => {
            let mut was = n.clone();
            was.name = old.clone();
            if n.ax_role == fm_ax_api::names::role::AXStaticText {
                // Text has no ref of its own: name it by what it said.
                format!("{} now {}", was.label(), quoted(&n.name, 80))
            } else if Some(&n.el) == target {
                format!("now named {}", quoted(&n.name, 80))
            } else {
                format!(
                    "{} [{}] now named {}",
                    was.label(),
                    label(n),
                    quoted(&n.name, 80)
                )
            }
        }
        Change::CheckedNow(n, t) => format!(
            "{}checked now {}",
            who(n, label),
            match t {
                0 => "false",
                1 => "true",
                _ => "mixed",
            }
        ),
        Change::EnabledNow(n, on) => {
            format!(
                "{}now {}",
                who(n, label),
                if *on { "enabled" } else { "disabled" }
            )
        }
        Change::SelectedNow(n, on) => {
            format!(
                "{}now {}",
                who(n, label),
                if *on { "selected" } else { "not selected" }
            )
        }
        Change::ExpandedNow(n, on) => {
            format!(
                "{}now {}",
                who(n, label),
                if *on { "expanded" } else { "collapsed" }
            )
        }
        Change::Appeared(k) => format!("{k} element{} appeared", if *k == 1 { "" } else { "s" }),
        Change::Disappeared(k) => {
            format!("{k} element{} disappeared", if *k == 1 { "" } else { "s" })
        }
    }
}

/// Windows whose last read a session keeps for `mac_read diff`.
pub(crate) const READ_MEMORY: usize = 8;

/// One read as rendered, for the next `mac_read diff`.
#[derive(Debug, Clone)]
pub(crate) struct LastRead<E> {
    pub window: E,
    /// The ref read with `ref_id`, or `None` for the whole window.
    pub scope: Option<u64>,
    /// The settings that shape the lines (filter, depth, paging, values).
    pub settings: String,
    pub title: String,
    pub root_line: String,
    /// The focused element as `text field "Name:" [m1]`.
    pub focus: Option<String>,
    /// Every line under the root with its ref.
    pub lines: Vec<(Option<String>, String)>,
    /// The walk did not see the whole window.
    pub partial: bool,
}

/// A session's last reads, most recent last, at most [`READ_MEMORY`].
#[derive(Debug)]
pub(crate) struct ReadMemory<E> {
    reads: VecDeque<LastRead<E>>,
}

impl<E> Default for ReadMemory<E> {
    fn default() -> Self {
        ReadMemory {
            reads: VecDeque::new(),
        }
    }
}

impl<E: PartialEq> ReadMemory<E> {
    pub fn get(&self, window: &E, scope: Option<u64>) -> Option<&LastRead<E>> {
        self.reads
            .iter()
            .find(|r| &r.window == window && r.scope == scope)
    }

    pub fn put(&mut self, r: LastRead<E>) {
        self.reads
            .retain(|o| !(o.window == r.window && o.scope == r.scope));
        self.reads.push_back(r);
        while self.reads.len() > READ_MEMORY {
            self.reads.pop_front();
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.reads.len()
    }
}

/// A line without the marks focus puts on it.
fn without_focus(l: &str) -> String {
    let l = l
        .replace(" (listed because it has focus)", "")
        .replace(" focused:", ":");
    match l.strip_suffix(" focused") {
        Some(x) => x.to_string(),
        None => l.replace(" focused ", " "),
    }
}

/// The lines that differ, in reading order: `~ ` changed (same ref, new
/// line), `+ ` added, then `- ` removed (left out when `removed` is false,
/// after a partial walk). Lines that differ only in where focus is are left
/// to the focus line.
pub(crate) fn diff_lines(
    old: &[(Option<String>, String)],
    new: &[(Option<String>, String)],
    removed: bool,
) -> Vec<String> {
    fn keyed(lines: &[(Option<String>, String)]) -> Vec<(String, &str)> {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        lines
            .iter()
            .map(|(k, l)| match k {
                Some(r) => (format!("r:{r}"), l.as_str()),
                None => {
                    let c = seen.entry(l.as_str()).or_insert(0);
                    *c += 1;
                    (format!("t:{c}:{l}"), l.as_str())
                }
            })
            .collect()
    }
    let o = keyed(old);
    let n = keyed(new);
    let om: HashMap<&str, &str> = o.iter().map(|(k, l)| (k.as_str(), *l)).collect();
    let nk: HashSet<&str> = n.iter().map(|(k, _)| k.as_str()).collect();
    let mut out = Vec::new();
    for (k, l) in &n {
        match om.get(k.as_str()) {
            Some(before) if before == l => {}
            Some(before) if without_focus(before) == without_focus(l) => {}
            Some(_) => out.push(format!("~{l}")),
            None => out.push(format!("+{l}")),
        }
    }
    if removed {
        for (k, l) in &o {
            if !nk.contains(k.as_str()) {
                out.push(format!("-{l}"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ls(v: &[(&str, &str)]) -> Vec<(Option<String>, String)> {
        v.iter()
            .map(|(k, l)| ((!k.is_empty()).then(|| k.to_string()), l.to_string()))
            .collect()
    }

    #[test]
    fn lines_compare_by_ref() {
        let old = ls(&[
            ("m1", r#" text field "Name" [m1] focused value="a""#),
            ("m2", r#" button "OK" [m2]"#),
            ("", r#" text "Ready""#),
            ("m3", r#" button "Gone" [m3]"#),
        ]);
        let new = ls(&[
            ("m1", r#" text field "Name" [m1] value="b""#),
            ("m2", r#" button "OK" [m2] focused"#),
            ("", r#" text "Done""#),
        ]);
        assert_eq!(
            diff_lines(&old, &new, true),
            vec![
                r#"~ text field "Name" [m1] value="b""#,
                r#"+ text "Done""#,
                r#"- text "Ready""#,
                r#"- button "Gone" [m3]"#,
            ]
        );
        assert_eq!(diff_lines(&old, &new, false).len(), 2);
        assert!(diff_lines(&new, &new, true).is_empty());
    }

    #[test]
    fn memory_keeps_the_last_eight_windows() {
        let mut m: ReadMemory<u32> = ReadMemory::default();
        for w in 0..10 {
            m.put(LastRead {
                window: w,
                scope: None,
                settings: String::new(),
                title: String::new(),
                root_line: String::new(),
                focus: None,
                lines: Vec::new(),
                partial: false,
            });
        }
        assert_eq!(m.len(), READ_MEMORY);
        assert!(m.get(&0, None).is_none());
        assert!(m.get(&9, None).is_some());
        assert!(m.get(&9, Some(3)).is_none());
    }
}
