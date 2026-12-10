//! `familiar/status`: what the running app reports about itself, for
//! `familiar-mac status`, doctor and the live tests. Grants come from the
//! app's own silent checks, never from the asking process.
//!
//! Shape (all fields always present; `grants` is null when launched wrongly):
//!
//! ```json
//! {"app": "Familiar for Mac (dev)", "version": "0.1.0", "commit": "e89b9bb",
//!  "variant": "dev", "bundle_id": "io.heretik.familiar-mac.dev", "pid": 812,
//!  "backend": "live", "launch_state": "ok",
//!  "responsibility": {"ok": true, "method": "responsibility", "pid": 812, "responsible_pid": 812},
//!  "relaunched": false,
//!  "grants": {"accessibility": true, "screen_recording": false},
//!  "paused": false, "stop_key_unavailable": false, "signer": "Apple Development: ...", "peer_check": "signed",
//!  "socket": "/var/folders/.../familiar-mac-dev/mac.sock",
//!  "sessions": [{"id": "s7f3a", "client": "Claude Code in ~/git/foo", "connected": true, "apps": ["TextEdit"]}],
//!  "settings": {"path": "...", "change_waiting": false},
//!  "audit_root": "...", "log": "...",
//!  "bridge": {"path": null, "source": null, "connected": false, "candidates": [...],
//!             "host_path": "...", "host_source": "user_temp", "tmpdir": "...", "user_temp": "...", "last_error": null}}
//! ```

use serde_json::{Value, json};

use crate::state::AppState;

/// How helpers are checked: by code signature (a signed Mac build), by the
/// installed file (the installed Linux daemon, which has no signature), or
/// by uid only (a dev build).
pub fn peer_check(signed: bool, installed_linux: bool) -> &'static str {
    if signed {
        "signed"
    } else if installed_linux {
        "installed"
    } else {
        "uid_only"
    }
}

pub fn status_json(st: &AppState) -> Value {
    let sessions: Vec<Value> = st
        .sessions
        .views()
        .into_iter()
        .map(|s| {
            json!({
                "id": s.id.as_str(),
                "client": s.client,
                "connected": s.connected,
                "apps": s.apps,
            })
        })
        .collect();
    json!({
        "app": st.variant.app_name(),
        "version": fm_proto::VERSION,
        "commit": fm_proto::GIT_COMMIT,
        "variant": st.variant.as_str(),
        "bundle_id": st.variant.bundle_id(),
        "pid": std::process::id(),
        "backend": st.backend.as_str(),
        "launch_state": if st.launch.launched_wrongly { "launched_wrongly" } else { "ok" },
        "responsibility": st.launch.responsibility,
        "relaunched": st.launch.relaunched,
        "grants": st.grants.grants(),
        "paused": st.is_paused(),
        "stop_key_unavailable": st.stop_key_unavailable.load(std::sync::atomic::Ordering::SeqCst),
        "signer": st.signer,
        "peer_check": peer_check(
            st.signer.is_some(),
            fm_proto::os::Os::CURRENT == fm_proto::os::Os::Linux && fm_sec::own_signing().is_some(),
        ),
        "socket": st.socket_path.to_string_lossy(),
        "sessions": sessions,
        "settings": {
            "path": st.settings.path().to_string_lossy(),
            "change_waiting": st.settings.held().is_some(),
        },
        "audit_root": st.audit.root().to_string_lossy(),
        "log": st.log.path().map(|p| p.to_string_lossy().into_owned()),
        // M5: the browser bridge as this app sees it (doctor compares it
        // with the address the browser's native host uses).
        "bridge": st.bridge.status(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_peer_check_word_follows_how_helpers_are_checked() {
        assert_eq!(peer_check(true, false), "signed");
        assert_eq!(peer_check(false, true), "installed");
        assert_eq!(peer_check(false, false), "uid_only");
    }
}
