//! The take-over indicator (DESIGN 8.2, 13): a small always-on-top pill
//! under the menu bar naming the agent and the stop key, and a thin orange
//! border around the display the agent works on. Both are borderless,
//! non-activating panels that ignore the mouse (clicks go through), join
//! every Space and full-screen apps, and are excluded from screen captures
//! (`NSWindowSharingType::None`). Familiar's own windows are refused to
//! agents anyway (the fixed refused entry).

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSBox, NSBoxType, NSColor, NSPanel, NSScreen, NSTextField, NSTitlePosition,
    NSView, NSWindowCollectionBehavior, NSWindowSharingType, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSString;

use fm_proto::handler::TakeoverShown;

/// `NSStatusWindowLevel`: above normal and floating windows.
const STATUS_LEVEL: isize = 25;

/// The border's width in points.
const BORDER: f64 = 4.0;

/// The pill's text.
pub fn pill_text(shown: &TakeoverShown) -> String {
    format!(
        "{} is using your mouse and keyboard in {}. Control-Option-Command-. stops it.",
        shown.client, shown.app
    )
}

/// The shown indicator.
pub struct TakeoverOverlay {
    pill: Retained<NSPanel>,
    border: Retained<NSPanel>,
}

/// Global top-left `[x, y, w, h]` to an AppKit frame (bottom-left origin
/// on the primary screen of height `primary_h`).
pub fn to_cocoa(r: [f64; 4], primary_h: f64) -> CGRect {
    CGRect::new(
        CGPoint::new(r[0], primary_h - (r[1] + r[3])),
        CGSize::new(r[2], r[3]),
    )
}

fn panel(mtm: MainThreadMarker, frame: CGRect) -> Retained<NSPanel> {
    let p = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        frame,
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    // SAFETY: we keep our own reference.
    unsafe { p.setReleasedWhenClosed(false) };
    p.setIgnoresMouseEvents(true);
    p.setOpaque(false);
    p.setHasShadow(false);
    // setFloatingPanel(true) sets the level to NSFloatingWindowLevel (3),
    // so the status level is set after it. At level 3 the pill and border
    // counted as app windows over a take-over's point (refused_app).
    p.setFloatingPanel(true);
    p.setLevel(STATUS_LEVEL);
    p.setHidesOnDeactivate(false);
    p.setSharingType(NSWindowSharingType::None);
    p.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    p.setBackgroundColor(Some(&NSColor::clearColor()));
    p
}

impl TakeoverOverlay {
    /// Shows the pill and the border for `shown`, without activating the app.
    pub fn show(mtm: MainThreadMarker, shown: &TakeoverShown) -> TakeoverOverlay {
        let screens = NSScreen::screens(mtm);
        let primary_h = screens
            .firstObject()
            .map(|s| s.frame().size.height)
            .unwrap_or(900.0);
        let display = match shown.display {
            Some(d) => to_cocoa(d, primary_h),
            None => NSScreen::mainScreen(mtm)
                .map(|s| s.frame())
                .unwrap_or(CGRect::new(
                    CGPoint::new(0.0, 0.0),
                    CGSize::new(1440.0, 900.0),
                )),
        };

        // The border: an orange frame around the whole display.
        let border = panel(mtm, display);
        let local = CGRect::new(CGPoint::new(0.0, 0.0), display.size);
        let frame_box = NSBox::initWithFrame(NSBox::alloc(mtm), local);
        frame_box.setBoxType(NSBoxType::Custom);
        frame_box.setTitlePosition(NSTitlePosition::NoTitle);
        frame_box.setBorderWidth(BORDER);
        frame_box.setBorderColor(&NSColor::systemOrangeColor());
        frame_box.setFillColor(&NSColor::clearColor());
        border.setContentView(Some(&frame_box));
        border.orderFrontRegardless();

        // The pill: top centre of the display, under the menu bar.
        let text = pill_text(shown);
        let w = (text.chars().count() as f64 * 6.6 + 32.0).clamp(280.0, display.size.width - 40.0);
        let h = 30.0;
        let x = display.origin.x + (display.size.width - w) / 2.0;
        let y = display.origin.y + display.size.height - 24.0 - 12.0 - h;
        let pill = panel(mtm, CGRect::new(CGPoint::new(x, y), CGSize::new(w, h)));
        let content = NSView::initWithFrame(
            NSView::alloc(mtm),
            CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w, h)),
        );
        let back = NSBox::initWithFrame(
            NSBox::alloc(mtm),
            CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w, h)),
        );
        back.setBoxType(NSBoxType::Custom);
        back.setTitlePosition(NSTitlePosition::NoTitle);
        back.setCornerRadius(h / 2.0);
        back.setBorderWidth(0.0);
        back.setFillColor(&NSColor::systemOrangeColor());
        content.addSubview(&back);
        let label = NSTextField::labelWithString(&NSString::from_str(&text), mtm);
        label.setTextColor(Some(&NSColor::whiteColor()));
        label.setFrame(CGRect::new(
            CGPoint::new(14.0, 7.0),
            CGSize::new(w - 28.0, h - 12.0),
        ));
        content.addSubview(&label);
        pill.setContentView(Some(&content));
        super::unhide_for_window(mtm);
        pill.orderFrontRegardless();
        TakeoverOverlay { pill, border }
    }

    pub fn close(&self) {
        self.pill.orderOut(None);
        self.border.orderOut(None);
        self.pill.close();
        self.border.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_proto::ids::SessionId;

    #[test]
    fn the_pill_names_the_agent_the_app_and_the_stop_key() {
        let s = TakeoverShown {
            session: SessionId::new("s1").unwrap(),
            client: "Claude Code in ~/git/foo".into(),
            app: "TextEdit".into(),
            display: None,
        };
        assert_eq!(
            pill_text(&s),
            "Claude Code in ~/git/foo is using your mouse and keyboard in TextEdit. Control-Option-Command-. stops it."
        );
    }

    #[test]
    fn top_left_frames_turn_into_bottom_left_ones() {
        let r = to_cocoa([0.0, 0.0, 1512.0, 982.0], 982.0);
        assert_eq!((r.origin.x, r.origin.y), (0.0, 0.0));
        // A display above the primary one, 1080 high.
        let r = to_cocoa([0.0, -1080.0, 1920.0, 1080.0], 982.0);
        assert_eq!(r.origin.y, 982.0);
    }
}
