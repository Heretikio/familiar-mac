//! The native confirmation for a held loosening settings edit (DESIGN 11.1,
//! 11.5): a non-activating panel whose buttons act only on hardware input.
//! The button and its cell (the element AX clients actually see and press)
//! refuse the accessibility press outright; the action (on the app
//! delegate) checks that the current event is a fresh one from the HID
//! system, aimed at this panel and, for a click, at the Apply button.

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Sel};
use objc2::{ClassType, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSActionCell, NSBackingStoreType, NSButton, NSButtonCell, NSCell, NSControl, NSPanel,
    NSResponder, NSTextField, NSView, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString};

define_class!(
    /// The cell of a [`HardwareButton`]: AppKit exposes the cell, not the
    /// button, to accessibility clients, so the refusal lives here too.
    #[unsafe(super(NSButtonCell, NSActionCell, NSCell, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FMHardwareOnlyButtonCell"]
    pub struct HardwareButtonCell;

    impl HardwareButtonCell {
        #[unsafe(method(accessibilityPerformPress))]
        fn accessibility_perform_press(&self) -> bool {
            super::log("confirm: an accessibility press on an approving button was refused");
            false
        }

        #[unsafe(method(accessibilityPerformAction:))]
        fn accessibility_perform_action(&self, _action: &NSString) {
            super::log("confirm: an accessibility action on an approving button was refused");
        }
    }
);

define_class!(
    /// An NSButton that ignores accessibility presses.
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FMHardwareOnlyButton"]
    pub struct HardwareButton;

    impl HardwareButton {
        #[unsafe(method(cellClass))]
        fn cell_class() -> &'static AnyClass {
            HardwareButtonCell::class()
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn accessibility_perform_press(&self) -> bool {
            super::log("confirm: an accessibility press on an approving button was refused");
            false
        }
    }
);

impl HardwareButton {
    pub(crate) fn with(
        mtm: MainThreadMarker,
        frame: CGRect,
        title: &str,
        target: &AnyObject,
        action: Sel,
    ) -> Retained<HardwareButton> {
        // SAFETY: NSButton's designated initializer.
        let b: Retained<HardwareButton> =
            unsafe { msg_send![HardwareButton::alloc(mtm), initWithFrame: frame] };
        b.setTitle(&NSString::from_str(title));
        // SAFETY: the target (the app delegate) lives for the app's life.
        unsafe {
            b.setTarget(Some(target));
            b.setAction(Some(action));
        }
        b
    }
}

/// The open confirmation panel.
pub struct ConfirmPanel {
    pub panel: Retained<NSPanel>,
    /// The approving button, for the hardware check of a click.
    pub apply: Retained<HardwareButton>,
    /// The held edit this panel shows (`Held::generation`): Apply confirms
    /// that edit only.
    pub generation: u64,
}

impl ConfirmPanel {
    /// Builds and shows the panel for `reasons`, without activating the app.
    pub fn open(
        mtm: MainThreadMarker,
        title: &str,
        reasons: &[String],
        generation: u64,
        target: &AnyObject,
        apply: Sel,
        keep: Sel,
    ) -> ConfirmPanel {
        let w = 460.0;
        let h = 220.0;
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
        panel.setCollectionBehavior(super::approval_panel::PROMPT_SPACES);
        let content = NSView::initWithFrame(NSView::alloc(mtm), rect);
        let mut text = String::from(
            "The settings file was changed on disk. These changes make Familiar for Mac less strict and wait for you:\n",
        );
        for r in reasons {
            text.push_str("\n  - ");
            text.push_str(r);
        }
        let label = NSTextField::wrappingLabelWithString(&NSString::from_str(&text), mtm);
        label.setFrame(CGRect::new(
            CGPoint::new(20.0, 64.0),
            CGSize::new(w - 40.0, h - 84.0),
        ));
        content.addSubview(&label);
        let keep_b = HardwareButton::with(
            mtm,
            CGRect::new(CGPoint::new(w - 340.0, 16.0), CGSize::new(170.0, 32.0)),
            "Keep current settings",
            target,
            keep,
        );
        let apply_b = HardwareButton::with(
            mtm,
            CGRect::new(CGPoint::new(w - 160.0, 16.0), CGSize::new(140.0, 32.0)),
            "Apply change",
            target,
            apply,
        );
        content.addSubview(&keep_b);
        content.addSubview(&apply_b);
        if !apply_b
            .cell()
            .is_some_and(|c| c.isKindOfClass(HardwareButtonCell::class()))
        {
            super::log("confirm: the Apply button has no hardware-only cell");
        }
        panel.setContentView(Some(&content));
        panel.center();
        super::unhide_for_window(mtm);
        panel.orderFrontRegardless();
        ConfirmPanel {
            panel,
            apply: apply_b,
            generation,
        }
    }

    pub fn close(&self) {
        self.panel.close();
    }
}
