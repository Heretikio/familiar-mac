//! Hints that point at an app's other windows. `mac_find` and `mac_read`
//! given only `app` look at one window (focused, else main, else the first
//! on screen). When that window has nothing for the call (no match, or a
//! thin tree), the app's other windows are looked at, a few and briefly,
//! and the result names the ones that do have something, with the exact
//! next call. Nothing from those windows is returned and no refs are given
//! for them: the agent asks for the window it wants.

use fm_proto::os::TOOL_PREFIX;
use std::time::Duration;

use fm_ax_api::{AxBackend, Clock, Platform};
use serde_json::{Value, json};

use crate::Engine;
use crate::context::FULL_TREE;
use crate::find;
use crate::shape::{self, ShapeOpts};
use crate::target::{App, Target, Win};
use crate::walk::{RawTree, WalkLimits, walk};
use fm_proto::tools::ReadFilter;

/// Other windows looked at, at most.
pub(crate) const MAX_OTHER: usize = 5;
/// Elements read per other window, at most.
const OTHER_RAW: usize = 1_500;
/// Time per other window, on the Clock.
const OTHER_BUDGET: Duration = Duration::from_millis(500);
/// Time for all other windows together, on the Clock.
const TOTAL_BUDGET: Duration = Duration::from_millis(1_500);

/// What a look at the other windows found.
struct Looked<E> {
    /// Windows walked, with their trees.
    walked: Vec<(Win<E>, RawTree<E>)>,
    /// Windows left out: over the limit, out of time, or unreadable.
    skipped: usize,
}

/// `{"query":"Save","window":"w12"}`: a call's arguments as JSON.
fn args(v: Value) -> String {
    v.to_string()
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    /// How much a walked window shows: a Chromium or Electron window is
    /// judged by its web content, a small native window with a few
    /// controls counts as full (see `mac_context`'s `tree=`).
    pub(crate) fn window_content(&self, app: &App, raw: &RawTree<B::El>) -> usize {
        match self.web_kind(app) {
            Some(_) => crate::enable::web_content(&raw.root).unwrap_or(raw.count),
            None if crate::enable::native_full(&raw.root) => FULL_TREE,
            None => raw.count,
        }
    }

    /// The app's other windows that have a `w<id>` and are not refused,
    /// walked with small limits, front to back, bounded in count and time.
    fn look_elsewhere(&self, t: &Target<B::El>) -> Looked<B::El> {
        let mut out = Looked {
            walked: Vec::new(),
            skipped: 0,
        };
        // Plain: the target's call already switched a tree on if it needed it.
        let Ok(wins) = self.windows_plain(&t.app) else {
            return out;
        };
        let others: Vec<Win<B::El>> = wins
            .into_iter()
            .filter(|w| w.el != t.win.el && w.wref().is_some())
            .collect();
        let start = self.clock.now();
        for (i, w) in others.iter().enumerate() {
            let spent = self.clock.now().saturating_duration_since(start);
            if i >= MAX_OTHER || spent >= TOTAL_BUDGET {
                out.skipped += others.len() - i;
                break;
            }
            // A refused window (a System Settings pane) is never searched or
            // named; only its sidebar is looked at to judge the pane.
            if self.window_refusal(&t.app, w).is_some() {
                continue;
            }
            let el = w.el.clone();
            let lim = WalkLimits {
                max_raw: self.cfg.max_raw.min(OTHER_RAW),
                budget: self.cfg.walk_budget.min(OTHER_BUDGET),
                prune_outside: None,
            };
            match self.ax(&t.app.key, &t.app.name, move |b, c| walk(b, c, &el, lim)) {
                Ok(Ok(raw)) => out.walked.push((w.clone(), raw)),
                _ => out.skipped += 1,
            }
        }
        out
    }

    /// For `mac_find` given only `app` when the window it searched has no
    /// match for every word: the other windows that do, and the call that
    /// searches the best one, and whether any matched. `None` when the app
    /// has no other window to look at.
    pub(crate) fn find_elsewhere(
        &self,
        t: &Target<B::El>,
        query: &str,
        role: Option<&str>,
    ) -> Option<(bool, String)> {
        let looked = self.look_elsewhere(t);
        if looked.walked.is_empty() && looked.skipped == 0 {
            return None;
        }
        let mut found: Vec<(Win<B::El>, usize, String)> = Vec::new();
        for (w, raw) in &looked.walked {
            let f = find::search(&raw.root, query, role, 1);
            if f.relaxed || f.hits.is_empty() {
                continue;
            }
            let opts = ShapeOpts {
                filter: ReadFilter::All,
                visible_only: false,
                window: w.frame,
                focused: None,
            };
            let first = shape::single(f.hits[0].node, &opts).label();
            found.push((w.clone(), f.total, first));
        }
        let app = &t.app.name;
        let mut s = String::new();
        if found.is_empty() {
            s.push_str(&format!(
                "No other window of {app} matches every word either ({} looked at",
                plural(looked.walked.len(), "window", "windows")
            ));
            if looked.skipped > 0 {
                s.push_str(&format!(", {} not", looked.skipped));
            }
            s.push_str(").");
            return Some((false, s));
        }
        // Most matches first; the front-most window wins a tie.
        found.sort_by_key(|a| std::cmp::Reverse(a.1));
        s.push_str(&format!(
            "Other windows of {app} have matches (given only app, {TOOL_PREFIX}find searches one window):"
        ));
        for (w, n, first) in &found {
            s.push_str(&format!(
                "\n- {}{}: {}, first {first}",
                w.label(),
                if w.minimized { " minimized" } else { "" },
                plural(*n, "match", "matches")
            ));
        }
        if looked.skipped > 0 {
            s.push_str(&format!(
                "\n({} not looked at.)",
                plural(looked.skipped, "other window", "other windows")
            ));
        }
        let mut a = json!({"query": query, "window": found[0].0.wref()});
        if let Some(r) = role {
            a["role"] = json!(r);
        }
        s.push_str(&format!("\nNext call: {TOOL_PREFIX}find {}", args(a)));
        Some((true, s))
    }

    /// For `mac_read` given only `app` when the window it read shows few
    /// elements: the other windows that show more, and the call that reads
    /// the fullest one. `None` when no other window shows more.
    pub(crate) fn read_elsewhere(&self, t: &Target<B::El>, count: usize) -> Option<String> {
        let looked = self.look_elsewhere(t);
        let mut fuller: Vec<(Win<B::El>, usize, bool)> = looked
            .walked
            .iter()
            .filter(|(_, raw)| raw.count > count)
            .filter(|(_, raw)| self.window_content(&t.app, raw) >= FULL_TREE)
            .map(|(w, raw)| (w.clone(), raw.count, raw.stopped.is_some()))
            .collect();
        if fuller.is_empty() {
            return None;
        }
        fuller.sort_by_key(|a| std::cmp::Reverse(a.1));
        let mut s = format!(
            "Other windows of {} show more (given only app, {TOOL_PREFIX}read reads one window):",
            t.app.name
        );
        for (w, n, cut) in &fuller {
            let more = if *cut { "+" } else { "" };
            s.push_str(&format!(
                "\n- {}{}: {n}{more} elements",
                w.label(),
                if w.minimized { " minimized" } else { "" },
            ));
        }
        s.push_str(&format!(
            "\nNext call: {TOOL_PREFIX}read {}",
            args(json!({"window": fuller[0].0.wref()}))
        ));
        Some(s)
    }
}
