//! Approval prompts (M4, DESIGN 11.5): a non-activating floating panel
//! under the menu bar icon, one per open prompt, naming the client, the app
//! and what it wants. "Allow once" and "Allow for this app" are hardware-only
//! buttons (the same [`HardwareButton`] as the settings confirmation: the
//! button and its cell refuse the accessibility press, and the action
//! checks that the current event is a fresh mouse-up inside that button or
//! a key press in its panel, from the HID system). "Deny" is an ordinary
//! button: an agent denying its own request harms nothing.
//!
//! Worker threads reach the panel through [`MainAsker`], the
//! [`fm_core::approvals::AskUser`] the app installs at start.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBackingStoreType, NSButton, NSPanel, NSTextField, NSView, NSWindowCollectionBehavior,
    NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString};

use fm_core::approvals::AskUser;
use fm_proto::approval::{ApprovalAnswer, ApprovalRequest};

use super::confirm::HardwareButton;

/// What a prompt panel needs to be seen wherever the person is: it joins
/// every Space and shows over a full-screen app (the app never activates,
/// so macOS would not switch Spaces to show it).
pub(super) const PROMPT_SPACES: NSWindowCollectionBehavior = NSWindowCollectionBehavior(
    NSWindowCollectionBehavior::CanJoinAllSpaces.0
        | NSWindowCollectionBehavior::FullScreenAuxiliary.0,
);

pub struct TargetIvars {
    id: u64,
}

define_class!(
    /// The buttons' target: carries the prompt id to the controller.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FMApprovalTarget"]
    #[ivars = TargetIvars]
    pub struct ApprovalTarget;

    unsafe impl NSObjectProtocol for ApprovalTarget {}

    impl ApprovalTarget {
        #[unsafe(method(allowOnce:))]
        fn allow_once(&self, sender: &NSButton) {
            let id = self.ivars().id;
            super::with_ctl(|c| c.on_prompt(id, ApprovalAnswer::AllowOnce, sender));
        }

        #[unsafe(method(allowApp:))]
        fn allow_app(&self, sender: &NSButton) {
            let id = self.ivars().id;
            super::with_ctl(|c| c.on_prompt(id, ApprovalAnswer::AllowApp, sender));
        }

        #[unsafe(method(deny:))]
        fn deny(&self, sender: &NSButton) {
            let id = self.ivars().id;
            super::with_ctl(|c| c.on_prompt(id, ApprovalAnswer::Deny, sender));
        }
    }
);

impl ApprovalTarget {
    fn new(mtm: MainThreadMarker, id: u64) -> Retained<ApprovalTarget> {
        let this = Self::alloc(mtm).set_ivars(TargetIvars { id });
        // SAFETY: NSObject's init.
        unsafe { msg_send![super(this), init] }
    }
}

/// The text of the panel's buttons (pure, for tests).
pub fn button_titles(req: &ApprovalRequest) -> Vec<&'static str> {
    use fm_proto::approval::AskSubject;
    let allow = match req.subject {
        AskSubject::Client { .. } => "Allow this program",
        AskSubject::Takeover { .. } => "Allow this take-over",
        AskSubject::Calls { .. } => "Allow once",
    };
    let mut v = vec!["Deny", allow];
    if req.offer_app {
        v.push("Allow for this app");
    }
    v
}

/// One open prompt.
pub struct ApprovalPanel {
    pub id: u64,
    pub panel: Retained<NSPanel>,
    /// The approving buttons, for the hardware check of a click.
    pub approving: Vec<Retained<HardwareButton>>,
    _target: Retained<ApprovalTarget>,
}

/// The prompt's width in points.
pub const PANEL_WIDTH: f64 = 480.0;

/// Where prompt number `n` (0 for the first one open) goes: its top left
/// under the menu bar icon whose window frame is `item`, kept inside
/// `visible` (the visible frame of the icon's screen) so the Allow
/// buttons on its right never run off the screen. Later prompts stack
/// down and to the left, 24 points apart, and stay inside too.
pub fn prompt_top_left(item: CGRect, visible: Option<CGRect>, n: usize) -> CGPoint {
    let step = 24.0 * n as f64;
    let mut x = item.origin.x - PANEL_WIDTH / 2.0 - step;
    let mut y = item.origin.y - 4.0 - step;
    if let Some(v) = visible {
        let max_x = v.origin.x + v.size.width - PANEL_WIDTH;
        x = x.min(max_x).max(v.origin.x);
        // The top edge stays under the menu bar and leaves room below.
        let top = v.origin.y + v.size.height;
        y = y.min(top).max(v.origin.y + 200.0);
    }
    CGPoint::new(x, y)
}

impl ApprovalPanel {
    /// Builds and shows the panel with its top left at `top_left` (screen
    /// coordinates), without activating the app.
    pub fn open(
        mtm: MainThreadMarker,
        id: u64,
        title: &str,
        req: &ApprovalRequest,
        top_left: Option<CGPoint>,
    ) -> ApprovalPanel {
        let text = format!(
            "{}\n\nOnly a click or a key press of yours can allow this. With no answer in 30 s the agent is told to wait; this prompt stays.",
            req.text()
        );
        let lines = text.lines().count().max(4) as f64;
        let w = PANEL_WIDTH;
        let h = (lines * 17.0 + 90.0).min(520.0);
        let rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w, h));
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            rect,
            NSWindowStyleMask::Titled | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        // SAFETY: we keep our own reference.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setTitle(&NSString::from_str(title));
        panel.setFloatingPanel(true);
        panel.setBecomesKeyOnlyIfNeeded(false);
        panel.setHidesOnDeactivate(false);
        panel.setCollectionBehavior(PROMPT_SPACES);
        let content = NSView::initWithFrame(NSView::alloc(mtm), rect);
        let label = NSTextField::wrappingLabelWithString(&NSString::from_str(&text), mtm);
        label.setFrame(CGRect::new(
            CGPoint::new(20.0, 60.0),
            CGSize::new(w - 40.0, h - 76.0),
        ));
        content.addSubview(&label);

        let target = ApprovalTarget::new(mtm, id);
        let t: &AnyObject = &target;
        let titles = button_titles(req);
        let mut x = w - 20.0;
        let mut approving = Vec::new();
        // Right to left: the approving buttons, then Deny.
        for title in titles.iter().rev() {
            let bw = 10.0 + 8.0 * title.len() as f64;
            x -= bw;
            let frame = CGRect::new(CGPoint::new(x, 16.0), CGSize::new(bw, 30.0));
            x -= 8.0;
            if *title == "Deny" {
                // SAFETY: a plain button with the target alive as long as the panel.
                let b = unsafe {
                    NSButton::buttonWithTitle_target_action(
                        &NSString::from_str(title),
                        Some(t),
                        Some(sel!(deny:)),
                        mtm,
                    )
                };
                b.setFrame(frame);
                // Escape denies.
                b.setKeyEquivalent(&NSString::from_str("\u{1b}"));
                content.addSubview(&b);
            } else {
                let action = if *title == "Allow for this app" {
                    sel!(allowApp:)
                } else {
                    sel!(allowOnce:)
                };
                let b = HardwareButton::with(mtm, frame, title, t, action);
                content.addSubview(&b);
                approving.push(b);
            }
        }
        panel.setContentView(Some(&content));
        match top_left {
            Some(p) => {
                panel.setFrameTopLeftPoint(p);
            }
            None => panel.center(),
        }
        super::unhide_for_window(mtm);
        panel.orderFrontRegardless();
        ApprovalPanel {
            id,
            panel,
            approving,
            _target: target,
        }
    }

    /// The approving button `sender` is, when it is one of this panel's.
    pub fn approving_button(&self, sender: &NSButton) -> Option<&HardwareButton> {
        self.approving
            .iter()
            .find(|b| {
                let mine: &NSButton = b;
                std::ptr::eq(mine, sender)
            })
            .map(|b| &**b)
    }

    pub fn close(&self) {
        self.panel.close();
    }
}

/// The [`AskUser`] of the live app: shows and closes panels on the main
/// queue.
pub struct MainAsker;

impl AskUser for MainAsker {
    fn show(&self, id: u64, req: &ApprovalRequest) {
        let req = req.clone();
        dispatch2::DispatchQueue::main().exec_async(move || {
            if MainThreadMarker::new().is_some() {
                super::with_ctl(|c| c.show_prompt(id, &req));
            }
        });
    }

    fn close(&self, id: u64) {
        dispatch2::DispatchQueue::main().exec_async(move || {
            if MainThreadMarker::new().is_some() {
                super::with_ctl(|c| c.close_prompt(id));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_proto::approval::AskSubject;

    #[test]
    fn a_prompt_under_an_icon_near_the_right_edge_stays_on_screen() {
        let screen = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(1512.0, 945.0));
        // An icon 100 pt from the right edge.
        let item = CGRect::new(CGPoint::new(1412.0, 945.0), CGSize::new(30.0, 24.0));
        for n in 0..5 {
            let p = prompt_top_left(item, Some(screen), n);
            assert!(p.x >= 0.0, "{n}: {p:?}");
            assert!(p.x + PANEL_WIDTH <= 1512.0, "{n}: {p:?}");
            assert!(p.y <= 945.0, "{n}: {p:?}");
        }
        // Stacked prompts do not land on top of each other.
        let a = prompt_top_left(item, Some(screen), 0);
        let b = prompt_top_left(item, Some(screen), 1);
        assert!(a.x != b.x || a.y != b.y);
        // An icon in the middle: centred under it, as before.
        let mid = CGRect::new(CGPoint::new(700.0, 945.0), CGSize::new(30.0, 24.0));
        let p = prompt_top_left(mid, Some(screen), 0);
        assert_eq!((p.x, p.y), (700.0 - 240.0, 941.0));
        // A second display to the left (negative x) is respected too.
        let left = CGRect::new(CGPoint::new(-1920.0, 0.0), CGSize::new(1920.0, 1080.0));
        let item = CGRect::new(CGPoint::new(-1900.0, 1080.0), CGSize::new(30.0, 24.0));
        let p = prompt_top_left(item, Some(left), 0);
        assert_eq!(p.x, -1920.0);
    }

    #[test]
    fn allow_for_this_app_only_when_offered() {
        let mut r = ApprovalRequest {
            client: "pi in ~".into(),
            subject: AskSubject::Calls { steps: vec![] },
            offer_app: true,
        };
        assert_eq!(
            button_titles(&r),
            ["Deny", "Allow once", "Allow for this app"]
        );
        r.offer_app = false;
        assert_eq!(button_titles(&r), ["Deny", "Allow once"]);
        r.subject = AskSubject::Client {
            program: "pi".into(),
        };
        assert_eq!(button_titles(&r), ["Deny", "Allow this program"]);
    }

    #[test]
    fn prompts_join_every_space_and_full_screen_apps() {
        assert!(PROMPT_SPACES.contains(NSWindowCollectionBehavior::CanJoinAllSpaces));
        assert!(PROMPT_SPACES.contains(NSWindowCollectionBehavior::FullScreenAuxiliary));
        assert!(!PROMPT_SPACES.contains(NSWindowCollectionBehavior::MoveToActiveSpace));
    }
}
