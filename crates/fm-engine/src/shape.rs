//! Tree shaping and the one-line-per-element format of DESIGN 6.3.
//!
//! Rules, in order:
//! 1. drop zero-size and off-window elements (unless `filter: all`);
//! 2. hoist through anonymous containers with no name and no action;
//! 3. fold static text children into an unnamed parent's name;
//! 4. cap children per container at 50 with a continuation line naming the
//!    next `mac_read ref_id=.. offset=..` call (paging, M2);
//! 5. collapse menus: closed menus vanish, the menu bar is one line;
//! 6. always keep the focused element and any sheet, alert or popover;
//! 7. drop a text that only labels its neighbour (the neighbour carries the name);
//! 8. render the rows of tables, outlines and lists on one line each, under
//!    a header of column titles, with outline levels as indent (M2; not
//!    with `filter: all`, which shows the raw structure).
//!
//! Shaping is pure: it works on a walked [`RawTree`] and never calls AX.

use fm_proto::os::{TOOL_PREFIX, localize};
use std::collections::HashSet;
use std::hash::Hash;

use fm_ax_api::Rect;
use fm_ax_api::names::role;
use fm_proto::tools::ReadFilter;

use crate::paging::{self, Hidden, Page};
use crate::roles::{self, quoted};
use crate::table::{self, RowInfo};
use crate::walk::{RawNode, intersects};

/// Children shown per container before a continuation line.
pub(crate) const CHILD_CAP: usize = 50;
/// Values longer than this are cut unless `full_values`.
pub(crate) const VALUE_CUT: usize = 80;
/// Names longer than this are cut.
pub(crate) const NAME_CUT: usize = 80;
/// Static text folded into a parent's name may be at most this long.
const FOLD_MAX: usize = 120;

/// How a value is shown.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Shown {
    None,
    Text(String),
    Num(String),
    /// 0 off, 1 on, 2 mixed.
    Toggle(i64),
    /// Password fields, under every setting.
    Hidden,
}

/// One shaped element.
#[derive(Debug, Clone)]
pub(crate) struct SNode<E> {
    pub el: E,
    pub ax_role: String,
    pub subrole: Option<String>,
    pub role: String,
    pub name: String,
    /// The name before folding, as fingerprints and the ref ladder see it.
    pub raw_name: String,
    /// The value's first 40 characters, for fingerprints.
    pub value40: String,
    pub value: Shown,
    pub url: Option<String>,
    pub identifier: Option<String>,
    pub disabled: bool,
    pub focused: bool,
    pub selected: bool,
    pub expanded: bool,
    /// An outline row that can be opened and is closed.
    pub collapsed: bool,
    pub default: bool,
    /// The cancel button of its window or sheet (not rendered).
    pub cancel: bool,
    pub offscreen: bool,
    /// The visible part of the scroll areas above the element (their
    /// frames intersected, global points), as the walk read them: an
    /// element outside it scrolled out of view even when it is inside the
    /// window's frame.
    pub clip: Option<Rect>,
    pub frame: Option<Rect>,
    pub actions: Vec<String>,
    pub path: Vec<u32>,
    pub children: Vec<SNode<E>>,
    /// Children left out after the shown ones (the cap, or paging).
    pub more: usize,
    /// Children left out before the shown ones (paging, scrolled rows).
    pub before: usize,
    /// The offset of the first child after the shown ones.
    pub next: usize,
    /// `more` is a lower bound: the walk stopped inside this container.
    pub more_at_least: bool,
    /// Collapsed menu bar: rendered as one line pointing at mac_menu.
    pub collapsed_menu_bar: bool,
    /// A row of a table, outline or list: rendered on one line.
    pub row: Option<RowInfo>,
    /// A table, outline or list whose children are rows.
    pub row_container: bool,
    /// Column titles of a table or outline.
    pub header: Option<Vec<String>>,
    /// A row's or cell's place and text (`row 3: ...`), for refs kept
    /// through recreation.
    pub slot: Option<String>,
    /// `Rows 51 to 100 of 500.` on a paged read.
    pub page_note: Option<String>,
}

impl<E: Clone> SNode<E> {
    /// Whether the element gets an `m` ref when shown.
    pub fn wants_ref(&self) -> bool {
        self.row.is_some()
            || roles::has_meaningful_action(&self.actions)
            || roles::is_control_role(&self.ax_role)
            || roles::is_ref_container(&self.ax_role)
            || roles::is_dialog_role(&self.ax_role, self.subrole.as_deref())
            || self.focused
            || (!self.name.is_empty()
                && roles::is_anonymous_container_role(&self.ax_role)
                && self.ax_role != role::AXUnknown)
    }

    pub fn is_dialog(&self) -> bool {
        roles::is_dialog_role(&self.ax_role, self.subrole.as_deref())
    }

    /// Depth-first over this subtree.
    pub fn visit<'a>(&'a self, f: &mut dyn FnMut(&'a SNode<E>, usize)) {
        fn rec<'a, E>(n: &'a SNode<E>, d: usize, f: &mut dyn FnMut(&'a SNode<E>, usize)) {
            f(n, d);
            for c in &n.children {
                rec(c, d + 1, f);
            }
        }
        rec(self, 0, f);
    }

    /// `button "Save"`, the way changes and hits name an element.
    pub fn label(&self) -> String {
        if self.name.is_empty() {
            self.role.clone()
        } else {
            format!("{} {}", self.role, quoted(&self.name, NAME_CUT))
        }
    }
}

/// Shaping options.
#[derive(Debug, Clone)]
pub(crate) struct ShapeOpts<E> {
    pub filter: ReadFilter,
    pub visible_only: bool,
    /// The window frame in global points.
    pub window: Option<Rect>,
    /// The app's focused element, always kept.
    pub focused: Option<E>,
}

struct Ctx<'a, E> {
    opts: &'a ShapeOpts<E>,
    defaults: HashSet<E>,
    cancels: HashSet<E>,
}

/// Shapes a walked tree. The root is always kept.
pub(crate) fn shape<E: Clone + Eq + Hash>(root: &RawNode<E>, opts: &ShapeOpts<E>) -> SNode<E> {
    shape_page(root, opts, None)
}

/// Shapes a walked tree, showing one page of the root's children.
pub(crate) fn shape_page<E: Clone + Eq + Hash>(
    root: &RawNode<E>,
    opts: &ShapeOpts<E>,
    page: Option<Page>,
) -> SNode<E> {
    let mut defaults = HashSet::new();
    let mut cancels = HashSet::new();
    root.visit(&mut |n, _| {
        if let Some(d) = &n.default_button {
            defaults.insert(d.clone());
        }
        if let Some(c) = &n.cancel_button {
            cancels.insert(c.clone());
        }
    });
    let cx = Ctx {
        opts,
        defaults,
        cancels,
    };
    let mut node = base(&cx, root);
    if opts.filter != ReadFilter::All && table::is_row_container(root) {
        shape_rows(&cx, root, &mut node, page);
        if let Some(p) = page {
            let total = node.next + node.more;
            let what = if node.row_container {
                "Rows"
            } else {
                "Children"
            };
            let count = Count {
                total,
                cut: root.meta.rows_cut,
                exact: root.meta.row_total.is_some(),
            };
            node.page_note = Some(page_note(p, node.before, node.next, count, what));
        }
        return node;
    }
    node.children = root
        .children
        .iter()
        .flat_map(|c| shape_rec(&cx, c))
        .collect();
    if opts.filter != ReadFilter::All {
        drop_labels(&mut node.children);
    }
    if opts.filter == ReadFilter::Interactive {
        node.children.retain(|c| !is_plain_text(c) || c.focused);
    }
    match page {
        Some(p) => {
            let total = node.children.len();
            let before = p.offset.min(total);
            let kept: Vec<SNode<E>> = node.children.drain(..).skip(before).take(p.limit).collect();
            node.before = before;
            node.next = before + kept.len();
            node.more = total - node.next;
            node.children = kept;
            let count = Count {
                total,
                cut: false,
                exact: true,
            };
            node.page_note = Some(page_note(p, before, node.next, count, "Children"));
        }
        None => cap_children(&mut node),
    }
    node
}

/// How many children a paged container has, and how sure that is.
#[derive(Debug, Clone, Copy)]
struct Count {
    total: usize,
    /// The walk stopped inside the container.
    cut: bool,
    /// The total comes from the app (AXRows), not from counting.
    exact: bool,
}

/// `Rows 51 to 100 of 500.`
fn page_note(p: Page, before: usize, next: usize, c: Count, what: &str) -> String {
    let lower = what.to_lowercase();
    let total = roles::thousands(c.total);
    if next > before {
        let of = if c.cut && !c.exact {
            format!("at least {total}")
        } else {
            total
        };
        format!(
            "{what} {} to {} of {of}.",
            roles::thousands(before + 1),
            roles::thousands(next)
        )
    } else if c.cut && c.exact {
        format!(
            "No {lower} at offset {} were read: reading stopped first (there are {total}).",
            roles::thousands(p.offset)
        )
    } else if c.cut {
        format!(
            "No {lower} at offset {}: reading stopped after {total} {lower}, before that offset, so it cannot say how many there are; use {TOOL_PREFIX}find to reach {lower} further down.",
            roles::thousands(p.offset)
        )
    } else {
        format!(
            "No {lower} at offset {} (there are {total}).",
            roles::thousands(p.offset)
        )
    }
}

/// Rule 8: the children of a table, outline or list. Columns become the
/// header; rows become one-line rows: the visible ones up to the cap, or
/// the page asked for; the rest are counted for the continuation line.
fn shape_rows<E: Clone + Eq + Hash>(
    cx: &Ctx<'_, E>,
    raw: &RawNode<E>,
    node: &mut SNode<E>,
    page: Option<Page>,
) {
    node.row_container = true;
    node.header = table::header(raw);
    // The window, narrowed to the scroll areas above the rows (as the walk
    // clipped them).
    let clip = if cx.opts.visible_only {
        crate::walk::clip_to(cx.opts.window, raw.meta.clip)
    } else {
        None
    };
    let mut kids: Vec<SNode<E>> = Vec::new();
    let mut index = 0usize;
    let mut shown = 0usize;
    let mut first: Option<usize> = None;
    let mut next = 0usize;
    for c in &raw.children {
        if c.ax_role == fm_ax_api::names::role::AXColumn {
            continue;
        }
        if !table::is_row(&raw.ax_role, c) {
            kids.extend(shape_rec(cx, c));
            continue;
        }
        // Rows read through AXRows carry their place; the others count up.
        let i = c.meta.row_index.unwrap_or(index);
        index += 1;
        let show = match page {
            Some(p) => i >= p.offset && i < p.offset + p.limit,
            None => table::row_visible(c.frame, clip) && shown < CHILD_CAP,
        };
        if show {
            shown += 1;
            first.get_or_insert(i);
            next = i + 1;
            kids.push(shape_row(cx, raw, c, i));
        }
    }
    let total = raw.meta.row_total.unwrap_or(index);
    if total == 0 {
        // A list of plain controls: no rows, the usual cap.
        node.row_container = false;
        node.children = kids;
        cap_children(node);
        return;
    }
    let (before, next) = match (page, first) {
        (Some(p), _) => (p.offset.min(total), next.max(p.offset.min(total))),
        (None, Some(f)) => (f, next),
        (None, None) => (0, 0),
    };
    node.before = before;
    node.next = next;
    node.more = total.saturating_sub(before + shown);
    node.more_at_least = raw.meta.rows_cut && raw.meta.row_total.is_none();
    node.children = kids;
}

/// One row: its own line, its cells kept underneath (not rendered) so
/// focus inside a row and changes to its cells are still seen.
fn shape_row<E: Clone + Eq + Hash>(
    cx: &Ctx<'_, E>,
    container: &RawNode<E>,
    raw: &RawNode<E>,
    i: usize,
) -> SNode<E> {
    let mut n = base(cx, raw);
    let name = table::fp_name(raw, Some(container));
    n.name = name.clone();
    n.raw_name = name.clone();
    n.expanded = raw.disclosing == Some(true) || raw.expanded == Some(true) || {
        table::disclosable(raw) && table::triangle_open(raw)
    };
    n.collapsed = !n.expanded && table::disclosable(raw);
    let level = if container.ax_role == fm_ax_api::names::role::AXOutline {
        raw.level.unwrap_or(0).clamp(0, 40) as usize
    } else {
        0
    };
    n.row = Some(RowInfo {
        index: i + 1,
        level,
        cells: table::cells(raw),
    });
    n.slot = Some(format!("row {}: {name}", i + 1));
    n.children = raw.children.iter().flat_map(|c| shape_rec(cx, c)).collect();
    for (j, c) in n.children.iter_mut().enumerate() {
        c.slot = Some(format!("row {} cell {}: {}", i + 1, j + 1, c.name));
    }
    n
}

fn base<E: Clone + Eq + Hash>(cx: &Ctx<'_, E>, raw: &RawNode<E>) -> SNode<E> {
    let value = if raw.is_password() {
        Shown::Hidden
    } else if let Some(t) = raw.toggle_state() {
        Shown::Toggle(t)
    } else if raw.ax_role == role::AXStaticText {
        Shown::None
    } else {
        match &raw.value {
            Some(fm_ax_api::AxValue::Str(s)) if !s.is_empty() => Shown::Text(s.clone()),
            Some(fm_ax_api::AxValue::Int(_)) | Some(fm_ax_api::AxValue::Float(_))
                if takes_numeric_value(&raw.ax_role) =>
            {
                Shown::Num(raw.value_text().unwrap_or_default())
            }
            _ => Shown::None,
        }
    };
    let focused = raw.focused == Some(true) || cx.opts.focused.as_ref() == Some(&raw.el);
    let offscreen = match (cx.opts.window, raw.frame) {
        (Some(w), Some(f)) => !f.is_empty() && !intersects(&f, &w),
        _ => false,
    };
    let name = table::fp_name(raw, None);
    SNode {
        el: raw.el.clone(),
        ax_role: raw.ax_role.clone(),
        subrole: raw.subrole.clone(),
        role: raw.role(),
        name: name.clone(),
        raw_name: name,
        value40: raw
            .value_text()
            .map(|v| v.chars().take(40).collect())
            .unwrap_or_default(),
        value,
        url: raw.url.clone(),
        identifier: raw.identifier.clone(),
        disabled: raw.enabled == Some(false),
        focused,
        selected: raw.selected == Some(true),
        expanded: raw.expanded == Some(true),
        collapsed: false,
        default: cx.defaults.contains(&raw.el),
        cancel: cx.cancels.contains(&raw.el),
        offscreen,
        clip: raw.meta.clip,
        frame: raw.frame,
        actions: raw.actions.clone(),
        path: raw.path.clone(),
        children: Vec::new(),
        more: 0,
        before: 0,
        next: 0,
        more_at_least: false,
        collapsed_menu_bar: false,
        row: None,
        row_container: false,
        header: None,
        slot: None,
        page_note: None,
    }
}

/// One element shaped on its own (find hits, change items).
pub(crate) fn single<E: Clone + Eq + Hash>(raw: &RawNode<E>, opts: &ShapeOpts<E>) -> SNode<E> {
    let cx = Ctx {
        opts,
        defaults: HashSet::new(),
        cancels: HashSet::new(),
    };
    base(&cx, raw)
}

fn takes_numeric_value(ax_role: &str) -> bool {
    matches!(
        ax_role,
        "AXSlider"
            | "AXIncrementor"
            | "AXProgressIndicator"
            | "AXLevelIndicator"
            | "AXValueIndicator"
            | "AXRelevanceIndicator"
            | "AXTextField"
            | "AXComboBox"
    )
}

/// Elements that every filter keeps: the focused element and dialogs.
fn must_keep<E: Clone + Eq + Hash>(cx: &Ctx<'_, E>, raw: &RawNode<E>) -> bool {
    raw.focused == Some(true)
        || cx.opts.focused.as_ref() == Some(&raw.el)
        || roles::is_dialog_role(&raw.ax_role, raw.subrole.as_deref())
}

fn shape_rec<E: Clone + Eq + Hash>(cx: &Ctx<'_, E>, raw: &RawNode<E>) -> Vec<SNode<E>> {
    let all = cx.opts.filter == ReadFilter::All;
    let keep = must_keep(cx, raw);
    // Rule 5, first half: a menu bar is one line; closed menus vanish.
    if raw.ax_role == role::AXMenuBar && !all {
        let mut n = base(cx, raw);
        n.collapsed_menu_bar = true;
        return vec![n];
    }
    if raw.ax_role == role::AXMenu && !all && raw.frame.is_none_or(|f| f.is_empty()) {
        return Vec::new();
    }
    // Rule 1: zero size and outside the window.
    let zero = raw.frame.is_some_and(|f| f.is_empty());
    if !all && !keep {
        if zero && raw.children.is_empty() {
            return Vec::new();
        }
        if cx.opts.visible_only
            && let (Some(w), Some(f)) = (cx.opts.window, raw.frame)
            && !f.is_empty()
            && !intersects(&f, &w)
        {
            return Vec::new();
        }
        if roles::is_noise(&raw.ax_role, raw.subrole.as_deref()) {
            return Vec::new();
        }
    }
    let mut node = base(cx, raw);
    if !all && table::is_row_container(raw) {
        // Rule 8.
        shape_rows(cx, raw, &mut node, None);
        return vec![node];
    }
    let children: Vec<SNode<E>> = raw.children.iter().flat_map(|c| shape_rec(cx, c)).collect();
    if all {
        node.children = children;
        cap_children(&mut node);
        return vec![node];
    }
    // Rule 2: hoist through anonymous containers (and zero-size ones).
    let anonymous = roles::is_anonymous_container_role(&raw.ax_role)
        && node.name.is_empty()
        && !roles::has_meaningful_action(&raw.actions);
    if !keep && (anonymous || zero) {
        return children;
    }
    node.children = children;
    drop_labels(&mut node.children);
    // Rule 3: fold static text children into an unnamed parent's name.
    fold_text(&mut node);
    if cx.opts.filter == ReadFilter::Interactive {
        // Plain texts reach their parent so it can fold them into its name
        // first (a cell or a button labelled by a child text); the ones left
        // over are not controls and go now.
        node.children.retain(|c| !is_plain_text(c) || c.focused);
        if !keep && !is_plain_text(&node) && !interactive_keeps(&node) {
            return std::mem::take(&mut node.children);
        }
    }
    // Rule 4.
    cap_children(&mut node);
    vec![node]
}

fn is_plain_text<E>(n: &SNode<E>) -> bool {
    n.ax_role == role::AXStaticText
        && n.children.is_empty()
        && !roles::has_meaningful_action(&n.actions)
}

/// Rule 7: a static text next to a control with the same name (a label and
/// its field) adds nothing; the control keeps the name.
fn drop_labels<E: Clone>(kids: &mut Vec<SNode<E>>) {
    let norm = |s: &str| s.trim().trim_end_matches(':').trim().to_lowercase();
    let named = |n: Option<&SNode<E>>| {
        n.filter(|n| !is_plain_text(n))
            .map(|n| norm(&n.name))
            .filter(|s| !s.is_empty())
    };
    let mut drop = vec![false; kids.len()];
    for i in 0..kids.len() {
        if !is_plain_text(&kids[i]) || kids[i].focused {
            continue;
        }
        let t = norm(&kids[i].name);
        if t.is_empty() {
            continue;
        }
        let prev = if i > 0 { named(kids.get(i - 1)) } else { None };
        if named(kids.get(i + 1)).as_deref() == Some(t.as_str())
            || prev.as_deref() == Some(t.as_str())
        {
            drop[i] = true;
        }
    }
    let mut i = 0;
    kids.retain(|_| {
        i += 1;
        !drop[i - 1]
    });
}

fn fold_text<E: Clone>(node: &mut SNode<E>) {
    if !node.name.is_empty()
        || node.children.is_empty()
        || node.children.len() > 3
        || matches!(
            node.ax_role.as_str(),
            "AXWindow" | "AXSheet" | "AXPopover" | "AXWebArea" | "AXApplication"
        )
        || !node.children.iter().all(is_plain_text)
    {
        return;
    }
    let joined = node
        .children
        .iter()
        .map(|c| c.name.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if joined.is_empty() || joined.chars().count() > FOLD_MAX {
        return;
    }
    node.name = joined;
    node.children.clear();
}

fn interactive_keeps<E: Clone>(n: &SNode<E>) -> bool {
    if n.ax_role == role::AXStaticText {
        return false;
    }
    roles::has_meaningful_action(&n.actions)
        || roles::is_control_role(&n.ax_role)
        || n.is_dialog()
        || n.collapsed_menu_bar
        || (matches!(
            n.ax_role.as_str(),
            "AXWebArea" | "AXTable" | "AXOutline" | "AXList" | "AXTabGroup" | "AXToolbar"
        ) && !n.children.is_empty())
}

fn cap_children<E>(node: &mut SNode<E>) {
    if node.children.len() > CHILD_CAP {
        node.more = node.children.len() - CHILD_CAP;
        node.next = CHILD_CAP;
        node.children.truncate(CHILD_CAP);
    }
}

/// Rendering options.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RenderOpts {
    pub depth: usize,
    pub full_values: bool,
    pub frames: bool,
    /// Origin of the window, for `frame=` in window points.
    pub origin: Option<(f64, f64)>,
}

/// What rendering produced.
#[derive(Debug, Clone, Default)]
pub(crate) struct Rendered {
    pub lines: Vec<String>,
    /// Element lines shown (the root included).
    pub shown: usize,
    /// Some branches were cut by `depth`.
    pub depth_cut: bool,
    /// The ref on each line (`m13`), when it has one; the same length as
    /// `lines`. `mac_read diff` compares lines by it.
    pub keys: Vec<Option<String>>,
}

impl Rendered {
    fn push(&mut self, line: String, key: Option<String>) {
        self.lines.push(line);
        self.keys.push(key);
    }
}

/// The attribute part of a line.
pub(crate) fn attributes<E: Clone>(n: &SNode<E>, o: &RenderOpts) -> String {
    let mut a: Vec<String> = Vec::new();
    if n.focused {
        a.push("focused".into());
    }
    if n.selected {
        a.push("selected".into());
    }
    if n.expanded {
        a.push("expanded".into());
    }
    if n.collapsed {
        a.push("collapsed".into());
    }
    if n.disabled {
        a.push("disabled".into());
    }
    if n.default {
        a.push("default".into());
    }
    if n.offscreen {
        a.push("offscreen".into());
    }
    match &n.value {
        Shown::Hidden => a.push("value=(hidden)".into()),
        Shown::Toggle(t) => a.push(format!(
            "checked={}",
            match t {
                0 => "false",
                1 => "true",
                _ => "mixed",
            }
        )),
        Shown::Text(s) if *s != n.name => {
            let max = if o.full_values { usize::MAX } else { VALUE_CUT };
            a.push(format!("value={}", quoted(s, max)));
        }
        Shown::Num(s) => a.push(format!("value={s}")),
        _ => {}
    }
    if let Some(u) = &n.url {
        a.push(format!("url={}", quoted(u, VALUE_CUT)));
    }
    if n.name.is_empty()
        && let Some(id) = n.identifier.as_deref().filter(|s| !s.is_empty())
    {
        a.push(format!("id={}", quoted(id, 60)));
    }
    if o.frames
        && let Some(f) = n.frame
    {
        let (ox, oy) = o.origin.unwrap_or((0.0, 0.0));
        a.push(format!(
            "frame=({}, {}) {}x{}",
            (f.x - ox).round() as i64,
            (f.y - oy).round() as i64,
            f.w.round() as i64,
            f.h.round() as i64
        ));
    }
    a.join(" ")
}

/// One line: `<indent><role> "<name>" [<ref>] <attributes>`.
pub(crate) fn line<E: Clone>(
    n: &SNode<E>,
    depth: usize,
    label: Option<&str>,
    o: &RenderOpts,
) -> String {
    let mut s = " ".repeat(depth);
    if n.collapsed_menu_bar {
        s.push_str(&localize("menu bar (use mac_menu)"));
        return s;
    }
    s.push_str(&n.role);
    if !n.name.is_empty() {
        s.push(' ');
        s.push_str(&quoted(&n.name, NAME_CUT));
    }
    if let Some(l) = label {
        s.push_str(" [");
        s.push_str(l);
        s.push(']');
    }
    let a = attributes(n, o);
    if !a.is_empty() {
        s.push(' ');
        s.push_str(&a);
    }
    s
}

/// Renders a shaped subtree. `label` gives the ref of a node (allocating
/// one); the root line is built by `root_line`. Nodes that must always be
/// listed (focus, dialogs) but fell below `depth` are added at the end.
#[cfg(test)]
pub(crate) fn render<E: Clone + Eq + Hash>(
    root: &SNode<E>,
    root_line: String,
    o: &RenderOpts,
    label: &mut dyn FnMut(&SNode<E>) -> Option<String>,
) -> Rendered {
    render_with(root, root_line, None, o, label)
}

/// [`render`], with the root's own ref (a `ref_id` read) so its
/// continuation line can name the next page.
pub(crate) fn render_with<E: Clone + Eq + Hash>(
    root: &SNode<E>,
    root_line: String,
    root_ref: Option<&str>,
    o: &RenderOpts,
    label: &mut dyn FnMut(&SNode<E>) -> Option<String>,
) -> Rendered {
    let mut r = Rendered {
        lines: vec![root_line],
        shown: 1,
        depth_cut: false,
        keys: vec![root_ref.map(String::from)],
    };
    let mut shown: HashSet<E> = HashSet::new();
    shown.insert(root.el.clone());
    fn rec<E: Clone + Eq + Hash>(
        n: &SNode<E>,
        d: usize,
        o: &RenderOpts,
        label: &mut dyn FnMut(&SNode<E>) -> Option<String>,
        r: &mut Rendered,
        shown: &mut HashSet<E>,
    ) {
        if d > o.depth {
            r.depth_cut = true;
            return;
        }
        let l = if n.wants_ref() { label(n) } else { None };
        if let Some(row) = &n.row {
            r.push(table::row_line(d, row, l.as_deref(), &attributes(n, o)), l);
            r.shown += 1;
            shown.insert(n.el.clone());
            return;
        }
        r.push(line(n, d, l.as_deref(), o), l.clone());
        r.shown += 1;
        shown.insert(n.el.clone());
        if n.collapsed_menu_bar {
            return;
        }
        children(n, d, l.as_deref(), o, label, r, shown);
    }
    #[allow(clippy::too_many_arguments)]
    fn children<E: Clone + Eq + Hash>(
        n: &SNode<E>,
        d: usize,
        own_ref: Option<&str>,
        o: &RenderOpts,
        label: &mut dyn FnMut(&SNode<E>) -> Option<String>,
        r: &mut Rendered,
        shown: &mut HashSet<E>,
    ) {
        if let Some(h) = &n.header {
            r.push(table::header_line(d + 1, h), None);
        }
        for c in &n.children {
            rec(c, d + 1, o, label, r, shown);
        }
        let hidden = Hidden {
            before: n.before,
            after: n.more,
            next: n.next,
            at_least: n.more_at_least,
        };
        if hidden.any() {
            r.push(
                paging::continuation(d + 1, &hidden, n.row_container, &n.role, own_ref),
                None,
            );
        }
    }
    children(root, 0, root_ref, o, label, &mut r, &mut shown);
    // Rule 6: the focused element and dialogs are always listed. Focus on a
    // cell of a row already shown on its line is not listed again (the row
    // line stands for its cells; mac_read ref_id=<row> shows them).
    fn extras<'a, E: Clone + Eq + std::hash::Hash>(
        n: &'a SNode<E>,
        in_shown_row: bool,
        shown: &HashSet<E>,
        out: &mut Vec<&'a SNode<E>>,
    ) {
        let listed = shown.contains(&n.el);
        if !listed && (n.is_dialog() || (n.focused && !in_shown_row)) {
            out.push(n);
        }
        let inside = in_shown_row || (listed && n.row.is_some());
        for c in &n.children {
            extras(c, inside, shown, out);
        }
    }
    let mut extra: Vec<&SNode<E>> = Vec::new();
    extras(root, false, &shown, &mut extra);
    let mut covered: HashSet<E> = HashSet::new();
    for n in extra {
        if covered.contains(&n.el) {
            continue;
        }
        n.visit(&mut |c, _| {
            covered.insert(c.el.clone());
        });
        let sub = RenderOpts {
            depth: if n.is_dialog() { o.depth.max(1) + 1 } else { 1 },
            ..*o
        };
        let l = label(n);
        let mut first = match &n.row {
            Some(row) => table::row_line(1, row, l.as_deref(), &attributes(n, o)),
            None => line(n, 1, l.as_deref(), o),
        };
        first.push_str(if n.is_dialog() {
            " (listed because it is open)"
        } else {
            " (listed because it has focus)"
        });
        r.push(first, l);
        r.shown += 1;
        if n.is_dialog() {
            for c in &n.children {
                rec(c, 2, &sub, label, &mut r, &mut shown);
            }
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_ax_api::AxValue;

    fn n(id: u32, ax_role: &str) -> RawNode<u32> {
        RawNode {
            el: id,
            ax_role: ax_role.into(),
            subrole: None,
            role_desc: None,
            title: None,
            desc: None,
            value: None,
            help: None,
            placeholder: None,
            identifier: None,
            enabled: None,
            focused: None,
            selected: None,
            expanded: None,
            disclosing: None,
            level: None,
            frame: Some(Rect::new(10.0, 10.0, 50.0, 20.0)),
            url: None,
            title_el_value: None,
            default_button: None,
            cancel_button: None,
            actions: Vec::new(),
            path: Vec::new(),
            children: Vec::new(),
            meta: Default::default(),
        }
    }

    fn titled(mut r: RawNode<u32>, t: &str) -> RawNode<u32> {
        r.title = Some(t.into());
        r
    }

    fn with(mut r: RawNode<u32>, kids: Vec<RawNode<u32>>) -> RawNode<u32> {
        r.children = kids;
        r
    }

    fn press(mut r: RawNode<u32>) -> RawNode<u32> {
        r.actions = vec!["AXPress".into()];
        r
    }

    fn text(id: u32, t: &str) -> RawNode<u32> {
        let mut r = n(id, "AXStaticText");
        r.value = Some(AxValue::Str(t.into()));
        r
    }

    fn window(kids: Vec<RawNode<u32>>) -> RawNode<u32> {
        let mut w = titled(n(1, "AXWindow"), "W");
        w.frame = Some(Rect::new(0.0, 0.0, 500.0, 400.0));
        w.children = kids;
        w
    }

    fn opts(filter: ReadFilter) -> ShapeOpts<u32> {
        ShapeOpts {
            filter,
            visible_only: true,
            window: Some(Rect::new(0.0, 0.0, 500.0, 400.0)),
            focused: None,
        }
    }

    fn lines(root: &SNode<u32>) -> Vec<String> {
        let o = RenderOpts {
            depth: 25,
            full_values: false,
            frames: false,
            origin: None,
        };
        render(root, "window".into(), &o, &mut |n| {
            Some(format!("m{}", n.el))
        })
        .lines
    }

    #[test]
    fn rule1_drops_zero_size_and_offscreen_elements() {
        let mut zero = press(titled(n(2, "AXButton"), "Zero"));
        zero.frame = Some(Rect::new(10.0, 10.0, 0.0, 0.0));
        let mut off = press(titled(n(3, "AXButton"), "Off"));
        off.frame = Some(Rect::new(900.0, 900.0, 40.0, 20.0));
        let on = press(titled(n(4, "AXButton"), "On"));
        let raw = window(vec![zero.clone(), off.clone(), on.clone()]);
        let s = shape(&raw, &opts(ReadFilter::Auto));
        assert_eq!(lines(&s), vec!["window", r#" button "On" [m4]"#]);
        // visible_only false keeps the off-window one, marked offscreen.
        let mut o = opts(ReadFilter::Auto);
        o.visible_only = false;
        let s = shape(&raw, &o);
        assert_eq!(
            lines(&s),
            vec![
                "window",
                r#" button "Off" [m3] offscreen"#,
                r#" button "On" [m4]"#
            ]
        );
        // filter all keeps everything.
        let s = shape(&raw, &opts(ReadFilter::All));
        assert_eq!(s.children.len(), 3);
    }

    #[test]
    fn rule2_hoists_through_anonymous_containers() {
        let inner = press(titled(n(4, "AXButton"), "OK"));
        let group = with(
            n(2, "AXGroup"),
            vec![with(n(3, "AXScrollArea"), vec![inner])],
        );
        let named = with(
            titled(n(5, "AXGroup"), "Options"),
            vec![press(titled(n(6, "AXButton"), "A"))],
        );
        let raw = window(vec![group, named]);
        let s = shape(&raw, &opts(ReadFilter::Auto));
        assert_eq!(
            lines(&s),
            vec![
                "window",
                r#" button "OK" [m4]"#,
                r#" group "Options" [m5]"#,
                r#"  button "A" [m6]"#
            ]
        );
    }

    #[test]
    fn rule3_folds_static_text_into_an_unnamed_parent() {
        let cell = with(press(n(2, "AXButton")), vec![text(3, "Send")]);
        let many = with(
            n(4, "AXCell"),
            vec![text(5, "a"), text(6, "b"), text(7, "c"), text(8, "d")],
        );
        let raw = window(vec![cell, many]);
        let s = shape(&raw, &opts(ReadFilter::Auto));
        let l = lines(&s);
        assert_eq!(l[1], r#" button "Send" [m2]"#);
        // More than three texts are not folded (they stay readable).
        assert_eq!(l[2], " cell [m4]");
        assert_eq!(l.len(), 7);
    }

    #[test]
    fn interactive_keeps_the_names_folded_from_child_texts() {
        let send = with(press(n(2, "AXButton")), vec![text(3, "Send")]);
        let table = with(
            titled(n(4, "AXTable"), "Files"),
            vec![with(
                n(5, "AXRow"),
                vec![with(n(6, "AXCell"), vec![text(7, "Letter.rtf")])],
            )],
        );
        let raw = window(vec![send, text(8, "Loose words"), table]);
        let auto = lines(&shape(&raw, &opts(ReadFilter::Auto)));
        let inter = lines(&shape(&raw, &opts(ReadFilter::Interactive)));
        assert!(
            auto.contains(&r#" button "Send" [m2]"#.to_string()),
            "{auto:?}"
        );
        assert!(
            auto.iter()
                .any(|l| l.contains(r#"row 1 [m5]: "Letter.rtf""#)),
            "{auto:?}"
        );
        assert!(
            inter.contains(&r#" button "Send" [m2]"#.to_string()),
            "{inter:?}"
        );
        assert!(
            inter
                .iter()
                .any(|l| l.contains(r#"row 1 [m5]: "Letter.rtf""#)),
            "{inter:?}"
        );
        // A text that labels nothing is still dropped.
        assert!(
            !inter.iter().any(|l| l.contains("Loose words")),
            "{inter:?}"
        );
    }

    #[test]
    fn rule4_caps_children_with_a_continuation_line() {
        let rows: Vec<RawNode<u32>> = (0..120)
            .map(|i| press(titled(n(100 + i, "AXButton"), &format!("B{i}"))))
            .collect();
        let list = with(titled(n(2, "AXList"), "Items"), rows);
        let s = shape(&window(vec![list]), &opts(ReadFilter::Auto));
        let l = lines(&s);
        assert_eq!(l.len(), 2 + CHILD_CAP + 1);
        assert_eq!(
            l.last().unwrap(),
            "  ... 70 more in this list: mac_read ref_id=m2 offset=50"
        );
    }

    #[test]
    fn rule5_collapses_menus() {
        let menu_bar = with(
            n(2, "AXMenuBar"),
            vec![with(
                press(titled(n(3, "AXMenuBarItem"), "File")),
                vec![n(4, "AXMenu")],
            )],
        );
        let mut closed = n(6, "AXMenu");
        closed.frame = None;
        closed.children = vec![press(titled(n(7, "AXMenuItem"), "Hidden"))];
        let mut popup = press(titled(n(5, "AXPopUpButton"), "Size"));
        popup.value = Some(AxValue::Str("12".into()));
        popup.children = vec![closed];
        let s = shape(&window(vec![menu_bar, popup]), &opts(ReadFilter::Auto));
        assert_eq!(
            lines(&s),
            vec![
                "window",
                " menu bar (use mac_menu)",
                r#" pop up button "Size" [m5] value="12""#
            ]
        );
    }

    #[test]
    fn rule6_always_lists_focus_and_dialogs() {
        let mut deep = titled(n(9, "AXTextField"), "Deep");
        deep.focused = Some(true);
        let chain = with(
            titled(n(2, "AXGroup"), "One"),
            vec![with(titled(n(3, "AXGroup"), "Two"), vec![deep])],
        );
        let sheet = with(
            titled(n(4, "AXSheet"), "Ask"),
            vec![press(titled(n(5, "AXButton"), "OK"))],
        );
        let raw = window(vec![
            chain,
            with(titled(n(6, "AXGroup"), "Three"), vec![sheet]),
        ]);
        let s = shape(&raw, &opts(ReadFilter::Auto));
        let o = RenderOpts {
            depth: 1,
            full_values: false,
            frames: false,
            origin: None,
        };
        let r = render(&s, "window".into(), &o, &mut |n| Some(format!("m{}", n.el)));
        assert!(r.depth_cut);
        assert_eq!(
            r.lines,
            vec![
                "window",
                r#" group "One" [m2]"#,
                r#" group "Three" [m6]"#,
                r#" text field "Deep" [m9] focused (listed because it has focus)"#,
                r#" sheet "Ask" [m4] (listed because it is open)"#,
                r#"  button "OK" [m5]"#,
            ]
        );
        // The interactive filter drops plain groups but keeps them both.
        let s = shape(&raw, &opts(ReadFilter::Interactive));
        let l = lines(&s);
        assert!(l.iter().any(|x| x.contains("text field \"Deep\"")));
        assert!(l.iter().any(|x| x.contains("sheet \"Ask\"")));
        assert!(!l.iter().any(|x| x.contains("group")));
    }

    #[test]
    fn rule7_drops_a_label_that_names_its_neighbour() {
        let mut field = titled(n(3, "AXTextField"), "Name:");
        field.value = Some(AxValue::Str("Ann".into()));
        let raw = window(vec![text(2, "Name:"), field, text(4, "Other text")]);
        let l = lines(&shape(&raw, &opts(ReadFilter::Auto)));
        assert_eq!(
            l,
            vec![
                "window",
                r#" text field "Name:" [m3] value="Ann""#,
                r#" text "Other text""#
            ]
        );
        // filter all keeps the label.
        assert_eq!(shape(&raw, &opts(ReadFilter::All)).children.len(), 3);
    }

    #[test]
    fn attributes_only_when_informative() {
        let mut pw = titled(n(2, "AXTextField"), "Password");
        pw.subrole = Some("AXSecureTextField".into());
        pw.value = Some(AxValue::Str("hunter2".into()));
        let mut cb = press(titled(n(3, "AXCheckBox"), "Hide"));
        cb.value = Some(AxValue::Int(0));
        let mut long = titled(n(4, "AXTextArea"), "Body");
        long.value = Some(AxValue::Str("y".repeat(200)));
        let mut dis = press(titled(n(5, "AXButton"), "Go"));
        dis.enabled = Some(false);
        let mut anon = n(6, "AXTextField");
        anon.identifier = Some("emailField".into());
        let raw = window(vec![pw, cb, long, dis, anon]);
        let l = lines(&shape(&raw, &opts(ReadFilter::Auto)));
        assert_eq!(l[1], r#" password field "Password" [m2] value=(hidden)"#);
        assert_eq!(l[2], r#" checkbox "Hide" [m3] checked=false"#);
        assert!(l[3].ends_with("...(200 chars)\""), "{}", l[3]);
        assert_eq!(l[4], r#" button "Go" [m5] disabled"#);
        assert_eq!(l[5], r#" text field [m6] id="emailField""#);
        assert!(!l.concat().contains("hunter2"));
    }
}
