//! The one place a permission prompt can come from (DESIGN 3.2 rule 5, 19.8).
//!
//! The prompting call runs only when a person clicks "Grant..." in the
//! onboarding window, after the person check of [`crate::onboarding`]; agents
//! can never reach it. scripts/lint.sh allows the prompting symbols in this
//! file only. Tests use a double of [`Prompter`]; nothing in a test process
//! constructs [`LivePrompter`].

use fm_proto::ui::Grant;

/// The sensitive actions of the onboarding page.
pub trait Prompter: Send + Sync {
    /// Asks macOS to show the Accessibility prompt (which also adds the app
    /// to the list in System Settings, so nobody needs the + button).
    fn prompt_accessibility(&self);
    /// Asks macOS for Screen Recording (`CGRequestScreenCaptureAccess`),
    /// which adds the app to the Screen & System Audio Recording list and
    /// shows the system's prompt the first time.
    fn prompt_screen_recording(&self);
    /// Opens the System Settings pane for a grant, from a fixed allowlist.
    /// Returns whether the pane was opened.
    fn open_pane(&self, grant: Grant) -> bool;
}

/// The fixed allowlist of System Settings links the native side may open.
pub fn pane_url(grant: Grant) -> &'static str {
    match grant {
        Grant::Accessibility => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
        }
        Grant::ScreenRecording => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
        }
    }
}

/// The real prompter. Constructed only by the app's onboarding window.
pub struct LivePrompter;

impl Prompter for LivePrompter {
    fn prompt_accessibility(&self) {
        use objc2_application_services::{
            AXIsProcessTrustedWithOptions, kAXTrustedCheckOptionPrompt,
        };
        use objc2_core_foundation::{CFBoolean, CFDictionary, CFString, CFType};
        // SAFETY: an immutable static CFString from ApplicationServices.
        let key: &CFString = unsafe { kAXTrustedCheckOptionPrompt };
        let yes = CFBoolean::new(true);
        let opts = CFDictionary::<CFString, CFType>::from_slices(&[key], &[yes.as_ref()]);
        // SAFETY: a valid options dictionary; the call shows the system prompt
        // when the app is not trusted yet and returns the current state.
        let _ = unsafe { AXIsProcessTrustedWithOptions(Some(opts.as_opaque())) };
    }

    fn prompt_screen_recording(&self) {
        // Returns the current state; the grant itself applies to a new
        // instance, so the page offers Restart Familiar afterwards.
        let _ = objc2_core_graphics::CGRequestScreenCaptureAccess();
    }

    fn open_pane(&self, grant: Grant) -> bool {
        use objc2_app_kit::NSWorkspace;
        use objc2_foundation::{NSString, NSURL};
        let Some(url) = NSURL::URLWithString(&NSString::from_str(pane_url(grant))) else {
            return false;
        };
        NSWorkspace::sharedWorkspace().openURL(&url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_allowlist_is_fixed() {
        for g in [Grant::Accessibility, Grant::ScreenRecording] {
            assert!(
                pane_url(g).starts_with(
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_"
                )
            );
        }
        assert_ne!(
            pane_url(Grant::Accessibility),
            pane_url(Grant::ScreenRecording)
        );
    }
}
