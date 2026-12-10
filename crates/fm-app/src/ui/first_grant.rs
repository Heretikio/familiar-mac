//! The first start from setup on the main thread ([`crate::first_grant`]):
//! the onboarding window opens and macOS is asked for Accessibility once,
//! with the Accessibility list opened, as the Grant button does.

use super::MainCtl;
use crate::first_grant::FirstLaunch;
use crate::onboarding::Effect;

impl MainCtl {
    /// Called once, from startup, with the token `take` in [`crate::first_grant`] gave.
    pub fn first_launch_prompt(&self, token: FirstLaunch) {
        let nonce = token.nonce().to_string();
        self.show_onboarding();
        match self.logic.first_launch(token) {
            Effect::Prompted(g) => self.state.log.log(&format!(
                "first launch: {g:?} prompt shown and pane opened (marker {nonce})"
            )),
            other => self
                .state
                .log
                .log(&format!("first launch: unexpected {other:?}")),
        }
        self.push_onboarding_state();
    }
}
