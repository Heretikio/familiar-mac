//! Where a call will act, worked out before it runs (M4,
//! `EngineApi::approval_target`): an ask mode names the app in its prompt
//! before anything is read or done. Only cheap lookups: the session's refs
//! and screenshot frames, the window list, the running apps. No
//! accessibility call, so asking never touches the target first.
//!
//! The answer is the app the engine's own targeting would pick: the
//! session's last window counts only while that window is still in the
//! window list. A call the dispatcher approved for an app runs through
//! `EngineApi::run_approved`, which holds the default target to that app
//! ([`ApprovedPin`]), so a window that closed between the prompt and the
//! act never sends the call to an app nobody was asked about.

use std::cell::RefCell;

use fm_ax_api::{AxBackend, Clock, Platform};
use fm_proto::approval::{AimArgs, AimedElement, AskApp};
use fm_proto::handler::CallContext;
use fm_proto::ids::{ElementRef, ShotRef, WindowRef};
use fm_proto::policy::TargetIdentity;

use crate::Engine;
use crate::frames::FrameTarget;
use crate::refs::AppKey;
use crate::target::App;

thread_local! {
    /// The app key and name the running call was approved for.
    static APPROVED: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

/// Holds the default target to the approved app while a call runs on this
/// thread (the engine picks its target on the calling thread).
pub(crate) struct ApprovedPin(Option<(String, String)>);

impl ApprovedPin {
    pub(crate) fn set(approved: Option<&TargetIdentity>) -> ApprovedPin {
        let next = approved.map(|t| {
            let a = AskApp::of(t);
            (a.key, a.name)
        });
        ApprovedPin(APPROVED.with(|p| p.replace(next)))
    }
}

impl Drop for ApprovedPin {
    fn drop(&mut self) {
        let prev = self.0.take();
        APPROVED.with(|p| *p.borrow_mut() = prev);
    }
}

/// The approved app's key and name for the call running on this thread.
pub(crate) fn approved_key() -> Option<(String, String)> {
    APPROVED.with(|p| p.borrow().clone())
}

/// The key "Allow for this app" remembers for `app`.
pub(crate) fn key_of(app: &App) -> String {
    AskApp::of(&app.identity()).key
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    fn identity_of_key(&self, key: AppKey) -> Option<TargetIdentity> {
        self.app_by_pid(key.pid)
            .filter(|a| a.key == key)
            .map(|a| a.identity())
    }

    fn identity_of_window(&self, id: u32) -> Option<TargetIdentity> {
        let cg = self.platform.windows().into_iter().find(|c| c.id == id)?;
        self.app_by_pid(cg.pid).map(|a| a.identity())
    }

    /// The app `aim` points at, or `None` when it cannot be told without
    /// reading (a display, a coordinate on a display frame).
    pub(crate) fn aim_target(&self, ctx: &CallContext, aim: &AimArgs) -> Option<TargetIdentity> {
        if let Some(r) = &aim.element {
            let n = r.parse::<ElementRef>().ok()?.0;
            let key = self.with_session(&ctx.session, |s| s.refs.get(n).map(|r| r.app))?;
            return self.identity_of_key(key);
        }
        if let Some(w) = &aim.window {
            return self.identity_of_window(w.parse::<WindowRef>().ok()?.0);
        }
        if let Some(s) = &aim.screenshot_id {
            let n = s.parse::<ShotRef>().ok()?.0;
            let target = self.with_session(&ctx.session, |s| s.frames.get(n).map(|f| f.target))?;
            return match target {
                FrameTarget::Window { app, .. } => self.identity_of_key(app),
                FrameTarget::Display { .. } => None,
            };
        }
        if aim.display.is_some() {
            return None;
        }
        if let Some(a) = &aim.app {
            return self.resolve_app(a).ok().map(|a| a.identity());
        }
        // The default target: the session's last window while it is still
        // open, else the first on-screen window of an app that is not
        // refused. A last window never matched to a CG window id is taken
        // on trust: `run_approved` keeps the act in the app named here.
        let last = self.with_session(&ctx.session, |s| {
            s.last.as_ref().map(|(k, _)| (*k, s.last_cg))
        });
        if let Some((key, cg)) = last
            && cg.is_none_or(|id| {
                self.platform
                    .windows()
                    .iter()
                    .any(|w| w.id == id && w.pid == key.pid)
            })
            && let Some(t) = self.identity_of_key(key)
        {
            return Some(t);
        }
        let mut cgs: Vec<_> = self
            .platform
            .windows()
            .into_iter()
            .filter(|w| w.layer == 0 && w.on_screen)
            .collect();
        cgs.sort_by_key(|w| w.order);
        let pids = cgs
            .iter()
            .map(|w| w.pid)
            .chain(self.platform.frontmost_pid());
        for pid in pids {
            if let Some(app) = self.app_by_pid(pid)
                && self.app_refusal(&app).is_none()
            {
                return Some(app.identity());
            }
        }
        None
    }

    /// The element a ref names, from the session's refs (no AX call).
    pub(crate) fn aimed_element(&self, ctx: &CallContext, aim: &AimArgs) -> Option<AimedElement> {
        let n = aim.element.as_ref()?.parse::<ElementRef>().ok()?.0;
        self.with_session(&ctx.session, |s| {
            s.refs.get(n).map(|r| AimedElement {
                ax_role: r.fp.ax_role.clone(),
                subrole: r.fp.subrole.clone(),
                name: r.fp.name.clone(),
                label: r.fp.label(),
            })
        })
    }
}
