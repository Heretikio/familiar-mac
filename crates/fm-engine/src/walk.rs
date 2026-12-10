//! The raw tree walk (DESIGN 6.3 "Reading"): one multi-attribute read per
//! element plus its action names, stopping at a time budget on the Clock or
//! a count of raw elements, with the reason kept for the result's note.

use fm_proto::os::localize;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use fm_ax_api::names::{attr, role, subrole};
use fm_ax_api::{AxBackend, AxErr, AxValue, Clock, Rect};

use crate::roles;

/// Attributes read for every element, in one round trip.
const NODE_ATTRS: &[&str] = &[
    attr::AXRole,
    attr::AXSubrole,
    attr::AXRoleDescription,
    attr::AXTitle,
    attr::AXDescription,
    attr::AXValue,
    attr::AXHelp,
    attr::AXPlaceholderValue,
    attr::AXIdentifier,
    attr::AXEnabled,
    attr::AXFocused,
    attr::AXSelected,
    attr::AXExpanded,
    attr::AXDisclosing,
    attr::AXDisclosureLevel,
    attr::AXFrame,
    attr::AXChildren,
    attr::AXTitleUIElement,
    attr::AXURL,
    attr::AXDefaultButton,
    attr::AXCancelButton,
];

/// A visitor of a raw subtree: each node with its ancestors.
pub(crate) type Visitor<'a, 'n, E> = &'a mut dyn FnMut(&'n RawNode<E>, &[&'n RawNode<E>]);

/// A table's rows (AXRows) and the rows on screen (AXVisibleRows).
type Listed<E> = (Vec<E>, Option<Vec<E>>);

/// One element read without its children, plus the child handles.
pub(crate) type ReadOne<E> = (RawNode<E>, Vec<E>);

/// One element as read.
#[derive(Debug, Clone)]
pub(crate) struct RawNode<E> {
    pub el: E,
    pub ax_role: String,
    pub subrole: Option<String>,
    pub role_desc: Option<String>,
    pub title: Option<String>,
    pub desc: Option<String>,
    pub value: Option<AxValue<E>>,
    pub help: Option<String>,
    pub placeholder: Option<String>,
    pub identifier: Option<String>,
    pub enabled: Option<bool>,
    pub focused: Option<bool>,
    pub selected: Option<bool>,
    pub expanded: Option<bool>,
    /// An outline row is open (AXDisclosing).
    pub disclosing: Option<bool>,
    /// An outline row's level (AXDisclosureLevel, 0 at the top).
    pub level: Option<i64>,
    pub frame: Option<Rect>,
    pub url: Option<String>,
    /// The value of the AXTitleUIElement, when the element has no title of its own.
    pub title_el_value: Option<String>,
    pub default_button: Option<E>,
    pub cancel_button: Option<E>,
    pub actions: Vec<String>,
    /// Child-index path from the walk's root.
    pub path: Vec<u32>,
    pub children: Vec<RawNode<E>>,
    /// What the walk adds about the element's place (not read from AX).
    pub meta: Meta,
}

/// What the walk knows about an element besides its attributes.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Meta {
    /// A row's 0-based place among its container's rows, when the walk
    /// read the rows through AXRows (so the rows before it were not read).
    pub row_index: Option<usize>,
    /// How many rows a table or outline has, from AXRows.
    pub row_total: Option<usize>,
    /// The walk stopped inside this container's rows, so rows after the
    /// last one read may be missing.
    pub rows_cut: bool,
    /// The visible part of the nearest scroll areas above the element
    /// (their frames intersected), which clips rows that scrolled away.
    pub clip: Option<Rect>,
    /// The element is inside a web area (a page in a browser or an
    /// Electron app).
    pub in_web: bool,
}

fn non_empty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

impl<E: Clone> RawNode<E> {
    /// The short role word.
    pub fn role(&self) -> String {
        roles::role_word(
            &self.ax_role,
            self.subrole.as_deref(),
            self.role_desc.as_deref(),
        )
    }

    /// The name rule of DESIGN 6.3: the first non-empty of AXTitle,
    /// AXDescription, the title element's value, AXPlaceholderValue, AXHelp.
    /// Static text is named by its value.
    pub fn name(&self) -> String {
        let mut cands: Vec<Option<&str>> = vec![self.title.as_deref(), self.desc.as_deref()];
        if self.ax_role == role::AXStaticText {
            cands.insert(0, self.value.as_ref().and_then(|v| v.as_str()));
        }
        cands.push(self.title_el_value.as_deref());
        cands.push(self.placeholder.as_deref());
        cands.push(self.help.as_deref());
        cands
            .into_iter()
            .find_map(non_empty)
            .unwrap_or("")
            .to_string()
    }

    pub fn is_password(&self) -> bool {
        self.subrole.as_deref() == Some(subrole::AXSecureTextField)
    }

    /// The value as text when it is text or a number; never for password fields.
    pub fn value_text(&self) -> Option<String> {
        if self.is_password() {
            return None;
        }
        value_text(self.value.as_ref())
    }

    /// The on, off or mixed state of a checkbox, switch or radio button.
    pub fn toggle_state(&self) -> Option<i64> {
        if !roles::is_toggle(&self.ax_role) {
            return None;
        }
        match &self.value {
            Some(AxValue::Int(i)) => Some(*i),
            Some(AxValue::Bool(b)) => Some(i64::from(*b)),
            Some(AxValue::Float(f)) => Some(*f as i64),
            _ => None,
        }
    }

    /// Depth-first over this subtree, with each node's parent chain.
    pub fn visit<'a>(&'a self, f: Visitor<'_, 'a, E>) {
        fn rec<'a, E>(n: &'a RawNode<E>, chain: &mut Vec<&'a RawNode<E>>, f: Visitor<'_, 'a, E>) {
            f(n, chain);
            chain.push(n);
            for c in &n.children {
                rec(c, chain, f);
            }
            chain.pop();
        }
        rec(self, &mut Vec::new(), f);
    }
}

/// A value shown as text: strings, URLs and numbers.
pub(crate) fn value_text<E>(v: Option<&AxValue<E>>) -> Option<String> {
    match v? {
        AxValue::Str(s) | AxValue::Url(s) => Some(s.clone()),
        AxValue::Int(i) => Some(i.to_string()),
        AxValue::Float(f) => Some(fmt_num(*f)),
        AxValue::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// `0.5`, `3`, `12.25`.
pub(crate) fn fmt_num(f: f64) -> String {
    if f.fract() == 0.0 && f.abs() < 1e15 {
        format!("{}", f as i64)
    } else {
        let s = format!("{f:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Why a walk stopped early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stop {
    Elements(usize),
    Time(Duration),
    NotAnswering,
}

impl Stop {
    /// The note of a read of a whole window.
    pub fn note(&self) -> String {
        self.note_for(false)
    }

    /// The note of a read; `part` when the read was already one part
    /// (`ref_id`), so the next step is a smaller part, not the same call.
    pub fn note_for(&self, part: bool) -> String {
        let next = if part {
            localize("read a smaller part with ref_id (one row or group) or use mac_find")
        } else {
            localize("read one part with ref_id or use mac_find")
        };
        match self {
            Stop::Elements(n) => format!(
                "Stopped reading after {} elements; {next}.",
                roles::thousands(*n)
            ),
            Stop::Time(d) => format!(
                "Stopped reading after {}; {next}.",
                fm_proto::results::seconds(*d)
            ),
            Stop::NotAnswering => {
                "The app stopped answering during the read; this is what was read before it did."
                    .to_string()
            }
        }
    }
}

/// A walked tree.
#[derive(Debug, Clone)]
pub(crate) struct RawTree<E> {
    pub root: RawNode<E>,
    pub count: usize,
    pub stopped: Option<Stop>,
    /// Child subtrees left out because the child did not answer.
    pub dropped: usize,
    /// Elements the walk saw listed (by handle) but did not read: children
    /// of elements outside the window, rows whose cells were not read, rows
    /// outside the page. They are in the window, just not read.
    pub known: Vec<E>,
    /// Paths of elements whose children the walk left out on purpose
    /// (outside the window, rows not shown, rows outside the page). What
    /// lies below them was not seen, so its absence means nothing.
    pub cut: Vec<Vec<u32>>,
}

impl<E: Clone> RawTree<E> {
    /// True when the walk did not see the whole window: it stopped early or
    /// left a subtree out. What is missing from a partial tree may still be
    /// in the window, so its absence is no evidence of anything.
    pub fn partial(&self) -> bool {
        self.stopped.is_some() || self.dropped > 0
    }

    /// Every element seen.
    pub fn elements(&self) -> Vec<E> {
        let mut out = Vec::with_capacity(self.count);
        self.root.visit(&mut |n, _| out.push(n.el.clone()));
        out
    }
}

/// Limits of one walk.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WalkLimits {
    pub max_raw: usize,
    pub budget: Duration,
    /// Children of elements entirely outside this rectangle are not read.
    pub prune_outside: Option<Rect>,
}

/// True when the rectangles overlap.
pub(crate) fn intersects(a: &Rect, b: &Rect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

/// The part two rectangles share (empty when they do not overlap).
pub(crate) fn overlap(a: &Rect, b: &Rect) -> Rect {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let r = (a.x + a.w).min(b.x + b.w);
    let bottom = (a.y + a.h).min(b.y + b.h);
    Rect::new(x, y, (r - x).max(0.0), (bottom - y).max(0.0))
}

/// `clip` narrowed to `by`, when there is a clip at all.
pub(crate) fn clip_to(clip: Option<Rect>, by: Option<Rect>) -> Option<Rect> {
    match (clip, by) {
        (Some(c), Some(b)) => Some(overlap(&c, &b)),
        (c, _) => c,
    }
}

const MAX_DEPTH: usize = 150;

/// Reads one element: attributes, action names and, when it has no title of
/// its own, the value of its title element. Returns the node without
/// children plus the child handles.
pub(crate) fn read_node<B: AxBackend>(
    b: &B,
    el: &B::El,
    path: Vec<u32>,
) -> Result<ReadOne<B::El>, AxErr> {
    let v = b.attrs(el, NODE_ATTRS)?;
    let get = |name: &str| -> Option<AxValue<B::El>> {
        let i = NODE_ATTRS.iter().position(|n| *n == name)?;
        v.get(i).cloned().flatten()
    };
    let s = |name: &str| get(name).and_then(|x| x.as_str().map(String::from));
    let bl = |name: &str| get(name).and_then(|x| x.as_bool());
    let e = |name: &str| get(name).and_then(|x| x.as_el().cloned());
    let mut frame = match get(attr::AXFrame) {
        Some(AxValue::Rect(r)) => Some(r),
        _ => None,
    };
    if frame.is_none() {
        let ps = b.attrs(el, &[attr::AXPosition, attr::AXSize])?;
        if let (Some(Some(AxValue::Point(x, y))), Some(Some(AxValue::Size(w, h)))) =
            (ps.first(), ps.get(1))
        {
            frame = Some(Rect::new(*x, *y, *w, *h));
        }
    }
    let children: Vec<B::El> = match get(attr::AXChildren) {
        Some(AxValue::List(l)) => l.iter().filter_map(|x| x.as_el().cloned()).collect(),
        _ => Vec::new(),
    };
    let title = s(attr::AXTitle);
    let desc = s(attr::AXDescription);
    let mut title_el_value = None;
    if non_empty(title.as_deref()).is_none()
        && non_empty(desc.as_deref()).is_none()
        && let Some(t) = e(attr::AXTitleUIElement)
    {
        match b.attr(&t, attr::AXValue) {
            Ok(Some(AxValue::Str(s))) => title_el_value = Some(s),
            Err(AxErr::CannotComplete) => return Err(AxErr::CannotComplete),
            _ => {}
        }
    }
    let actions = match b.action_names(el) {
        Ok(a) => a,
        Err(AxErr::CannotComplete) => return Err(AxErr::CannotComplete),
        Err(AxErr::InvalidElement) => return Err(AxErr::InvalidElement),
        Err(_) => Vec::new(),
    };
    let url = match get(attr::AXURL) {
        Some(AxValue::Url(u)) | Some(AxValue::Str(u)) => Some(u),
        _ => None,
    };
    let node = RawNode {
        el: el.clone(),
        ax_role: s(attr::AXRole).unwrap_or_else(|| role::AXUnknown.to_string()),
        subrole: s(attr::AXSubrole),
        role_desc: s(attr::AXRoleDescription),
        title,
        desc,
        value: get(attr::AXValue),
        help: s(attr::AXHelp),
        placeholder: s(attr::AXPlaceholderValue),
        identifier: s(attr::AXIdentifier),
        enabled: bl(attr::AXEnabled),
        focused: bl(attr::AXFocused),
        selected: bl(attr::AXSelected),
        expanded: bl(attr::AXExpanded),
        disclosing: bl(attr::AXDisclosing),
        level: match get(attr::AXDisclosureLevel) {
            Some(AxValue::Int(i)) => Some(i),
            Some(AxValue::Float(f)) => Some(f as i64),
            _ => None,
        },
        frame,
        url,
        title_el_value,
        default_button: e(attr::AXDefaultButton),
        cancel_button: e(attr::AXCancelButton),
        actions,
        path,
        children: Vec::new(),
        meta: Meta::default(),
    };
    Ok((node, children))
}

/// How `mac_read` walks rows: only the rows it will show get their cells
/// read, so a long table costs one read per row plus the shown cells.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Rows {
    /// The page of the root's rows (a `ref_id` read with offset or limit):
    /// those rows are read in full whether or not they are on screen.
    pub page: Option<crate::paging::Page>,
    /// Rows read in full per other container: the first this many shown.
    pub cap: usize,
}

struct Walker<'a, B: AxBackend, C: Clock + ?Sized> {
    b: &'a B,
    clock: &'a C,
    lim: WalkLimits,
    start: std::time::Instant,
    count: usize,
    stopped: Option<Stop>,
    dropped: usize,
    rows: Option<Rows>,
    known: Vec<B::El>,
    cut: Vec<Vec<u32>>,
    /// Web areas above the element being read.
    web: usize,
}

impl<B: AxBackend, C: Clock + ?Sized> Walker<'_, B, C> {
    fn rec(
        &mut self,
        el: &B::El,
        path: Vec<u32>,
        depth: usize,
        clip: Option<Rect>,
    ) -> Result<Option<RawNode<B::El>>, AxErr> {
        match self.read(el, path, depth, clip)? {
            Some((mut node, kids)) => {
                if self.outside(&node) {
                    self.skip(&node, &kids);
                } else {
                    self.enter(&mut node, &kids, depth, clip)?;
                }
                Ok(Some(node))
            }
            None => Ok(None),
        }
    }

    fn outside(&self, node: &RawNode<B::El>) -> bool {
        match (self.lim.prune_outside, node.frame) {
            (Some(w), Some(f)) => !f.is_empty() && !intersects(&f, &w),
            _ => false,
        }
    }

    /// Notes that the children of `node` were left out on purpose.
    fn skip(&mut self, node: &RawNode<B::El>, kids: &[B::El]) {
        if !kids.is_empty() {
            self.cut.push(node.path.clone());
            self.known.extend(kids.iter().cloned());
        }
    }

    /// Reads the children of `node`, keeping track of the scroll areas
    /// and web areas above them.
    fn enter(
        &mut self,
        node: &mut RawNode<B::El>,
        kids: &[B::El],
        depth: usize,
        clip: Option<Rect>,
    ) -> Result<(), AxErr> {
        let clip = match node.frame {
            Some(f) if node.ax_role == role::AXScrollArea && !f.is_empty() => {
                Some(clip.map_or(f, |c| overlap(&c, &f)))
            }
            _ => clip,
        };
        let web = node.ax_role == role::AXWebArea;
        if web {
            self.web += 1;
        }
        let r = self.descend(node, kids, depth, clip);
        if web {
            self.web -= 1;
        }
        r
    }

    /// Reads the children of `node`. Rows of a table, outline or list are
    /// read in full only when they will be shown (see [`Rows`]).
    fn descend(
        &mut self,
        node: &mut RawNode<B::El>,
        kids: &[B::El],
        depth: usize,
        clip: Option<Rect>,
    ) -> Result<(), AxErr> {
        if depth >= MAX_DEPTH {
            self.skip(node, kids);
            return Ok(());
        }
        let rows = self.rows.filter(|_| crate::table::is_row_container(node));
        let Some(rows) = rows else {
            for (i, k) in kids.iter().enumerate() {
                let mut p = node.path.clone();
                p.push(i as u32);
                if let Some(c) = self.rec(k, p, depth + 1, clip)? {
                    node.children.push(c);
                }
                if self.stopped.is_some() {
                    break;
                }
            }
            return Ok(());
        };
        let page = rows.page.filter(|_| depth == 0);
        // Rows are shown when they overlap the window and the scroll area.
        let row_clip = self
            .lim
            .prune_outside
            .map(|w| clip.map_or(w, |c| overlap(&w, &c)));
        if let Some((listed, visible)) = self.listed_rows(node) {
            node.meta.row_total = Some(listed.len());
            let wanted = match (page, row_clip, visible) {
                (Some(pg), _, _) => {
                    let end = pg.offset.saturating_add(pg.limit).min(listed.len());
                    Some((pg.offset.min(end)..end).collect())
                }
                (None, None, _) => Some((0..listed.len().min(rows.cap)).collect()),
                (None, Some(_), Some(v)) => {
                    let at: HashMap<&B::El, usize> =
                        listed.iter().enumerate().map(|(i, r)| (r, i)).collect();
                    let mut w: Vec<usize> = v.iter().filter_map(|r| at.get(r).copied()).collect();
                    w.sort_unstable();
                    w.dedup();
                    Some(w)
                }
                // Which rows show is known only from their frames: read them all.
                (None, Some(_), None) => None,
            };
            if let Some(wanted) = wanted {
                return self.descend_listed(
                    node,
                    kids,
                    &listed,
                    &wanted,
                    depth,
                    clip,
                    row_clip,
                    rows,
                    page.is_some(),
                );
            }
        }
        let mut index = 0usize;
        let mut full = 0usize;
        let mut done = 0usize;
        for (i, k) in kids.iter().enumerate() {
            let mut p = node.path.clone();
            p.push(i as u32);
            if let Some((mut c, ck)) = self.read(k, p, depth + 1, clip)? {
                done = i + 1;
                if crate::table::is_row(&node.ax_role, &c) {
                    let read_full = match page {
                        Some(pg) => index >= pg.offset && index < pg.offset + pg.limit,
                        None => {
                            let shown = crate::table::row_visible(c.frame, row_clip);
                            let r = shown && full < rows.cap;
                            if shown {
                                full += 1;
                            }
                            r
                        }
                    };
                    index += 1;
                    if read_full {
                        self.enter(&mut c, &ck, depth + 1, clip)?;
                    } else {
                        self.skip(&c, &ck);
                    }
                } else if self.outside(&c) {
                    self.skip(&c, &ck);
                } else {
                    self.enter(&mut c, &ck, depth + 1, clip)?;
                }
                node.children.push(c);
            }
            if self.stopped.is_some() {
                break;
            }
        }
        if self.stopped.is_some() && done < kids.len() {
            node.meta.rows_cut = true;
        }
        Ok(())
    }

    /// A table's or outline's rows (AXRows) and the rows on screen
    /// (AXVisibleRows), when the app gives them: then only the rows that
    /// will be shown are read, whatever the table's length.
    fn listed_rows(&self, node: &RawNode<B::El>) -> Option<Listed<B::El>> {
        if !matches!(node.ax_role.as_str(), "AXTable" | "AXOutline") {
            return None;
        }
        let v = self
            .b
            .attrs(&node.el, &[attr::AXRows, attr::AXVisibleRows])
            .ok()?;
        let list = |x: Option<&Option<AxValue<B::El>>>| -> Option<Vec<B::El>> {
            match x {
                Some(Some(AxValue::List(l))) => {
                    Some(l.iter().filter_map(|e| e.as_el().cloned()).collect())
                }
                _ => None,
            }
        };
        Some((list(v.first())?, list(v.get(1))))
    }

    /// Reads a container's rows by AXRows: its other children, then the
    /// rows at `wanted` (indexes into `listed`). The rows left out are
    /// known by handle but not read.
    #[allow(clippy::too_many_arguments)]
    fn descend_listed(
        &mut self,
        node: &mut RawNode<B::El>,
        kids: &[B::El],
        listed: &[B::El],
        wanted: &[usize],
        depth: usize,
        clip: Option<Rect>,
        row_clip: Option<Rect>,
        rows: Rows,
        paged: bool,
    ) -> Result<(), AxErr> {
        let at: HashMap<&B::El, usize> = kids.iter().enumerate().map(|(i, k)| (k, i)).collect();
        let is_listed: HashSet<&B::El> = listed.iter().collect();
        let path_of = |j: usize| {
            let mut p = node.path.clone();
            p.push(at.get(&listed[j]).copied().unwrap_or(kids.len() + j) as u32);
            p
        };
        let mut out: Vec<RawNode<B::El>> = Vec::new();
        for (i, k) in kids.iter().enumerate() {
            if is_listed.contains(k) {
                continue;
            }
            let mut p = node.path.clone();
            p.push(i as u32);
            if let Some(c) = self.rec(k, p, depth + 1, clip)? {
                out.push(c);
            }
            if self.stopped.is_some() {
                break;
            }
        }
        let mut read: HashSet<usize> = HashSet::new();
        let mut full = 0usize;
        for &j in wanted {
            if self.stopped.is_some() {
                break;
            }
            let Some((mut c, ck)) = self.read(&listed[j], path_of(j), depth + 1, clip)? else {
                continue;
            };
            read.insert(j);
            c.meta.row_index = Some(j);
            let read_full = paged || {
                let shown = crate::table::row_visible(c.frame, row_clip);
                let r = shown && full < rows.cap;
                if shown {
                    full += 1;
                }
                r
            };
            if read_full {
                self.enter(&mut c, &ck, depth + 1, clip)?;
            } else {
                self.skip(&c, &ck);
            }
            out.push(c);
        }
        if self.stopped.is_some() {
            node.meta.rows_cut = true;
        }
        for (j, r) in listed.iter().enumerate() {
            if !read.contains(&j) {
                self.known.push(r.clone());
                self.cut.push(path_of(j));
            }
        }
        out.sort_by_key(|c| c.path.last().copied());
        node.children = out;
        Ok(())
    }

    /// Reads one element (no children yet), counting it against the limits.
    fn read(
        &mut self,
        el: &B::El,
        path: Vec<u32>,
        depth: usize,
        clip: Option<Rect>,
    ) -> Result<Option<ReadOne<B::El>>, AxErr> {
        if self.stopped.is_some() {
            return Ok(None);
        }
        if self.count >= self.lim.max_raw {
            self.stopped = Some(Stop::Elements(self.count));
            return Ok(None);
        }
        if self.clock.now().saturating_duration_since(self.start) >= self.lim.budget {
            self.stopped = Some(Stop::Time(self.lim.budget));
            return Ok(None);
        }
        let (mut node, kids) = match read_node(self.b, el, path) {
            Ok(x) => x,
            Err(e) if depth == 0 => return Err(e),
            Err(AxErr::ApiDisabled) => return Err(AxErr::ApiDisabled),
            Err(AxErr::CannotComplete) => {
                self.stopped = Some(Stop::NotAnswering);
                return Ok(None);
            }
            Err(_) => {
                self.dropped += 1;
                return Ok(None);
            }
        };
        self.count += 1;
        node.meta.clip = clip;
        node.meta.in_web = self.web > 0;
        Ok(Some((node, kids)))
    }
}

/// Walks the subtree at `root`, every element of it.
pub(crate) fn walk<B: AxBackend, C: Clock + ?Sized>(
    b: &B,
    clock: &C,
    root: &B::El,
    lim: WalkLimits,
) -> Result<RawTree<B::El>, AxErr> {
    walk_rows(b, clock, root, lim, None)
}

/// Walks the subtree at `root`; with `rows`, only the rows that will be
/// shown get their cells read (the other rows are read as one element).
pub(crate) fn walk_rows<B: AxBackend, C: Clock + ?Sized>(
    b: &B,
    clock: &C,
    root: &B::El,
    lim: WalkLimits,
    rows: Option<Rows>,
) -> Result<RawTree<B::El>, AxErr> {
    let mut w = Walker {
        b,
        clock,
        lim,
        start: clock.now(),
        count: 0,
        stopped: None,
        dropped: 0,
        rows,
        known: Vec::new(),
        cut: Vec::new(),
        web: 0,
    };
    let root = w.rec(root, Vec::new(), 0, None)?;
    let root = root.ok_or(AxErr::CannotComplete)?;
    Ok(RawTree {
        root,
        count: w.count,
        stopped: w.stopped,
        dropped: w.dropped,
        known: w.known,
        cut: w.cut,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_ax_api::fake::{FakeAx, FakeEl, FakeOp, FaultEffect};
    use fm_ax_api::snapshot::Snapshot;

    const TEXTEDIT: &str = include_str!("../testdata/textedit.json");

    fn fake() -> FakeAx {
        FakeAx::from_snapshot(Snapshot::from_json(TEXTEDIT).unwrap()).unwrap()
    }

    fn lim() -> WalkLimits {
        WalkLimits {
            max_raw: 3000,
            budget: Duration::from_secs(3),
            prune_outside: None,
        }
    }

    #[test]
    fn walks_the_window_with_names_and_paths() {
        let f = fake();
        let clock = f.clock();
        let t = walk(&f, clock.as_ref(), &FakeEl(2), lim()).unwrap();
        assert!(t.stopped.is_none());
        let mut names = Vec::new();
        t.root
            .visit(&mut |n, _| names.push((n.role(), n.name(), n.path.clone())));
        assert_eq!(names[0].0, "window");
        assert!(names.iter().any(|(r, n, _)| r == "button" && n == "Save"));
        assert!(
            names
                .iter()
                .any(|(r, n, _)| r == "checkbox" && n == "Hide extension")
        );
        assert_eq!(t.count, names.len());
    }

    #[test]
    fn stops_at_the_element_cap_and_the_time_budget() {
        let f = fake();
        let clock = f.clock();
        let mut l = lim();
        l.max_raw = 3;
        let t = walk(&f, clock.as_ref(), &FakeEl(2), l).unwrap();
        assert_eq!(t.count, 3);
        assert_eq!(t.stopped, Some(Stop::Elements(3)));
        assert!(t.stopped.unwrap().note().contains("after 3 elements"));

        f.inject(
            Some(FakeOp::Attrs),
            None,
            None,
            FaultEffect::Delay(Duration::from_millis(1000)),
            None,
        );
        let t = walk(&f, clock.as_ref(), &FakeEl(2), lim()).unwrap();
        assert_eq!(t.stopped, Some(Stop::Time(Duration::from_secs(3))));
        assert!(t.count <= 4, "{}", t.count);
    }

    #[test]
    fn numbers_print_plainly() {
        assert_eq!(fmt_num(3.0), "3");
        assert_eq!(fmt_num(0.5), "0.5");
        assert_eq!(fmt_num(12.25), "12.25");
    }
}
