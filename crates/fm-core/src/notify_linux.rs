//! "Needs attention" on Linux (LINUX-VIABILITY 4.2): a desktop notification
//! through `org.freedesktop.Notifications` instead of a menu bar icon (no
//! tray on GNOME, DECISIONS 26).
//!
//! fm-core links no D-Bus crate (zbus stays in fm-atspi-live and fm-linux),
//! so the call goes through `gdbus` from GLib, which every GNOME session
//! has. The arguments are passed as an argument vector (no shell) in GVariant
//! text form, quoted here. Each notification replaces Familiar's previous
//! one, so a flapping state never stacks up in the shell's list.
//!
//! The argument building and reply parsing are pure and tested on every
//! system (fm-linux compiles this file into its tests on the Mac).

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

/// The program that makes the call.
pub const GDBUS: &str = "gdbus";

/// How long `gdbus` waits for the notification server, in seconds.
pub const TIMEOUT_S: u32 = 5;

/// `s` as a GVariant text string: single quotes, with backslash, quote and
/// line breaks escaped and other control characters turned into spaces.
pub fn gvariant_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// Notification bodies may be read as markup by the server (GNOME Shell
/// does): `&`, `<` and `>` are escaped so text shows as written.
pub fn escape_markup(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The `gdbus` arguments for one `Notify` call (after the program name).
pub fn notify_args(app_name: &str, replaces_id: u32, summary: &str, body: &str) -> Vec<String> {
    let mut v: Vec<String> = [
        "call",
        "--session",
        "--dest",
        "org.freedesktop.Notifications",
        "--object-path",
        "/org/freedesktop/Notifications",
        "--method",
        "org.freedesktop.Notifications.Notify",
        "--timeout",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    v.push(TIMEOUT_S.to_string());
    v.push(gvariant_string(app_name));
    v.push(format!("uint32 {replaces_id}"));
    // app_icon: a themed icon every GNOME install has.
    v.push(gvariant_string("dialog-information"));
    v.push(gvariant_string(summary));
    v.push(gvariant_string(&escape_markup(body)));
    v.push("@as []".to_string());
    v.push("@a{sv} {'urgency': <byte 1>}".to_string());
    v.push("int32 -1".to_string());
    v
}

/// The id in `gdbus`'s reply, `(uint32 7,)`.
pub fn parse_reply(out: &str) -> Option<u32> {
    let t = out.trim().strip_prefix('(')?.strip_suffix(')')?;
    let t = t.trim_end_matches(',').trim();
    t.strip_prefix("uint32 ").unwrap_or(t).trim().parse().ok()
}

/// The id of Familiar's last notification, replaced by the next one.
static LAST_ID: AtomicU32 = AtomicU32::new(0);

/// Shows one notification as "Familiar for Linux"; returns whether the
/// notification server took it. Blocks up to [`TIMEOUT_S`] seconds, so
/// callers on a busy thread run it on a thread of its own.
pub fn notify(summary: &str, body: &str) -> bool {
    notify_as(fm_proto::os::Os::Linux.product(), summary, body)
}

/// [`notify`] with another app name (the dev variant's).
pub fn notify_as(app_name: &str, summary: &str, body: &str) -> bool {
    let args = notify_args(app_name, LAST_ID.load(Ordering::Relaxed), summary, body);
    let out = Command::new(GDBUS)
        .args(&args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => {
            if let Some(id) = parse_reply(&String::from_utf8_lossy(&o.stdout)) {
                LAST_ID.store(id, Ordering::Relaxed);
            }
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_are_quoted_for_gvariant() {
        assert_eq!(gvariant_string("plain"), "'plain'");
        assert_eq!(gvariant_string("it's"), "'it\\'s'");
        assert_eq!(gvariant_string("a\\b"), "'a\\\\b'");
        assert_eq!(gvariant_string("one\ntwo"), "'one\\ntwo'");
        assert_eq!(gvariant_string("bell\u{7}"), "'bell '");
        // Nothing a shell would read: there is no shell.
        assert_eq!(gvariant_string("$(rm -rf ~)"), "'$(rm -rf ~)'");
    }

    #[test]
    fn the_call_names_the_server_and_replaces_the_last_one() {
        let a = notify_args(
            "Familiar for Linux",
            7,
            "Agents paused",
            "Resume: kill -USR1 <pid> & wait",
        );
        assert_eq!(a[0], "call");
        assert!(a.contains(&"org.freedesktop.Notifications.Notify".to_string()));
        let tail = &a[a.len() - 8..];
        assert_eq!(tail[0], "'Familiar for Linux'");
        assert_eq!(tail[1], "uint32 7");
        assert_eq!(tail[3], "'Agents paused'");
        assert_eq!(tail[4], "'Resume: kill -USR1 &lt;pid&gt; &amp; wait'");
        assert_eq!(tail[5], "@as []");
        assert_eq!(tail[7], "int32 -1");
    }

    #[test]
    fn the_reply_gives_the_id() {
        assert_eq!(parse_reply("(uint32 12,)\n"), Some(12));
        assert_eq!(parse_reply("(12,)"), Some(12));
        assert_eq!(parse_reply("nonsense"), None);
        assert_eq!(parse_reply("()"), None);
    }
}
