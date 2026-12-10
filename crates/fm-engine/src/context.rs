//! `mac_context` and `mac_open` (DESIGN 6.2).
//!
//! `mac_context` works without Accessibility: the app list comes from the
//! platform, and the result then says what is missing. Refused apps are
//! listed as refused, without windows.

use fm_proto::os::{PRODUCT, TOOL_PREFIX, localize};
use std::time::Duration;

use fm_ax_api::{ActivationPolicy, AxBackend, AxErr, Clock, OpenSpec, Platform};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{AuditFacts, CallContext};
use fm_proto::ids::AppSpec;
use fm_proto::policy::TargetIdentity;
use fm_proto::text::app_names_match;
use fm_proto::tools::{ContextArgs, OpenArgs};

use crate::enable::probe;
use crate::roles::quoted;
use crate::target::{App, Target, Win, WinsErr, app_audit, match_windows, read_windows};
use crate::{Done, Engine, Fail, Res, err};

/// Fewer raw elements than this in a window is a thin tree.
pub(crate) const FULL_TREE: usize = 10;

/// What a thin tree means for the agent (Chromium and Electron trees are
/// switched on, screenshots where the platform has them).
pub(crate) const THIN_TREE_NOTE: &str = "use mac_menu or mac_find for it, or mac_computer screenshot to see it and coordinates to act (Chromium and Electron trees are switched on by the first call that targets the app)";

/// [`THIN_TREE_NOTE`] where screenshots are not available (Linux today).
pub(crate) const THIN_TREE_NOTE_NO_SHOTS: &str = "use mac_menu or mac_find for it (screenshots are not available on this system yet); if neither reaches it, tell the user";

/// The thin-tree advice for a platform, localized.
pub(crate) fn thin_tree_note(can_capture: bool) -> String {
    localize(if can_capture {
        THIN_TREE_NOTE
    } else {
        THIN_TREE_NOTE_NO_SHOTS
    })
    .into_owned()
}

/// What a refused window still allows (DECISIONS 28).
const CLOSE_ONLY: &str = "Only mac_window close or mac_quit work on it.";

/// What a refused window that is off-screen still allows.
const OFF_SCREEN_ONLY: &str = "off-screen (minimized or on another Space): mac_window close reaches it only when minimized; mac_quit always works.";

/// `  w9500 (refused, not read) Only mac_window close or mac_quit work on it.`
/// for each window of a refused app, from CGWindowList alone.
fn refused_window_lines(cg: &[fm_ax_api::CgWindow], pid: i32) -> Vec<String> {
    // Not the menu-bar strips macOS 27 keeps for an app (full width at the
    // top, menu-bar high, off screen): they are no window to close (live,
    // Keychain Access listed four of them first, and closing one answered
    // window_not_found).
    let mut ws: Vec<&fm_ax_api::CgWindow> = cg
        .iter()
        .filter(|w| w.pid == pid && w.layer == 0 && !is_menu_strip(w))
        .collect();
    ws.sort_by_key(|w| (!w.on_screen, w.order));
    ws.iter()
        .map(|w| {
            if w.on_screen {
                format!(
                    "  {} (refused, not read) {}",
                    fm_proto::ids::WindowRef(w.id),
                    localize(CLOSE_ONLY)
                )
            } else {
                format!(
                    "  {} (refused, not read) {}",
                    fm_proto::ids::WindowRef(w.id),
                    localize(OFF_SCREEN_ONLY)
                )
            }
        })
        .collect()
}

/// A menu-bar strip: off screen, at the top edge, at most 40 points high.
fn is_menu_strip(w: &fm_ax_api::CgWindow) -> bool {
    !w.on_screen && w.bounds.y <= 0.0 && w.bounds.h <= 40.0
}

/// `Displays (2):` then `  display:1 main 1512x982 at (0, 0), scale 2`,
/// frames in global top-left points (negative left of or above main).
fn display_lines(ds: &[fm_ax_api::capture::Display]) -> Vec<String> {
    let mut out = vec![format!("Displays ({}), in global points:", ds.len())];
    for d in ds {
        out.push(format!(
            "  {}{} {}x{} at ({}, {}), scale {}",
            crate::geometry::display_ref(d),
            if d.main { " main" } else { "" },
            d.frame.w.round() as i64,
            d.frame.h.round() as i64,
            d.frame.x.round() as i64,
            d.frame.y.round() as i64,
            crate::walk::fmt_num(d.scale)
        ));
    }
    out
}

fn size(w: &Win<impl Clone>) -> String {
    w.frame
        .map(|f| format!(" {}x{}", f.w.round() as i64, f.h.round() as i64))
        .unwrap_or_default()
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    pub(crate) fn mac_context(&self, ctx: &CallContext, a: &ContextArgs) -> Res<Done> {
        // While the screen is locked every window list is the app itself
        // (DESIGN 6.4): say so rather than list windows without ids.
        self.need_unlocked()?;
        let trusted = self.backend.trusted();
        // Screen Recording from the silent preflight only (DESIGN 9.1).
        let screen = if !self.platform.can_capture() {
            "not used (screenshots are not available on this system yet)"
        } else if !self.platform.screen_capture_allowed() {
            "NOT granted (no screenshots; tree tools work without it)"
        } else if !self.refusals.screenshots_allowed() {
            "granted, screenshots off in settings"
        } else {
            "granted"
        };
        let mut out = vec![format!(
            "{PRODUCT} {}: background mode ({}), approval {}, not paused. Accessibility: {}. Screen Recording: {screen}.",
            fm_proto::VERSION,
            self.takeover_state(),
            self.refusals.approval_words(),
            if trusted { "granted" } else { "NOT granted" }
        )];
        if !trusted {
            out.push(
                localize("Without Accessibility, windows, trees and actions are unavailable: ask the user to open Familiar for Mac from the menu bar and grant Accessibility. The app list below comes from the system.")
                    .into(),
            );
        }
        let all = a.all.unwrap_or(false);
        let mut apps: Vec<App> = self.apps();
        if let Some(spec) = &a.app {
            apps = match self.resolve_app(spec) {
                Ok(app) => vec![app],
                Err(e) if e.code == ErrorCode::AmbiguousApp => {
                    let want = spec.trim();
                    apps.into_iter()
                        .filter(|x| {
                            app_names_match(&x.name, want)
                                || x.bundle_id
                                    .as_deref()
                                    .is_some_and(|b| b.eq_ignore_ascii_case(want))
                                || fm_proto::text::normalize_app_name(&x.name)
                                    .contains(&fm_proto::text::normalize_app_name(want))
                        })
                        .collect()
                }
                Err(e) => return Err(e.into()),
            };
        } else if !all {
            apps.retain(|x| x.policy == ActivationPolicy::Regular);
        }
        apps.sort_by(|x, y| {
            y.frontmost
                .cmp(&x.frontmost)
                .then(x.name.to_lowercase().cmp(&y.name.to_lowercase()))
        });
        let windows = a.windows.unwrap_or(true) && trusted;
        let mut thin = false;
        // Ask every app at once: each app's worker answers in parallel.
        let cg = self.platform.windows();
        let mut pending = Vec::new();
        for app in &apps {
            if !windows || self.app_refusal(app).is_some() {
                pending.push(None);
                continue;
            }
            let pid = app.key.pid;
            // A Chromium or Electron window is judged by its web content.
            let web = self.web_kind(app).is_some();
            pending.push(Some(self.ax_submit(&app.key, move |b, c| {
                let wins = read_windows(b, pid)?;
                let probed = match wins.first() {
                    Some(w) => match probe(b, c, &w.el, web) {
                        Ok(p) => Some(p),
                        Err(AxErr::CannotComplete) => {
                            return Err(WinsErr::Ax(AxErr::CannotComplete));
                        }
                        Err(_) => None,
                    },
                    None => None,
                };
                Ok::<_, WinsErr>((wins, probed))
            })));
        }
        out.push(format!(
            "Apps ({}, frontmost first){}:",
            apps.len(),
            if all {
                ""
            } else {
                "; all: true adds background apps"
            }
        ));
        for (app, p) in apps.iter().zip(pending) {
            let mut line = app.label();
            if app.frontmost {
                line.push_str(" frontmost");
            }
            if app.hidden {
                line.push_str(" hidden");
            }
            match app.policy {
                ActivationPolicy::Regular => {}
                ActivationPolicy::Accessory => line.push_str(" menu-bar-app"),
                ActivationPolicy::Prohibited => line.push_str(" background-only"),
            }
            if let Some(why) = self.app_refusal(app) {
                line.push_str(&format!(" refused: {}", why.message()));
                out.push(line);
                // Window ids only, from the window list (nothing is read
                // through accessibility), so the agent can close one
                // (DECISIONS 28). A fixed entry lists none.
                if windows && why.allows_close_and_quit() {
                    out.extend(refused_window_lines(&cg, app.key.pid));
                }
                continue;
            }
            let Some(p) = p else {
                out.push(line);
                continue;
            };
            match p.wait_for(
                Duration::from_millis(2500).min(self.cfg.ax_deadline),
                &app.name,
            ) {
                Ok(Ok((wins, probed))) => {
                    if !wins.is_empty() {
                        for h in self.app_hints(ctx, app, probed) {
                            thin |= h == "tree=thin" || h == "tree=none";
                            line.push(' ');
                            line.push_str(&h);
                        }
                    }
                    out.push(line);
                    let mut ws: Vec<Win<B::El>> = wins.into_iter().map(|w| w.into_win()).collect();
                    match_windows(&mut ws, &cg, app.key.pid);
                    for w in &ws {
                        out.push(self.context_window_line(app, w, &cg));
                    }
                }
                // The app listed itself as its window: the screen is
                // locked, so nothing else read now means anything.
                Ok(Err(WinsErr::Locked)) => {
                    return Err(Fail::from(crate::screen_locked_error()));
                }
                Ok(Err(WinsErr::Ax(AxErr::CannotComplete))) | Err(_) => {
                    line.push_str(" tree=none (not answering)");
                    out.push(line);
                }
                Ok(Err(WinsErr::Ax(AxErr::NotImplemented))) => {
                    line.push_str(" tree=none");
                    out.push(line);
                }
                Ok(Err(_)) => out.push(line),
            }
        }
        if a.displays == Some(true) {
            out.extend(display_lines(&self.platform.displays()));
        }
        if thin {
            out.push(format!(
                "tree=thin or tree=none: that app shows little through accessibility; {}.",
                thin_tree_note(self.platform.can_capture())
            ));
        }
        let last = self.with_session(&ctx.session, |s| s.last.clone());
        if let Some((key, el)) = last
            && let Some(app) = apps.iter().find(|x| x.key == key)
            // Never switches a tree on (DESIGN 10.1).
            && let Ok(ws) = self.windows_plain(app)
            && let Some(w) = ws.iter().find(|w| w.el == el)
        {
            out.push(format!(
                "This session last used {} in {}; tools without window or app use it.",
                w.label(),
                app.name
            ));
        }
        Ok(Done {
            text: out.join("\n"),
            audit: AuditFacts {
                route: Some("context".into()),
                ..AuditFacts::default()
            },
        })
    }

    /// `  w4821 "Untitled 2" 900x700 focused sheet="Save As"`.
    fn context_window_line(&self, app: &App, w: &Win<B::El>, cg: &[fm_ax_api::CgWindow]) -> String {
        let mut s = String::from("  ");
        match w.wref() {
            Some(r) => s.push_str(&r),
            None => s.push_str("(no window id)"),
        }
        if app.is_system_settings()
            && let Some(why) = self.window_refusal(app, w)
        {
            s.push_str(&format!(
                " refused: {} {}",
                why.message(),
                localize(CLOSE_ONLY)
            ));
            return s;
        }
        s.push(' ');
        s.push_str(&quoted(&w.title, 80));
        s.push_str(&size(w));
        if w.focused {
            s.push_str(" focused");
        }
        if w.minimized {
            s.push_str(" minimized");
        } else if let Some(id) = w.cg
            && cg.iter().any(|c| c.id == id && !c.on_screen)
        {
            s.push_str(" off-screen");
        }
        if let Some(sh) = &w.sheet {
            s.push_str(&format!(" sheet={}", quoted(sh, 60)));
        }
        if w.subrole.as_deref() == Some("AXDialog") {
            s.push_str(" dialog");
        }
        if w.id_ambiguous {
            s.push_str(" (id ambiguous: same bounds as another window; use app instead)");
        }
        s
    }

    pub(crate) fn mac_open(&self, ctx: &CallContext, a: &OpenArgs) -> Res<Done> {
        if a.activate == Some(true) {
            // A take-over (DESIGN 8.2): open in the background, then bring
            // it to the front under the lease.
            if let Some(f) = self.activate_refused() {
                return Err(f);
            }
            let bg = OpenArgs {
                activate: None,
                ..a.clone()
            };
            let opened = self.mac_open(ctx, &bg)?;
            return self.activate_opened(ctx, opened);
        }
        self.need_trust()?;
        let spec = AppSpec::parse(&a.app);
        // Refuse before launching when the request already names a refused app.
        let mut pre = TargetIdentity {
            pid: 0,
            name: a.app.trim().trim_end_matches(".app").to_string(),
            ..TargetIdentity::default()
        };
        if let AppSpec::BundleId(id) = &spec {
            pre.bundle_id = Some(id.clone());
        }
        // A path is checked by the identity of the bundle it names, read
        // before anything launches; a path that is not a readable app
        // bundle is not opened at all.
        if let AppSpec::Path(p) = &spec {
            let Some(id) = self.platform.bundle_id_at(p) else {
                return Err(err(
                    ErrorCode::AppNotFound,
                    format!(
                        "{} is not an app bundle whose identity can be read, so it was not opened.",
                        quoted(&a.app, 80)
                    ),
                ));
            };
            pre.bundle_id = Some(id);
            pre.containers = self.platform.container_bundle_ids(p);
            pre.name = std::path::Path::new(p.trim_end_matches('/'))
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
        if let Ok(running) = self.resolve_app(&a.app) {
            pre = self.identity_of(&running);
        }
        if let Some(why) = self.refusals.check(&pre) {
            return Err(self.refused(why, None));
        }
        let front = self.platform.frontmost_pid();
        let open = OpenSpec {
            app: spec,
            file: a.file.clone(),
            url: a.url.clone(),
            activate: false,
        };
        let pid = self
            .platform
            .open_app(&open, self.cfg.open_wait)
            .map_err(|m| {
                Fail::from(ToolError::new(
                    ErrorCode::AppNotFound,
                    format!(
                        "could not open {}: {}.",
                        quoted(&a.app, 80),
                        m.trim_end_matches('.')
                    ),
                ))
            })?;
        let start = self.clock.now();
        let mut next_progress = Duration::from_secs(1);
        let app = loop {
            if let Some(app) = self.app_by_pid(pid) {
                break app;
            }
            let el = self.clock.now().saturating_duration_since(start);
            if el >= self.cfg.open_wait {
                return Err(err(
                    ErrorCode::AppNotFound,
                    format!(
                        "{} was launched (pid {pid}) but did not show up as a running app.",
                        a.app
                    ),
                ));
            }
            self.clock.sleep(self.cfg.poll);
        };
        if let Some(why) = self.app_refusal(&app) {
            return Err(self.refused(why, Some(app_audit(&app))));
        }
        let mut wins: Vec<Win<B::El>> = Vec::new();
        loop {
            let el = self.clock.now().saturating_duration_since(start);
            match self.windows_of(&app) {
                Ok(w) if !w.is_empty() => {
                    wins = w;
                    break;
                }
                Ok(_) => {}
                Err(e) if e.code == ErrorCode::AxTimeout || e.code == ErrorCode::StaleRef => {}
                Err(e) => return Err(Fail::from(e).with_target(Some(app_audit(&app)))),
            }
            if ctx.cancel.is_cancelled() || el >= self.cfg.open_wait {
                break;
            }
            if el >= next_progress {
                ctx.progress.progress(
                    el.as_secs_f64(),
                    Some(self.cfg.open_wait.as_secs_f64()),
                    Some("waiting for the first window"),
                );
                next_progress += Duration::from_secs(1);
            }
            self.clock.sleep(self.cfg.poll);
        }
        // An app that came to the front by itself while opening gets focus
        // given back (DESIGN 8.1); the result then does not say background.
        let back = self.give_back_if_activated(&app, front);
        let mut out = vec![match &back {
            Some(_) => format!("Opened {}.", app.label()),
            None => format!("Opened {} in the background.", app.label()),
        }];
        let cg = self.platform.windows();
        let mut audit_t = app_audit(&app);
        if wins.is_empty() {
            out.push(format!(
                "No window appeared within {}; call {TOOL_PREFIX}context later, or {TOOL_PREFIX}menu with \"File > New\".",
                fm_proto::results::seconds(self.cfg.open_wait)
            ));
        } else {
            out.push("Windows:".into());
            for w in &wins {
                out.push(self.context_window_line(&app, w, &cg));
            }
            let first = wins.iter().find(|w| w.focused).unwrap_or(&wins[0]).clone();
            let t = Target {
                app: app.clone(),
                win: first,
            };
            audit_t = t.audit();
            self.remember(ctx, &t);
        }
        let after = self.platform.frontmost_pid();
        if let Some(b) = &back {
            out.push(b.note());
        } else if after != front {
            out.push(format!(
                "Note: the frontmost app changed to {} while opening.",
                after
                    .and_then(|p| self.app_by_pid(p))
                    .map(|x| x.name)
                    .unwrap_or_else(|| "no app".into())
            ));
        }
        Ok(Done {
            text: out.join("\n"),
            audit: AuditFacts {
                target: Some(audit_t),
                route: Some("open-app".into()),
                activation: back.map(|b| b.audit),
                ..AuditFacts::default()
            },
        })
    }
}

#[cfg(test)]
mod refused_list_tests {
    use super::*;
    use fm_ax_api::{CgWindow, Rect};

    fn w(id: u32, b: (f64, f64, f64, f64), on: bool, order: u32) -> CgWindow {
        CgWindow {
            id,
            pid: 7,
            bounds: Rect::new(b.0, b.1, b.2, b.3),
            layer: 0,
            on_screen: on,
            order,
        }
    }

    #[test]
    fn a_refused_app_lists_real_windows_on_screen_first_and_no_menu_strips() {
        // Keychain Access on macOS 27.2: four menu-bar strips, one window
        // off screen, one on screen.
        let cg = vec![
            w(6200, (0.0, 0.0, 1728.0, 33.0), false, 1),
            w(6199, (0.0, 0.0, 1728.0, 33.0), false, 2),
            w(6175, (733.0, 202.0, 262.0, 348.0), false, 3),
            w(6176, (658.0, 127.0, 412.0, 498.0), true, 4),
        ];
        let lines = refused_window_lines(&cg, 7);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].starts_with("  w6176 (refused, not read) Only"),
            "{lines:?}"
        );
        assert!(
            lines[1].starts_with("  w6175 (refused, not read) off-screen"),
            "{lines:?}"
        );
    }
}
