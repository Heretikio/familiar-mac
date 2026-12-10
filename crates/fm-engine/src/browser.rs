//! The browser extension's two methods (M5 contract, DESIGN 10.3):
//! `familiar/browser/window` finds the browser window that holds a tab and
//! the native dialogs over it; `familiar/browser/input` acts on a tab at a
//! point in its CSS viewport, or types into what has focus there.
//!
//! Matching (no page or title marking is added): the window's bounds from
//! the extension (screen points, the space of AX frames), the title and URL
//! of the tab the window shows, and the tab group title ("Familiar: pi"),
//! which the tab strip shows to accessibility. Bounds and title come with
//! the window list; URL and group need a short walk and are read only when
//! the cheap facts do not decide. Two windows that still tie are not
//! guessed between: the answer is no window.
//!
//! Dialogs are only sheets on that window and dialog windows of the same
//! browser over it, never Familiar's own permission popups or extension
//! pages (the agent must not answer those; they are for the user).
//!
//! Input: screen point = the AXWebArea's origin + coordinate x tab zoom.
//! `familiar/browser/input` does not take over the real mouse and keyboard
//! (DECISIONS provisional "M5 Mac side" 1: that waits for its own step
//! through the lease), so a left or right click goes through accessibility to the element under the point
//! (its press or its menu, as `mac_press` does), typing and keys go to the
//! focused element of the page the way `mac_type` and `mac_key` do, and the
//! actions that need the real pointer (double and triple click, hover,
//! scroll, clicks with modifiers) answer `needs_takeover`. The result says
//! which way it went.

use std::time::Duration;

use fm_ax_api::names::{role, subrole};
use fm_ax_api::{AxBackend, Clock, Platform, Rect};
use fm_proto::browser::{
    BrowserTarget, Dialog, InputAction, InputArgs, WindowAnswer, mac_key_text,
};
use fm_proto::errors::ErrorCode;
use fm_proto::handler::{AuditFacts, CallContext};
use fm_proto::tools::{ComputerAction, ComputerArgs, KeyArgs, PressArgs, ReadArgs, TypeArgs};

use crate::resolve::fingerprint_in;
use crate::target::{App, Target, Win};
use crate::walk::{RawNode, WalkLimits, walk};
use crate::{Done, Engine, Fail, Res, err};

/// Bundle ids of the browsers the extension runs in, by the name it reports.
const SAFARI_IDS: &[&str] = &["com.apple.Safari", "com.apple.SafariTechnologyPreview"];
const FIREFOX_IDS: &[&str] = &[
    "org.mozilla.firefox",
    "org.mozilla.firefoxdeveloperedition",
    "org.mozilla.nightly",
    "io.gitlab.librewolf-community",
];

/// Bounds that differ by at most this much (points) are the same window.
const EXACT: f64 = 2.0;
/// Bounds within this are close (a browser that rounds its frame).
const NEAR: f64 = 12.0;

/// URL schemes of extension pages, never offered as dialogs.
const EXTENSION_SCHEMES: &[&str] = &[
    "chrome-extension://",
    "moz-extension://",
    "safari-web-extension://",
    "extension://",
];

/// Window titles of the Familiar browser extension's own prompts (its
/// permission prompt, the microphone prompt, "Use this browser?"), as the
/// window shows them (Chrome adds " - Google Chrome"). They are for the
/// user: never listed as dialogs, and refused as targets.
const PROMPT_TITLES: &[&str] = &[
    "Familiar: permission needed",
    "Familiar wants your microphone",
    "Use this browser?",
];

pub(crate) fn is_familiar_prompt_title(title: &str) -> bool {
    let t = title.trim();
    PROMPT_TITLES.iter().any(|p| t.starts_with(p))
}

/// The refusal of a browser window that shows one of Familiar's prompts.
pub(crate) fn prompt_refusal(app: &App, title: &str) -> Option<fm_proto::policy::RefusalReason> {
    let browser = browser_rank(app, &browser_order("")).is_some();
    (browser && is_familiar_prompt_title(title)).then(|| fm_proto::policy::RefusalReason::Window {
        label: format!("Familiar's own prompt in {} ({})", app.name, title.trim()),
    })
}

fn is_extension_url(url: &str) -> bool {
    EXTENSION_SCHEMES.iter().any(|s| url.starts_with(s))
}

/// The bundle ids that may be the named browser, then every other browser.
fn browser_order(name: &str) -> Vec<&'static str> {
    let n = name.trim().to_ascii_lowercase();
    let chromium = crate::enable::CHROMIUM_IDS;
    let first: Vec<&'static str> = match n.as_str() {
        "safari" => SAFARI_IDS.to_vec(),
        "firefox" | "librewolf" => FIREFOX_IDS.to_vec(),
        "edge" => chromium
            .iter()
            .copied()
            .filter(|i| i.starts_with("com.microsoft.edgemac"))
            .collect(),
        "brave" => chromium
            .iter()
            .copied()
            .filter(|i| i.starts_with("com.brave."))
            .collect(),
        "opera" => chromium
            .iter()
            .copied()
            .filter(|i| i.starts_with("com.operasoftware."))
            .collect(),
        _ => chromium.to_vec(),
    };
    let mut out = first;
    for id in chromium.iter().chain(SAFARI_IDS).chain(FIREFOX_IDS) {
        if !out.contains(id) {
            out.push(id);
        }
    }
    out
}

/// Is this app a browser the extension can run in?
fn browser_rank(app: &App, order: &[&str]) -> Option<usize> {
    let id = app.bundle_id.as_deref()?;
    order.iter().position(|b| b.eq_ignore_ascii_case(id))
}

/// A URL compared loosely: no trailing slash, no fragment.
fn norm_url(u: &str) -> String {
    let u = u.trim();
    let u = u.split('#').next().unwrap_or(u);
    u.trim_end_matches('/').to_string()
}

fn close(a: f64, b: f64, by: f64) -> bool {
    (a - b).abs() <= by
}

fn bounds_score(frame: Option<Rect>, want: Option<[f64; 4]>) -> i32 {
    match (frame, want) {
        (Some(f), Some([x, y, w, h])) => {
            let all = |by| {
                close(f.x, x, by) && close(f.y, y, by) && close(f.w, w, by) && close(f.h, h, by)
            };
            if all(EXACT) {
                4
            } else if all(NEAR) {
                2
            } else {
                0
            }
        }
        _ => 0,
    }
}

/// The window title shows the tab's title: Chrome adds " - Google Chrome"
/// (and a profile name), Firefox its own name, Safari nothing.
fn title_score(win_title: &str, tab_title: &str) -> i32 {
    let tab = tab_title.trim();
    let win = win_title.trim();
    if tab.is_empty() || win.is_empty() {
        return 0;
    }
    if win == tab {
        3
    } else if win.starts_with(tab) {
        2
    } else {
        0
    }
}

/// What a short walk of a window tells: its first web area (URL, frame) and
/// whether the tab strip shows the group title.
#[derive(Debug, Clone, Default)]
struct Probe {
    url: Option<String>,
    web: Option<Rect>,
    group: bool,
}

fn probe_tree<E: Clone>(root: &RawNode<E>, group: Option<&str>) -> Probe {
    let mut p = Probe::default();
    let want = group.map(|g| g.to_lowercase());
    root.visit(&mut |n, chain| {
        let in_web = chain.iter().any(|a| a.ax_role == role::AXWebArea);
        if n.ax_role == role::AXWebArea && p.web.is_none() && p.url.is_none() {
            p.url = n.url.clone().or_else(|| n.value_text());
            p.web = n.frame;
        }
        if let Some(w) = &want
            && !in_web
            && !p.group
        {
            let hit = [&n.title, &n.desc]
                .iter()
                .filter_map(|s| s.as_deref())
                .chain(n.value_text().as_deref())
                .any(|s| s.to_lowercase().contains(w.as_str()));
            p.group = hit;
        }
    });
    p
}

/// The matched window, with every window of its app.
type Matched<E> = (Target<E>, Vec<Win<E>>);

/// One window that may be the tab's.
struct Cand<E> {
    app: App,
    win: Win<E>,
    order: u32,
    score: i32,
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    /// `familiar/browser/window`.
    pub(crate) fn browser_window_answer(
        &self,
        t: &BrowserTarget,
    ) -> Res<(WindowAnswer, AuditFacts)> {
        self.need_trust()?;
        let Some((target, all)) = self.match_browser_window(t)? else {
            return Ok((
                WindowAnswer::default(),
                AuditFacts {
                    route: Some("browser-window".into()),
                    ..AuditFacts::default()
                },
            ));
        };
        let dialogs = self.dialogs_over(&target, &all);
        Ok((
            WindowAnswer {
                window: target.win.wref(),
                pid: Some(target.app.key.pid),
                dialogs,
            },
            AuditFacts {
                target: Some(target.audit()),
                route: Some("browser-window".into()),
                ..AuditFacts::default()
            },
        ))
    }

    /// The browser window that holds the tab, with every window of its app,
    /// or `None` when no window matches or two tie.
    fn match_browser_window(&self, t: &BrowserTarget) -> Res<Option<Matched<B::El>>> {
        let order = browser_order(&t.browser.name);
        let mut apps: Vec<(usize, App)> = self
            .apps()
            .into_iter()
            .filter_map(|a| browser_rank(&a, &order).map(|r| (r, a)))
            .collect();
        apps.sort_by_key(|(r, _)| *r);
        let want = t.window.bounds.rect();
        let (title, url) = t.shown();
        let cg = self.platform.windows();
        let mut cands: Vec<Cand<B::El>> = Vec::new();
        let mut wins_of: Vec<(App, Vec<Win<B::El>>)> = Vec::new();
        for (_, app) in apps {
            // A browser on the always-refused list is never matched.
            if self.app_refusal(&app).is_some() {
                continue;
            }
            // The window list only: no tree is switched on for a lookup
            // (the native dialog check runs after every failed browser call).
            let wins = match self.windows_plain(&app) {
                Ok(w) => w,
                Err(e) if e.code == ErrorCode::ScreenLocked => return Err(e.into()),
                Err(_) => continue,
            };
            for w in &wins {
                let dialog = matches!(
                    w.subrole.as_deref(),
                    Some(subrole::AXDialog) | Some(subrole::AXSystemDialog)
                );
                if dialog || (w.minimized && t.window.state != "minimized") {
                    continue;
                }
                let score = bounds_score(w.frame, want) + title_score(&w.title, title);
                if score == 0 {
                    continue;
                }
                let order =
                    w.cg.and_then(|id| cg.iter().find(|c| c.id == id))
                        .map(|c| c.order)
                        .unwrap_or(u32::MAX);
                cands.push(Cand {
                    app: app.clone(),
                    win: w.clone(),
                    order,
                    score,
                });
            }
            wins_of.push((app, wins));
        }
        // The cheap facts first; a walk for URL and group only on a tie.
        cands.sort_by(|a, b| b.score.cmp(&a.score).then(a.order.cmp(&b.order)));
        let tied = |c: &[Cand<B::El>]| c.len() > 1 && c[0].score == c[1].score;
        if tied(&cands) || cands.first().is_some_and(|c| c.score < 4) {
            let top = cands.first().map(|c| c.score).unwrap_or(0);
            for c in cands.iter_mut().filter(|c| c.score + 4 >= top) {
                let p = self.probe_window(&c.app, &c.win, t.group());
                if p.url
                    .as_deref()
                    .is_some_and(|u| !url.is_empty() && norm_url(u) == norm_url(url))
                {
                    c.score += 3;
                }
                if p.group {
                    c.score += 1;
                }
            }
            cands.sort_by(|a, b| b.score.cmp(&a.score).then(a.order.cmp(&b.order)));
        }
        // Enough to say: the bounds, or the title with the URL or group.
        let Some(best) = cands.first() else {
            return Ok(None);
        };
        if best.score < 4 || tied(&cands) {
            return Ok(None);
        }
        let best = cands.swap_remove(0);
        let all = wins_of
            .into_iter()
            .find(|(a, _)| a.key == best.app.key)
            .map(|(_, w)| w)
            .unwrap_or_default();
        Ok(Some((
            Target {
                app: best.app,
                win: best.win,
            },
            all,
        )))
    }

    /// A short walk of one window: its web area and the group title.
    fn probe_window(&self, app: &App, win: &Win<B::El>, group: Option<&str>) -> Probe {
        let w = win.el.clone();
        let lim = WalkLimits {
            max_raw: 1_500,
            budget: Duration::from_secs(1),
            prune_outside: None,
        };
        let group = group.map(String::from);
        self.ax(&app.key, &app.name, move |b, c| {
            walk(b, c, &w, lim)
                .ok()
                .map(|t| probe_tree(&t.root, group.as_deref()))
                .unwrap_or_default()
        })
        .unwrap_or_default()
    }

    /// Sheets on the window and dialog windows of the same app over it,
    /// without Familiar's own prompts and extension pages.
    fn dialogs_over(&self, t: &Target<B::El>, all: &[Win<B::El>]) -> Vec<Dialog> {
        let mut out = Vec::new();
        if let (Some(name), Some(w)) = (&t.win.sheet, t.win.wref())
            && !is_familiar_prompt_title(name)
        {
            out.push(Dialog {
                window: w,
                role: role::AXSheet.to_string(),
                title: name.clone(),
            });
        }
        let Some(frame) = t.win.frame else {
            return out;
        };
        for w in all {
            if w.el == t.win.el || w.minimized {
                continue;
            }
            let Some(sub) = w.subrole.as_deref() else {
                continue;
            };
            if sub != subrole::AXDialog && sub != subrole::AXSystemDialog {
                continue;
            }
            let over = w.frame.is_some_and(|f| crate::walk::intersects(&f, &frame));
            let Some(id) = w.wref() else { continue };
            if !over || is_familiar_prompt_title(&w.title) {
                continue;
            }
            let p = self.probe_window(&t.app, w, None);
            if p.url.as_deref().is_some_and(is_extension_url) {
                continue;
            }
            out.push(Dialog {
                window: id,
                role: sub.to_string(),
                title: w.title.clone(),
            });
        }
        out
    }

    /// `familiar/browser/input`.
    pub(crate) fn browser_input_run(&self, ctx: &CallContext, a: &InputArgs) -> Res<Done> {
        let act = a.action;
        let coord = match a.coordinate {
            Some([x, y]) if x.is_finite() && y.is_finite() && x >= 0.0 && y >= 0.0 => Some((x, y)),
            Some(_) => {
                return Err(err(
                    ErrorCode::InvalidArgs,
                    "coordinate must be two numbers of zero or more, in the tab's viewport pixels.",
                ));
            }
            None => None,
        };
        if act.is_pointer() && coord.is_none() {
            return Err(err(
                ErrorCode::InvalidArgs,
                format!(
                    "{} needs coordinate [x, y] in the tab's viewport pixels.",
                    act.as_str()
                ),
            ));
        }
        let text = a.text.as_deref().unwrap_or("");
        if !act.is_pointer() && text.is_empty() {
            return Err(err(
                ErrorCode::InvalidArgs,
                format!("{} needs text.", act.as_str()),
            ));
        }
        self.need_trust()?;
        let tab = a
            .target
            .tab
            .tab_id
            .map(|i| format!("tab {i}"))
            .unwrap_or_else(|| "the tab".into());
        let Some((t, _)) = self.match_browser_window(&a.target)? else {
            return Err(err(
                ErrorCode::WindowNotFound,
                format!(
                    "{} could not find the {} window that shows {tab}.",
                    fm_proto::os::PRODUCT,
                    if a.target.browser.name.is_empty() {
                        "browser"
                    } else {
                        &a.target.browser.name
                    }
                ),
            ));
        };
        // As a target: the page's tree switched on and settled (Chromium),
        // and the refusals checked.
        let t = match t.win.wref() {
            Some(w) => self.window_by_ref(&w)?,
            None => t,
        };
        self.check_target(&t)?;
        self.remember(ctx, &t);
        let takeover = |why: String| -> Fail {
            Fail::new(
                fm_proto::errors::ToolError::new(ErrorCode::NeedsTakeover, why),
                AuditFacts {
                    target: Some(t.audit()),
                    route: Some("browser-input".into()),
                    ..AuditFacts::default()
                },
            )
        };
        let mods = a
            .modifiers
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty());
        match act {
            InputAction::DoubleClick
            | InputAction::TripleClick
            | InputAction::Hover
            | InputAction::Scroll => {
                return Err(takeover(format!(
                    "{} on {tab} needs the real pointer (take-over), which familiar/browser/input does not use; left_click and right_click work through accessibility, and the browser's own input can {}.",
                    act.as_str(),
                    match act {
                        InputAction::Scroll => "scroll",
                        InputAction::Hover => "hover",
                        _ => "double-click",
                    }
                )));
            }
            InputAction::LeftClick | InputAction::RightClick if mods.is_some() => {
                return Err(takeover(format!(
                    "a click with {} held needs the real keyboard and pointer (take-over), which familiar/browser/input does not use.",
                    mods.unwrap_or_default()
                )));
            }
            _ => {}
        }
        let (raw, focused) = self.read_raw(&t, None, false)?;
        let zoom = a.target.zoom();
        match act {
            InputAction::LeftClick | InputAction::RightClick => {
                let (cx, cy) = coord.unwrap_or_default();
                self.click_at(ctx, &t, &raw.root, act, cx, cy, zoom, &tab)
            }
            _ => self.keys_to_focus(ctx, &t, &raw.root, focused, a, &tab),
        }
    }

    /// A click at a viewport point, through accessibility.
    #[allow(clippy::too_many_arguments)]
    fn click_at(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
        root: &RawNode<B::El>,
        act: InputAction,
        cx: f64,
        cy: f64,
        zoom: f64,
        tab: &str,
    ) -> Res<Done> {
        let audit = || AuditFacts {
            target: Some(t.audit()),
            route: Some("browser-input".into()),
            ..AuditFacts::default()
        };
        // The page: the first web area with a frame (the tab on screen).
        let mut web: Option<&RawNode<B::El>> = None;
        root.visit(&mut |n, _| {
            if web.is_none()
                && n.ax_role == role::AXWebArea
                && n.frame.is_some_and(|f| !f.is_empty())
            {
                web = Some(n);
            }
        });
        let Some(web) = web else {
            return Err(Fail::new(
                fm_proto::errors::ToolError::new(
                    ErrorCode::TreeUnavailable,
                    format!(
                        "the page of {tab} shows no accessibility tree yet, so there is no element to click."
                    ),
                ),
                audit(),
            ));
        };
        let wa = web.frame.unwrap_or_default();
        let (px, py) = (wa.x + cx * zoom, wa.y + cy * zoom);
        if !wa.contains(px, py) {
            return Err(Fail::new(
                fm_proto::errors::ToolError::new(
                    ErrorCode::InvalidArgs,
                    format!(
                        "({}, {}) is outside the page of {tab}, which is {} x {} viewport pixels at zoom {}.",
                        crate::walk::fmt_num(cx),
                        crate::walk::fmt_num(cy),
                        crate::walk::fmt_num((wa.w / zoom).floor()),
                        crate::walk::fmt_num((wa.h / zoom).floor()),
                        crate::walk::fmt_num(zoom)
                    ),
                ),
                audit(),
            ));
        }
        // The system's hit test, inside the page; else the deepest element
        // of the page whose frame holds the point.
        let pid = t.app.key.pid;
        let hit = self
            .ax(&t.app.key, &t.app.name, move |b, _| {
                b.element_at(&b.app_element(pid), px, py).ok().flatten()
            })
            .ok()
            .flatten();
        let mut chain_of: Option<Vec<&RawNode<B::El>>> = None;
        if let Some(h) = &hit {
            web.visit(&mut |n, chain| {
                if chain_of.is_none() && &n.el == h {
                    let mut c: Vec<&RawNode<B::El>> = chain.to_vec();
                    c.push(n);
                    chain_of = Some(c);
                }
            });
        }
        if chain_of.is_none() {
            web.visit(&mut |n, chain| {
                if n.frame.is_some_and(|f| f.contains(px, py)) {
                    let mut c: Vec<&RawNode<B::El>> = chain.to_vec();
                    c.push(n);
                    if chain_of.as_ref().is_none_or(|o| c.len() >= o.len()) {
                        chain_of = Some(c);
                    }
                }
            });
        }
        let chain = chain_of.unwrap_or_else(|| vec![web]);
        let wanted = match act {
            InputAction::RightClick => "AXShowMenu",
            _ => "AXPress",
        };
        // The element under the point, or the nearest one above it in the
        // page that takes the press (a link around its text).
        let pick = chain
            .iter()
            .rposition(|n| n.ax_role != role::AXWebArea && n.actions.iter().any(|x| x == wanted));
        let under = chain.last().copied().unwrap_or(web);
        let Some(i) = pick else {
            return Err(Fail::new(
                fm_proto::errors::ToolError::new(
                    ErrorCode::NeedsTakeover,
                    format!(
                        "at ({}, {}) of {tab} is {}, which takes no {} through accessibility; a real click needs take-over, which familiar/browser/input does not use.",
                        crate::walk::fmt_num(cx),
                        crate::walk::fmt_num(cy),
                        crate::resolve::fingerprint(under).label(),
                        if wanted == "AXPress" {
                            "press"
                        } else {
                            "context menu"
                        }
                    ),
                ),
                audit(),
            ));
        };
        let node = chain[i];
        let parent = if i > 0 { Some(chain[i - 1]) } else { None };
        let fp = fingerprint_in(node, parent);
        let label = fp.label();
        let n = self.assign_ref(ctx, t, &node.el, fp);
        let r = format!("m{n}");
        let mut done = match act {
            InputAction::RightClick => {
                self.mac_computer(ctx, &ComputerArgs::for_ref(ComputerAction::RightClick, &r))?
                    .done
            }
            _ => self.mac_press(
                ctx,
                &PressArgs {
                    element: r.clone(),
                    ..PressArgs::default()
                },
            )?,
        };
        let how = if act == InputAction::RightClick {
            "Opened the context menu of"
        } else {
            "Pressed"
        };
        done.text = format!(
            "{how} {label} [{r}] at ({}, {}) of {tab} through accessibility (screen point {}, {}), not with the real pointer.\n{}",
            crate::walk::fmt_num(cx),
            crate::walk::fmt_num(cy),
            crate::walk::fmt_num(px.round()),
            crate::walk::fmt_num(py.round()),
            done.text
        );
        done.audit.route = Some(format!(
            "browser-input-{}",
            done.audit.route.as_deref().unwrap_or("ax")
        ));
        Ok(done)
    }

    /// Typing and keys go to the page's focused element.
    fn keys_to_focus(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
        root: &RawNode<B::El>,
        focused: Option<B::El>,
        a: &InputArgs,
        tab: &str,
    ) -> Res<Done> {
        let mut found: Option<(Vec<&RawNode<B::El>>, bool)> = None;
        if let Some(f) = &focused {
            root.visit(&mut |n, chain| {
                if found.is_none() && &n.el == f {
                    let in_web = chain.iter().any(|x| x.ax_role == role::AXWebArea);
                    let mut c = chain.to_vec();
                    c.push(n);
                    found = Some((c, in_web));
                }
            });
        }
        let Some((chain, true)) = found else {
            return Err(Fail::new(
                fm_proto::errors::ToolError::new(
                    ErrorCode::NotSettable,
                    format!(
                        "nothing on the page of {tab} has keyboard focus, so there is nowhere to {}; click the field first (left_click with input \"os\", or the browser's own click), then repeat.",
                        if a.action == InputAction::Type {
                            "type"
                        } else {
                            "send keys"
                        }
                    ),
                ),
                AuditFacts {
                    target: Some(t.audit()),
                    route: Some("browser-input".into()),
                    ..AuditFacts::default()
                },
            ));
        };
        let node = chain[chain.len() - 1];
        let parent = chain.len().checked_sub(2).map(|i| chain[i]);
        let fp = fingerprint_in(node, parent);
        let label = fp.label();
        let n = self.assign_ref(ctx, t, &node.el, fp);
        let r = format!("m{n}");
        let text = a.text.clone().unwrap_or_default();
        let mut done = if a.action == InputAction::Type {
            self.mac_type(
                ctx,
                &TypeArgs {
                    text,
                    element: Some(r.clone()),
                    ..TypeArgs::default()
                },
            )?
        } else {
            self.mac_key(
                ctx,
                &KeyArgs {
                    text: mac_key_text(&text, a.modifiers.as_deref()),
                    ref_: Some(r.clone()),
                    ..KeyArgs::default()
                },
            )?
        };
        done.text = format!(
            "Into {label} [{r}], the focused element of {tab}, in the background (not the real keyboard):\n{}",
            done.text
        );
        done.audit.route = Some(format!(
            "browser-input-{}",
            done.audit.route.as_deref().unwrap_or("ax")
        ));
        Ok(done)
    }

    /// `mac_read` with `scope: "page"`: only the web page of a browser
    /// window, read as the subtree of its first web area and headed by the
    /// page's title and URL. With `ref_id` the scope changes nothing.
    pub(crate) fn read_page(&self, ctx: &CallContext, a: &ReadArgs) -> Res<Done> {
        let t = self.target_window(ctx, a.window.as_deref(), a.app.as_deref())?;
        let (raw, _) = self.read_raw(&t, None, false)?;
        let mut found: Option<(Vec<&RawNode<B::El>>, bool)> = None;
        raw.root.visit(&mut |n, chain| {
            let shown = n.frame.is_some_and(|f| !f.is_empty());
            if n.ax_role == role::AXWebArea && found.as_ref().is_none_or(|(_, s)| !s && shown) {
                let mut c = chain.to_vec();
                c.push(n);
                found = Some((c, shown));
            }
        });
        let Some((chain, _)) = found else {
            return Err(err(
                ErrorCode::TreeUnavailable,
                format!(
                    "{} shows no web page through accessibility; read it with scope \"window\".",
                    t.win.label()
                ),
            )
            .with_target(Some(t.audit())));
        };
        let node = chain[chain.len() - 1];
        let parent = chain.len().checked_sub(2).map(|i| chain[i]);
        let url = node.url.clone().unwrap_or_default();
        let title = node
            .title
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| t.win.title.clone());
        let fp = fingerprint_in(node, parent);
        let n = self.assign_ref(ctx, &t, &node.el, fp);
        let sub = ReadArgs {
            window: None,
            app: None,
            ref_id: Some(format!("m{n}")),
            scope: None,
            ..a.clone()
        };
        let mut done = self.mac_read(ctx, &sub)?;
        let mut head = format!("Page {}", crate::roles::quoted(&title, 120));
        if !url.is_empty() {
            head.push_str(&format!(" url={url}"));
        }
        if let Some(w) = t.win.wref() {
            head.push_str(&format!(" in {w}"));
        }
        done.text = format!("{head}\n{}", done.text);
        Ok(done)
    }

    /// The session's ref for an element of the target window.
    fn assign_ref(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
        el: &B::El,
        fp: crate::refs::Fingerprint,
    ) -> u64 {
        let mut st = self.lock();
        let ss = st.sessions.entry(ctx.session.clone()).or_default();
        ss.refs.assign(t.app.key, &t.win.el, el, fp, None, &mut || {
            self.next_ref.next()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_from_the_browser_tool() {
        assert_eq!(mac_key_text("ctrl+a BackSpace", None), "ctrl+a Delete");
        assert_eq!(mac_key_text("Page_Down Return", None), "PageDown Return");
        assert_eq!(mac_key_text("super+l", None), "cmd+l");
        assert_eq!(mac_key_text("a", Some("cmd+shift")), "cmd+shift+a");
        assert_eq!(mac_key_text("Delete", None), "Delete");
        assert_eq!(mac_key_text("delete", None), "ForwardDelete");
    }

    #[test]
    fn browser_order_puts_the_named_browser_first() {
        assert_eq!(browser_order("Safari")[0], "com.apple.Safari");
        assert_eq!(browser_order("Brave")[0], "com.brave.Browser");
        assert_eq!(browser_order("Chrome")[0], "com.google.Chrome");
        assert!(browser_order("Firefox").contains(&"com.google.Chrome"));
    }

    #[test]
    fn scores() {
        let f = Some(Rect::new(100.0, 60.0, 1100.0, 760.0));
        assert_eq!(bounds_score(f, Some([100.0, 60.0, 1100.0, 760.0])), 4);
        assert_eq!(bounds_score(f, Some([105.0, 60.0, 1100.0, 770.0])), 2);
        assert_eq!(bounds_score(f, Some([300.0, 60.0, 1100.0, 760.0])), 0);
        assert_eq!(bounds_score(None, Some([0.0, 0.0, 1.0, 1.0])), 0);
        assert_eq!(title_score("Inbox - Google Chrome", "Inbox"), 2);
        assert_eq!(title_score("Inbox", "Inbox"), 3);
        assert_eq!(title_score("News", "Inbox"), 0);
        assert_eq!(title_score("Inbox", ""), 0);
        assert_eq!(norm_url("https://a.example/x/#top"), "https://a.example/x");
        assert!(is_familiar_prompt_title(
            "Familiar: permission needed - Google Chrome"
        ));
        assert!(!is_familiar_prompt_title("Familiar faces - Google Chrome"));
        assert!(!is_familiar_prompt_title("Print"));
        assert!(is_extension_url(
            "chrome-extension://abc/permissions/prompt.html"
        ));
    }
}
