//! Reading tools: `mac_read` (the shaped tree), `mac_find` (local scoring)
//! and `mac_get_text` (text in reading order), plus the snapshots the
//! verdicts compare.

use fm_proto::os::TOOL_PREFIX;
use std::collections::{HashMap, HashSet};

use fm_ax_api::names::{attr, param, role};
use fm_ax_api::{AxBackend, AxErr, AxValue, Clock, Platform};
use fm_proto::errors::ErrorCode;
use fm_proto::handler::{AuditFacts, CallContext};
use fm_proto::tools::{FindArgs, GetTextArgs, ReadArgs, ReadFilter};

use crate::diff::{Change, LastRead, Snap, diff_lines, render_change};
use crate::find;
use crate::paging::{Page, page_of};
use crate::refs::{Coverage, Fingerprint};
use crate::resolve::Resolved;
use crate::roles::{quoted, thousands};
use crate::shape::{self, CHILD_CAP, RenderOpts, SNode, ShapeOpts, render_with, shape, shape_page};
use crate::target::Target;
use crate::walk::{RawNode, RawTree, Rows, WalkLimits, walk_rows};
use crate::{Done, Engine, Fail, Res, ax_error, err};

/// Said when a sheet is open, after a read or a diff.
const SHEET_NOTE: &str = " Sheet open: actions outside the sheet are blocked.";

/// A walked tree and the app's focused element.
pub(crate) type Walked<E> = (RawTree<E>, Option<E>);

/// A target, and the ref it came from when one was given.
type Targeted<E> = (Target<E>, Option<Resolved<E>>);

/// How a tree is shown.
#[derive(Debug, Clone, Copy)]
pub(crate) struct View {
    pub filter: ReadFilter,
    pub visible_only: bool,
    pub full_values: bool,
    pub frames: bool,
    pub depth: usize,
    pub max_chars: usize,
    /// One page of the `ref_id` element's children.
    pub page: Option<Page>,
}

impl Default for View {
    fn default() -> Self {
        View {
            filter: ReadFilter::Auto,
            visible_only: true,
            full_values: false,
            frames: false,
            depth: 25,
            max_chars: 12_000,
            page: None,
        }
    }
}

impl View {
    /// What makes two reads' lines comparable.
    fn settings(&self) -> String {
        format!(
            "{} {} {} {} {} {:?}",
            filter_name(self.filter),
            self.visible_only,
            self.full_values,
            self.frames,
            self.depth,
            self.page
        )
    }
}

/// A rendered read before it becomes text.
pub(crate) struct Parts {
    pub rendered: shape::Rendered,
    pub foot: String,
    pub title: String,
    pub focus: Option<String>,
    pub sheet: bool,
    /// The sentence `N of M elements shown (filter f).` in `foot`.
    pub shown_note: String,
    /// A paged read: what the page holds, to rewrite the footer when the
    /// body is cut at max_chars.
    pub page: Option<PageFacts>,
}

/// A paged read's container: its children before and after the page.
#[derive(Debug, Clone)]
pub(crate) struct PageFacts {
    /// `Rows` or `Children`.
    pub what: &'static str,
    pub before: usize,
    pub next: usize,
    pub more: usize,
    /// `more` is a lower bound.
    pub at_least: bool,
    /// The container's ref.
    pub n: u64,
    /// `Rows 101 to 200 of 500.` as `foot` has it.
    pub note: String,
}

/// The body of a read cut at `max` characters, with the footer told what
/// the cut left: the shown count counts only the lines kept, and on a paged
/// read the page note and the next offset name the last whole row printed
/// (the body's own continuation line is past the cut).
pub(crate) fn cut_read(p: &Parts, max: usize) -> String {
    let body = p.rendered.lines.join("\n");
    if body.chars().count() <= max {
        return format!("{body}\n{}", p.foot);
    }
    let hint = match &p.page {
        Some(_) => "",
        None => "ref_id",
    };
    let cut = cut_chars(&body, max, hint);
    // Lines kept whole (the cut keeps a long line's start, plus its note).
    let mut kept = 0;
    let mut n = 0;
    for l in &p.rendered.lines {
        let len = l.chars().count() + 1;
        if n + len > max {
            break;
        }
        n += len;
        kept += 1;
    }
    let is_more = |l: &str| l.trim_start().starts_with("... ");
    let shown = p.rendered.lines[..kept]
        .iter()
        .filter(|l| !is_more(l) && !l.trim_start().starts_with("columns: "))
        .count();
    let mut foot = p.foot.replacen(
        &p.shown_note,
        &p.shown_note.replacen(
            &format!("{} of", thousands(p.rendered.shown)),
            &format!("{} of", thousands(shown.min(p.rendered.shown))),
            1,
        ),
        1,
    );
    if let Some(pg) = &p.page {
        // The page's own rows: lines one level below the root line.
        let indent = |l: &str| l.len() - l.trim_start().len();
        let child = p
            .rendered
            .lines
            .iter()
            .skip(1)
            .map(|l| indent(l))
            .min()
            .unwrap_or(0);
        let starts: Vec<usize> = (1..p.rendered.lines.len())
            .filter(|&i| {
                let l = &p.rendered.lines[i];
                indent(l) == child && !is_more(l) && !l.trim_start().starts_with("columns: ")
            })
            .collect();
        // A row is whole when the line after its last line was kept too, or
        // it is the last line of all.
        let whole = starts
            .iter()
            .enumerate()
            .filter(|(k, _)| {
                let end = starts.get(k + 1).copied().unwrap_or_else(|| {
                    (starts[*k] + 1..p.rendered.lines.len())
                        .find(|&i| indent(&p.rendered.lines[i]) <= child)
                        .unwrap_or(p.rendered.lines.len())
                });
                end <= kept
            })
            .count();
        let lower = pg.what.to_lowercase();
        let total = pg.next + pg.more;
        let of = if pg.at_least {
            format!("at least {}", thousands(total))
        } else {
            thousands(total)
        };
        let next = pg.before + whole;
        let note = if whole == 0 {
            format!(
                "No whole {lower} fit in max_chars {max}: call {TOOL_PREFIX}read ref_id=m{} offset={} again with a larger max_chars or a smaller limit.",
                pg.n, pg.before
            )
        } else {
            format!(
                "{} {} to {} of {of} shown (cut at max_chars {max}); the next {lower}: {TOOL_PREFIX}read ref_id=m{} offset={next}.",
                pg.what,
                thousands(pg.before + 1),
                thousands(next),
                pg.n
            )
        };
        foot = foot.replacen(&pg.note, &note, 1);
    }
    format!("{cut}\n{foot}")
}

pub(crate) fn filter_name(f: ReadFilter) -> &'static str {
    match f {
        ReadFilter::Auto => "auto",
        ReadFilter::Interactive => "interactive",
        ReadFilter::All => "all",
    }
}

/// The fingerprint of a shaped element.
pub(crate) fn fp_of<E: Clone>(n: &SNode<E>) -> Fingerprint {
    Fingerprint {
        ax_role: n.ax_role.clone(),
        subrole: n.subrole.clone(),
        identifier: n.identifier.clone().filter(|s| !s.is_empty()),
        name: n.raw_name.clone(),
        value40: n.value40.clone(),
        path: n.path.clone(),
        frame: n.frame,
        role: n.role.clone(),
        slot: n.slot.clone(),
    }
}

fn rebase<E>(n: &mut RawNode<E>, base: &[u32]) {
    let mut p = base.to_vec();
    p.extend_from_slice(&n.path);
    n.path = p;
    for c in n.children.iter_mut() {
        rebase(c, base);
    }
}

/// Cuts `body` at `max` characters on a line boundary, with a note.
pub(crate) fn cut_chars(body: &str, max: usize, what: &str) -> String {
    if body.chars().count() <= max {
        return body.to_string();
    }
    let mut out = String::new();
    let mut n = 0;
    for l in body.lines() {
        let len = l.chars().count() + 1;
        if n + len > max {
            // A line longer than what is left: keep its start rather than nothing.
            if max - n > 40 {
                out.extend(l.chars().take(max - n - 1));
                out.push('\n');
            }
            break;
        }
        out.push_str(l);
        out.push('\n');
        n += len;
    }
    if what.is_empty() {
        // A page of one container: a part of it is a smaller page.
        out.push_str(&format!(
            "[Cut at max_chars {max}: raise max_chars, ask for a smaller limit, or use {TOOL_PREFIX}find.]"
        ));
    } else {
        out.push_str(&format!(
            "[Cut at max_chars {max}: raise max_chars, read one part with {what}, or use {TOOL_PREFIX}find.]"
        ));
    }
    out
}

/// The center of a frame in window points.
pub(crate) fn window_point(f: &fm_ax_api::Rect, win: Option<&fm_ax_api::Rect>) -> (i64, i64) {
    let (ox, oy) = win.map(|w| (w.x, w.y)).unwrap_or((0.0, 0.0));
    (
        (f.x + f.w / 2.0 - ox).round() as i64,
        (f.y + f.h / 2.0 - oy).round() as i64,
    )
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    pub(crate) fn walk_limits(&self, prune: Option<fm_ax_api::Rect>) -> WalkLimits {
        WalkLimits {
            max_raw: self.cfg.max_raw,
            budget: self.cfg.walk_budget,
            prune_outside: prune,
        }
    }

    /// Walks the target window, or a subtree of it, and reads the app's
    /// focused element in the same job.
    pub(crate) fn read_raw(
        &self,
        t: &Target<B::El>,
        sub: Option<(B::El, Vec<u32>)>,
        prune: bool,
    ) -> Res<Walked<B::El>> {
        self.read_raw_rows(t, sub, prune, None)
    }

    /// [`Self::read_raw`], reading in full only the rows that will be shown.
    pub(crate) fn read_raw_rows(
        &self,
        t: &Target<B::El>,
        sub: Option<(B::El, Vec<u32>)>,
        prune: bool,
        rows: Option<Rows>,
    ) -> Res<Walked<B::El>> {
        let pid = t.app.key.pid;
        let win = t.win.el.clone();
        let (root, base) = match sub {
            Some((e, p)) => (e, p),
            None => (win.clone(), Vec::new()),
        };
        let lim = self.walk_limits(if prune { t.win.frame } else { None });
        let r = self.ax(&t.app.key, &t.app.name, move |b, c| {
            let app = b.app_element(pid);
            let focused = match b.attr(&app, attr::AXFocusedUIElement) {
                Ok(Some(AxValue::El(e))) => Some(e),
                _ => match b.attr(&win, attr::AXFocusedUIElement) {
                    Ok(Some(AxValue::El(e))) => Some(e),
                    _ => None,
                },
            };
            walk_rows(b, c, &root, lim, rows).map(|t| (t, focused))
        })?;
        match r {
            Ok((mut tree, f)) => {
                if !base.is_empty() {
                    rebase(&mut tree.root, &base);
                    for c in tree.cut.iter_mut() {
                        let mut p = base.clone();
                        p.extend_from_slice(c);
                        *c = p;
                    }
                }
                Ok((tree, f))
            }
            Err(AxErr::InvalidElement) => Err(err(
                ErrorCode::WindowNotFound,
                format!("{} closed.", t.win.label()),
            )
            .with_target(Some(t.audit()))),
            Err(e) => Err(Fail::from(ax_error(e, &t.app.name)).with_target(Some(t.audit()))),
        }
    }

    /// `window "Untitled 2" [w4821] app=TextEdit focused`.
    fn window_line(&self, t: &Target<B::El>, root: &SNode<B::El>) -> String {
        let mut s = root.role.clone();
        let title = if t.win.title.is_empty() {
            &root.name
        } else {
            &t.win.title
        };
        if !title.is_empty() {
            s.push(' ');
            s.push_str(&quoted(title, shape::NAME_CUT));
        }
        if let Some(w) = t.win.wref() {
            s.push_str(&format!(" [{w}]"));
        }
        if t.app.name.contains(' ') {
            s.push_str(&format!(" app={}", quoted(&t.app.name, 60)));
        } else {
            s.push_str(&format!(" app={}", t.app.name));
        }
        if t.win.focused {
            s.push_str(" focused");
        }
        if t.win.minimized {
            s.push_str(" minimized");
        }
        if t.win.id_ambiguous {
            s.push_str(" (window id ambiguous: another window has the same bounds)");
        }
        s
    }

    /// Shapes and renders a walked tree, giving refs to the shown elements.
    pub(crate) fn render_tree(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
        raw: &RawTree<B::El>,
        focused: Option<B::El>,
        view: &View,
        sub: Option<u64>,
    ) -> String {
        let p = self.render_parts(ctx, t, raw, focused, view, sub);
        cut_read(&p, view.max_chars)
    }

    /// Shapes and renders a walked tree into lines, refs and the footer.
    pub(crate) fn render_parts(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
        raw: &RawTree<B::El>,
        focused: Option<B::El>,
        view: &View,
        sub: Option<u64>,
    ) -> Parts {
        let opts = ShapeOpts {
            filter: view.filter,
            visible_only: view.visible_only,
            window: t.win.frame,
            focused,
        };
        let shaped = match sub {
            Some(_) => shape_page(&raw.root, &opts, view.page),
            None => shape(&raw.root, &opts),
        };
        let o = RenderOpts {
            depth: view.depth,
            full_values: view.full_values,
            frames: view.frames,
            origin: t.win.frame.map(|f| (f.x, f.y)),
        };
        let root_ref = sub.map(|n| format!("m{n}"));
        let root_line = match sub {
            Some(_) => shape::line(&shaped, 0, root_ref.as_deref(), &o),
            None => self.window_line(t, &shaped),
        };
        // What this read covered: refs it looked for and did not see may
        // be taken over by recreated elements (DESIGN 7).
        let seen: Option<Coverage<B::El>> = raw.stopped.is_none().then(|| Coverage {
            seen: raw
                .elements()
                .into_iter()
                .chain(raw.known.iter().cloned())
                .collect::<HashSet<_>>(),
            root: raw.root.path.clone(),
            cut: raw.cut.iter().cloned().collect(),
            ids: {
                let mut ids: HashMap<String, usize> = HashMap::new();
                raw.root.visit(&mut |n, _| {
                    if let Some(id) = n.identifier.as_ref().filter(|i| !i.is_empty()) {
                        *ids.entry(id.clone()).or_default() += 1;
                    }
                });
                ids
            },
        });
        let app = t.app.key;
        let win = t.win.el.clone();
        let (rendered, focus) = {
            let mut st = self.lock();
            let ss = st.sessions.entry(ctx.session.clone()).or_default();
            let next = &self.next_ref;
            let mut label = |n: &SNode<B::El>| -> Option<String> {
                let k = ss
                    .refs
                    .assign(app, &win, &n.el, fp_of(n), seen.as_ref(), &mut || {
                        next.next()
                    });
                Some(format!("m{k}"))
            };
            let r = render_with(&shaped, root_line, root_ref.as_deref(), &o, &mut label);
            let mut focus = None;
            shaped.visit(&mut |n, _| {
                if focus.is_none() && n.focused {
                    focus = Some(n);
                }
            });
            let focus = focus.map(|n| match label(n) {
                Some(m) => format!("{} [{m}]", n.label()),
                None => n.label(),
            });
            ss.refs.evict(self.cfg.ref_cap, &win);
            (r, focus)
        };
        let mut foot = String::new();
        if sub.is_none()
            && let Some(f) = t.win.frame
        {
            foot.push_str(&format!(
                "Window frame: ({}, {}) {}x{} points. ",
                f.x.round() as i64,
                f.y.round() as i64,
                f.w.round() as i64,
                f.h.round() as i64
            ));
        }
        let shown_note = format!(
            "{} of {} elements shown (filter {}).",
            thousands(rendered.shown),
            thousands(raw.count),
            filter_name(view.filter)
        );
        foot.push_str(&shown_note);
        if let Some(n) = &shaped.page_note {
            foot.push(' ');
            foot.push_str(n);
        }
        let page = match (&shaped.page_note, sub) {
            (Some(note), Some(n)) if view.page.is_some() => Some(PageFacts {
                what: if shaped.row_container {
                    "Rows"
                } else {
                    "Children"
                },
                before: shaped.before,
                next: shaped.next,
                more: shaped.more,
                at_least: shaped.more_at_least,
                n,
                note: note.clone(),
            }),
            _ => None,
        };
        // A Chromium or Electron window is judged by its web content: its
        // browser UI is there even while the web area is empty.
        // A small native window with a few controls (an alert, a palette)
        // shows its content and is not thin.
        let content = self.window_content(&t.app, raw);
        if sub.is_none() && raw.stopped.is_none() && content < crate::context::FULL_TREE {
            foot.push_str(&format!(
                " Few elements (tree=thin): if a control you expect is missing, this app does not show it through accessibility; {}.",
                crate::context::thin_tree_note(self.platform.can_capture())
            ));
        }
        let mut sheet = false;
        raw.root
            .visit(&mut |n, _| sheet |= n.ax_role == role::AXSheet);
        if sheet {
            foot.push_str(SHEET_NOTE);
        }
        if rendered.depth_cut {
            foot.push_str(&format!(
                " Branches below depth {} were cut: raise depth or read one part with ref_id.",
                view.depth
            ));
        }
        if let Some(s) = raw.stopped {
            foot.push(' ');
            foot.push_str(&s.note_for(sub.is_some()));
        }
        Parts {
            rendered,
            foot,
            title: raw.root.title.clone().unwrap_or_default(),
            focus,
            sheet,
            shown_note,
            page,
        }
    }

    /// The target window now, shaped for comparison.
    pub(crate) fn snap(
        &self,
        t: &Target<B::El>,
    ) -> Result<Snap<B::El>, fm_proto::errors::ToolError> {
        let windows: Vec<(B::El, String, Option<u32>)> = match self.windows_of(&t.app) {
            Ok(ws) => ws.into_iter().map(|w| (w.el, w.title, w.cg)).collect(),
            Err(e) if e.code == ErrorCode::StaleRef => Vec::new(),
            Err(e) => return Err(e),
        };
        match self.read_raw(t, None, true) {
            Ok((raw, focused)) => {
                let root = shape(
                    &raw.root,
                    &ShapeOpts {
                        filter: ReadFilter::Auto,
                        visible_only: true,
                        window: t.win.frame,
                        focused: focused.clone(),
                    },
                );
                Ok(Snap {
                    alive: true,
                    title: raw.root.title.clone().unwrap_or_default(),
                    root: Some(root),
                    windows,
                    focused,
                    partial: raw.partial(),
                    mark: None,
                })
            }
            Err(f) if f.err.code == ErrorCode::WindowNotFound => Ok(Snap {
                alive: false,
                title: t.win.title.clone(),
                root: None,
                windows,
                focused: None,
                partial: false,
                mark: None,
            }),
            Err(f) => Err(f.err),
        }
    }

    /// The target of a tool that takes `window`, `app` or a ref to read under.
    fn target_or_ref(
        &self,
        ctx: &CallContext,
        window: Option<&str>,
        app: Option<&str>,
        r: Option<&str>,
    ) -> Res<Targeted<B::El>> {
        match r {
            Some(r) => {
                let res = self.resolve_ref(ctx, r)?;
                self.remember(ctx, &res.target);
                Ok((res.target.clone(), Some(res)))
            }
            None => Ok((self.target_window(ctx, window, app)?, None)),
        }
    }

    pub(crate) fn mac_read(&self, ctx: &CallContext, a: &ReadArgs) -> Res<Done> {
        if a.scope == Some(fm_proto::tools::ReadScope::Page) && a.ref_id.is_none() {
            return self.read_page(ctx, a);
        }
        let page = page_of(a.offset, a.limit, a.ref_id.as_deref())?;
        let (t, res) = self.target_or_ref(
            ctx,
            a.window.as_deref(),
            a.app.as_deref(),
            a.ref_id.as_deref(),
        )?;
        let view = View {
            filter: a.filter.unwrap_or_default(),
            visible_only: a.visible_only.unwrap_or(true),
            full_values: a.full_values.unwrap_or(false),
            frames: a.frames.unwrap_or(false),
            depth: a.depth.unwrap_or(25).clamp(1, 100) as usize,
            max_chars: a.max_chars.unwrap_or(12_000).clamp(100, 60_000) as usize,
            page,
        };
        let sub = res.as_ref().map(|r| (r.el.clone(), r.fp.path.clone()));
        // A page is read whether or not its rows are on screen.
        let prune = view.visible_only && view.filter != ReadFilter::All && page.is_none();
        let rows = (view.filter != ReadFilter::All).then_some(Rows {
            page,
            cap: CHILD_CAP,
        });
        let (raw, focused) = self.read_raw_rows(&t, sub, prune, rows)?;
        let scope = res.as_ref().map(|r| r.n);
        let p = self.render_parts(ctx, &t, &raw, focused, &view, scope);
        let full = cut_read(&p, view.max_chars);
        let now = LastRead {
            window: t.win.el.clone(),
            scope,
            settings: view.settings(),
            title: p.title.clone(),
            root_line: p.rendered.lines[0].clone(),
            focus: p.focus.clone(),
            lines: p
                .rendered
                .keys
                .iter()
                .cloned()
                .zip(p.rendered.lines.iter().cloned())
                .skip(1)
                .collect(),
            partial: raw.partial(),
        };
        let last = self.with_session(&ctx.session, |ss| {
            let last = ss.reads.get(&t.win.el, scope).cloned();
            ss.reads.put(now.clone());
            last
        });
        let mut text = if a.diff.unwrap_or(false) {
            let what = match &res {
                Some(r) => r.label(),
                None => t.win.label(),
            };
            self.diff_text(
                &what,
                last.as_ref(),
                &now,
                &p,
                &raw,
                &full,
                &view,
                scope.is_none(),
            )
        } else {
            full
        };
        // Given only app, the window read may be the wrong one (a palette,
        // an empty document): name the app's windows that show more.
        if a.app.is_some()
            && a.window.is_none()
            && res.is_none()
            && raw.stopped.is_none()
            && self.window_content(&t.app, &raw) < crate::context::FULL_TREE
            && let Some(hint) = self.read_elsewhere(&t, raw.count)
        {
            text.push('\n');
            text.push_str(&hint);
        }
        if let Some(note) = res.as_ref().and_then(|r| r.note.clone()) {
            text = format!("{note}\n{text}");
        }
        Ok(Done {
            text,
            audit: AuditFacts {
                target: Some(t.audit()),
                route: Some("ax-read".into()),
                ..AuditFacts::default()
            },
        })
    }

    /// `mac_read diff`: what changed since the last read of the same window
    /// (or the same `ref_id`), else the full tree with a note saying why.
    #[allow(clippy::too_many_arguments)]
    fn diff_text(
        &self,
        what: &str,
        last: Option<&LastRead<B::El>>,
        now: &LastRead<B::El>,
        p: &Parts,
        raw: &RawTree<B::El>,
        full: &str,
        view: &View,
        whole_window: bool,
    ) -> String {
        let Some(last) = last else {
            return format!(
                "No earlier read of this window in this session to compare with, so this is the full tree.\n{full}"
            );
        };
        if last.settings != now.settings {
            return format!(
                "Your last read of this window used other settings (filter, depth, visible_only, values or paging), so this is the full tree.\n{full}"
            );
        }
        let partial = last.partial || now.partial;
        let mut lines: Vec<String> = Vec::new();
        let no_label = |_: &SNode<B::El>| String::new();
        if whole_window && now.title != last.title {
            lines.push(render_change(
                &Change::<B::El>::TitleNow(now.title.clone()),
                None,
                &mut { no_label },
            ));
        } else if !whole_window && now.root_line != last.root_line {
            lines.push(format!("~{}", now.root_line));
        }
        if now.focus != last.focus {
            lines.push(match &now.focus {
                Some(f) => format!("focus moved to {f}"),
                None => "nothing here has focus now".to_string(),
            });
        }
        lines.extend(diff_lines(&last.lines, &now.lines, !partial));
        if lines.is_empty() {
            let mut s = format!("No changes in {what} since your last read.");
            if partial {
                s.push_str(" This read or the last one did not cover everything, so a removed element may not show.");
            }
            return s;
        }
        let mut out = format!(
            "Changes in {what} since your last read: {} line{}.\n{}",
            lines.len(),
            if lines.len() == 1 { "" } else { "s" },
            lines.join("\n")
        );
        let mut notes = String::new();
        if p.sheet {
            notes.push_str(SHEET_NOTE);
        }
        if partial {
            notes.push_str(" Removed lines are not listed: this read or the last one did not cover everything.");
        }
        if let Some(s) = raw.stopped {
            notes.push(' ');
            notes.push_str(&s.note_for(!whole_window));
        }
        if !notes.is_empty() {
            out.push('\n');
            out.push_str(notes.trim_start());
        }
        if out.len() >= full.len() {
            return format!(
                "Most of this window changed since your last read, so this is the full tree.\n{full}"
            );
        }
        cut_chars(&out, view.max_chars, "ref_id")
    }

    pub(crate) fn mac_find(&self, ctx: &CallContext, a: &FindArgs) -> Res<Done> {
        let t = self.target_window(ctx, a.window.as_deref(), a.app.as_deref())?;
        let (raw, focused) = self.read_raw(&t, None, false)?;
        let limit = a.limit.unwrap_or(10).clamp(1, 20) as usize;
        let found = find::search(&raw.root, &a.query, a.role.as_deref(), limit);
        let opts = ShapeOpts {
            filter: ReadFilter::All,
            visible_only: false,
            window: t.win.frame,
            focused,
        };
        let o = RenderOpts {
            depth: 1,
            full_values: false,
            frames: false,
            origin: None,
        };
        let app = t.app.key;
        let win = t.win.el.clone();
        let mut lines = Vec::new();
        {
            let mut st = self.lock();
            let ss = st.sessions.entry(ctx.session.clone()).or_default();
            for h in &found.hits {
                let n = shape::single(h.node, &opts);
                let k = ss.refs.assign(app, &win, &n.el, fp_of(&n), None, &mut || {
                    self.next_ref.next()
                });
                let mut l = format!("[m{k}] {}", n.label());
                if let Some(w) = &h.within {
                    l.push_str(&format!(" in {w}"));
                }
                if let Some(f) = n.frame {
                    let (x, y) = window_point(&f, t.win.frame.as_ref());
                    l.push_str(&format!(" at ({x}, {y})"));
                }
                let mut n2 = n.clone();
                n2.focused = false;
                let at = shape::attributes(&n2, &o);
                if !at.is_empty() {
                    l.push(' ');
                    l.push_str(&at);
                }
                lines.push(l);
            }
            ss.refs.evict(self.cfg.ref_cap, &win);
        }
        let q = quoted(&a.query, 80);
        // Given only app, one window was searched: when it has no match for
        // every word, say which of the app's other windows do.
        let elsewhere =
            (a.app.is_some() && a.window.is_none() && (found.hits.is_empty() || found.relaxed))
                .then(|| self.find_elsewhere(&t, &a.query, a.role.as_deref()))
                .flatten();
        let mut text = if found.hits.is_empty()
            && let Some(r) = a.role.as_deref().filter(|r| !r.trim().is_empty())
        {
            // Say that the role filter decided it, and which roles match.
            let any = find::search(&raw.root, &a.query, None, 20);
            let mut roles: Vec<String> = Vec::new();
            for h in &any.hits {
                let w = h.node.role();
                if !roles.contains(&w) {
                    roles.push(w);
                }
            }
            if roles.is_empty() {
                format!(
                    "Found 0 elements matching {q} with role {} in {}. Call {TOOL_PREFIX}read to see what is there.",
                    quoted(r, 40),
                    t.win.label()
                )
            } else {
                format!(
                    "Found 0 elements matching {q} with role {} in {}, but {} match without the role filter (roles: {}). Call again without role, or with one of those roles.",
                    quoted(r, 40),
                    t.win.label(),
                    any.total,
                    roles.join(", ")
                )
            }
        } else if found.hits.is_empty() {
            match &elsewhere {
                Some((true, _)) => {
                    format!("Found 0 elements matching {q} in {}.", t.win.label())
                }
                _ => format!(
                    "Found 0 elements matching {q} in {}. Call {TOOL_PREFIX}read to see what is there.",
                    t.win.label()
                ),
            }
        } else if found.relaxed {
            format!(
                "No element matches every word of {q}; closest matches (relaxed pass, not every word matched):\n{}",
                lines.join("\n")
            )
        } else {
            format!(
                "Found {} element{} matching {q}:\n{}",
                found.total,
                if found.total == 1 { "" } else { "s" },
                lines.join("\n")
            )
        };
        if found.total > found.hits.len() {
            text.push_str(&format!(
                "\nShowing {} of {}: add words, set role, or raise limit (up to 20).",
                found.hits.len(),
                found.total
            ));
        }
        if let Some(s) = raw.stopped {
            text.push('\n');
            text.push_str(&s.note());
        }
        if let Some((_, e)) = elsewhere {
            text.push('\n');
            text.push_str(&e);
        }
        Ok(Done {
            text,
            audit: AuditFacts {
                target: Some(t.audit()),
                route: Some("ax-find".into()),
                ..AuditFacts::default()
            },
        })
    }

    pub(crate) fn mac_get_text(&self, ctx: &CallContext, a: &GetTextArgs) -> Res<Done> {
        let (t, res) = self.target_or_ref(
            ctx,
            a.window.as_deref(),
            a.app.as_deref(),
            a.element.as_deref(),
        )?;
        if let Some(r) = &res
            && r.fp.subrole.as_deref() == Some("AXSecureTextField")
        {
            return Err(err(
                ErrorCode::RefusedField,
                format!("{} is a password field; its text is never read.", r.label()),
            )
            .with_target(Some(t.audit())));
        }
        let sub = res.as_ref().map(|r| (r.el.clone(), r.fp.path.clone()));
        let (raw, _) = self.read_raw(&t, sub, false)?;
        let mut webs: Vec<B::El> = Vec::new();
        raw.root.visit(&mut |n, _| {
            if n.ax_role == role::AXWebArea {
                webs.push(n.el.clone());
            }
        });
        let web_text: HashMap<B::El, String> = if webs.is_empty() {
            HashMap::new()
        } else {
            self.ax(&t.app.key, &t.app.name, move |b, _| {
                let mut m = HashMap::new();
                for w in webs {
                    let Ok(Some(AxValue::Int(len))) = b.attr(&w, attr::AXNumberOfCharacters) else {
                        continue;
                    };
                    if let Ok(Some(AxValue::Str(s))) =
                        b.param_attr(&w, param::AXStringForRange, AxValue::Range(0, len))
                        && !s.trim().is_empty()
                    {
                        m.insert(w, s);
                    }
                }
                m
            })?
        };
        let mut parts: Vec<String> = Vec::new();
        gather(&raw.root, &web_text, &mut parts);
        parts.dedup();
        let what = match &res {
            Some(r) => format!("{} in {}", r.label(), t.where_()),
            None => format!("{} in {}", t.win.label(), t.app.name),
        };
        let max = a.max_chars.unwrap_or(12_000).clamp(100, 60_000) as usize;
        let body = if parts.is_empty() {
            "(no text)".to_string()
        } else {
            cut_chars(&parts.join("\n"), max, "ref")
        };
        let mut text = format!("Text of {what}:\n{body}");
        if let Some(s) = raw.stopped {
            text.push('\n');
            text.push_str(&s.note_for(res.is_some()));
        }
        if let Some(note) = res.as_ref().and_then(|r| r.note.clone()) {
            text = format!("{note}\n{text}");
        }
        Ok(Done {
            text,
            audit: AuditFacts {
                target: Some(t.audit()),
                route: Some("ax-get-text".into()),
                ..AuditFacts::default()
            },
        })
    }
}

/// Children in reading order: top to bottom (in 6-point bands), then left
/// to right. A child without a frame stays right after its predecessor.
fn reading_order<E>(kids: &[RawNode<E>]) -> Vec<&RawNode<E>> {
    let mut last = (i64::MIN, i64::MIN);
    let mut keyed: Vec<((i64, i64), &RawNode<E>)> = kids
        .iter()
        .map(|k| {
            if let Some(f) = k.frame.filter(|f| !f.is_empty()) {
                last = ((f.y / 6.0).floor() as i64, f.x.round() as i64);
            }
            (last, k)
        })
        .collect();
    keyed.sort_by_key(|(key, _)| *key);
    keyed.into_iter().map(|(_, k)| k).collect()
}

fn gather<E: Clone + Eq + std::hash::Hash>(
    n: &RawNode<E>,
    web: &HashMap<E, String>,
    out: &mut Vec<String>,
) {
    if n.is_password() {
        return;
    }
    match n.ax_role.as_str() {
        "AXStaticText" => {
            let t = n.name();
            if !t.trim().is_empty() {
                out.push(t);
            }
            return;
        }
        "AXTextArea" | "AXTextField" | "AXComboBox" => {
            if let Some(v) = n.value_text().filter(|v| !v.trim().is_empty()) {
                out.push(v);
            }
            return;
        }
        "AXWebArea" => {
            if let Some(t) = web.get(&n.el) {
                out.push(t.clone());
                return;
            }
        }
        _ => {}
    }
    for c in reading_order(&n.children) {
        gather(c, web, out);
    }
}
