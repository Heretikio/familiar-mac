//! Doctor's `bridge_path` check (DESIGN 14.4, M5): Familiar for Mac and the
//! Familiar browser extension's native host must use the same bridge
//! socket, or `familiar.<tool>` batch steps, the Familiar tabs note and
//! session pairing quietly find no browser.
//!
//! The host is started by the browser, which LaunchServices started, so it
//! computes `<confstr temp>/familiar-<uid>/bridge.sock` unless the `pipe`
//! field of `~/.config/familiar/config.json` names another address
//! (`fm_proto::bridge`). The app reports, through `familiar/status`, the
//! addresses it tries and which one answers. Doctor never connects to the
//! bridge itself: it only looks whether the host's socket file is there.

use fm_proto::bridge::BridgeEnv;
use serde_json::Value;

use crate::appstatus::AppStatus;
use crate::ctx::Ctx;
use crate::doctor::Check;

const NAME: &str = "bridge_path";

fn check(ok: bool, warn: bool, detail: String, hint: Option<String>) -> Check {
    Check {
        name: NAME.into(),
        ok,
        warn,
        detail,
        hint,
    }
}

/// The address the browser's native host uses, as this Mac's settings say.
pub fn host_env(ctx: &Ctx) -> BridgeEnv {
    BridgeEnv {
        home: ctx.env.home.clone(),
        // The host has neither our FAMILIAR_PIPE nor our TMPDIR.
        pipe: None,
        config_dir: None,
        tmpdir: None,
        user_temp: ctx.env.user_temp.clone(),
        // SAFETY: getuid has no preconditions and cannot fail.
        uid: unsafe { libc::getuid() },
    }
}

const PIPE_HINT: &str = "make both use one address: put \"pipe\": \"<path>\" in ~/.config/familiar/config.json (both read it), then restart the browser and Familiar for Mac";

/// The check, from the app's status (or why it could not be read).
pub fn bridge_check(ctx: &Ctx, status: &Result<AppStatus, String>) -> Check {
    let st = match status {
        Ok(s) => s,
        Err(_) => {
            return check(
                false,
                false,
                "not checked: the app is not answering".into(),
                Some("start Familiar for Mac, then run doctor again".into()),
            );
        }
    };
    let host = host_env(ctx).host_path();
    let host_path = host.path.to_string_lossy().into_owned();
    let listening = ctx.fs.exists(&host.path);
    let Some(b) = st.bridge.as_ref() else {
        return check(
            true,
            true,
            "the app does not report the browser bridge (it is older than this command)".into(),
            Some("run ./familiar-mac update so app and helper match".into()),
        );
    };
    let used = b.get("path").and_then(Value::as_str);
    let tried: Vec<&str> = b
        .get("candidates")
        .and_then(Value::as_array)
        .map(|c| {
            c.iter()
                .filter_map(|x| x.get("path").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let tmp = b
        .get("tmpdir")
        .and_then(Value::as_str)
        .map(|t| format!("; the app's TMPDIR is {t}"))
        .unwrap_or_default();
    match used {
        Some(p) if p == host_path => check(
            true,
            false,
            format!("the app and the browser's host both use {p}, and the host answers there"),
            None,
        ),
        Some(p) => check(
            false,
            false,
            format!(
                "the app reaches a bridge at {p}, but the browser's host uses {host_path}{tmp}"
            ),
            Some(PIPE_HINT.into()),
        ),
        None if tried.contains(&host_path.as_str()) && listening => check(
            false,
            false,
            format!(
                "the browser's host has a socket at {host_path}, but the app cannot connect to it"
            ),
            Some(
                "restart the browser (its native host may have hung), then run doctor again".into(),
            ),
        ),
        None if tried.contains(&host_path.as_str()) => check(
            true,
            false,
            format!(
                "both would use {host_path}; no browser with the Familiar extension is running now"
            ),
            None,
        ),
        None => check(
            false,
            false,
            format!(
                "the app looks for the bridge at {} but the browser's host would use {host_path}{tmp}",
                if tried.is_empty() {
                    "no address".to_string()
                } else {
                    tried.join(" and ")
                }
            ),
            Some(PIPE_HINT.into()),
        ),
    }
}
