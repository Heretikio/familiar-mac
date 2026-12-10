//! `fm-ax-probe`: what fm-livetest needs to know about the desktop, without
//! any permission and without AX: the frontmost app, the cursor position, and
//! the window list (ids, owners and bounds; never titles). One JSON value per
//! call on stdout.
//!
//!   fm-ax-probe front
//!   fm-ax-probe cursor
//!   fm-ax-probe idle      seconds since the last HID input (no permission)
//!   fm-ax-probe held      mouse buttons and modifier keys down now, as the
//!                         session sees them (no permission)
//!   fm-ax-probe windows [--pid <pid>] [--on-screen]
//!   fm-ax-probe apps

use std::process::ExitCode;

#[cfg(target_os = "macos")]
use fm_ax_api::Platform;
#[cfg(target_os = "macos")]
use fm_ax_live::{LivePlatform, cg_windows, cursor_location};

#[cfg(target_os = "macos")]
const USAGE: &str =
    "usage: fm-ax-probe front | cursor | idle | held | windows [--pid <pid>] [--on-screen] | apps";

/// The mouse buttons (0 left, 1 right, 2 middle, then others) and modifier
/// keys down now in the combined session state: real input and posted
/// events alike. Reading it posts nothing.
#[cfg(target_os = "macos")]
fn held() -> String {
    use objc2_core_graphics::{CGEventFlags, CGEventSource, CGEventSourceStateID, CGMouseButton};
    let state = CGEventSourceStateID::CombinedSessionState;
    let buttons: Vec<String> = (0..5u32)
        .filter(|b| CGEventSource::button_state(state, CGMouseButton(*b)))
        .map(|b| b.to_string())
        .collect();
    let flags = CGEventSource::flags_state(state);
    let modifiers: Vec<String> = [
        (CGEventFlags::MaskShift, "shift"),
        (CGEventFlags::MaskControl, "control"),
        (CGEventFlags::MaskAlternate, "option"),
        (CGEventFlags::MaskCommand, "command"),
        (CGEventFlags::MaskSecondaryFn, "fn"),
    ]
    .into_iter()
    .filter(|(m, _)| flags.contains(*m))
    .map(|(_, n)| quote(n))
    .collect();
    format!(
        "{{\"buttons\":[{}],\"modifiers\":[{}]}}",
        buttons.join(","),
        modifiers.join(",")
    )
}

#[cfg(target_os = "macos")]
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(target_os = "macos")]
fn opt(s: Option<&str>) -> String {
    s.map(quote).unwrap_or_else(|| "null".into())
}

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let p = LivePlatform::new();
    let out = match args.first().map(String::as_str) {
        Some("front") => {
            let pid = p.frontmost_pid();
            let app = pid.and_then(|pid| p.running_apps().into_iter().find(|a| a.pid == pid));
            match app {
                Some(a) => format!(
                    "{{\"pid\":{},\"bundle_id\":{},\"name\":{}}}",
                    a.pid,
                    opt(a.bundle_id.as_deref()),
                    quote(&a.name)
                ),
                None => "{\"pid\":null}".to_string(),
            }
        }
        Some("idle") => match p.since_user_input() {
            Some(d) => format!("{{\"seconds\":{}}}", d.as_secs_f64()),
            None => "{\"seconds\":null}".to_string(),
        },
        Some("held") => held(),
        Some("cursor") => match cursor_location() {
            Some((x, y)) => format!("{{\"x\":{x},\"y\":{y}}}"),
            None => "{\"x\":null,\"y\":null}".to_string(),
        },
        Some("windows") => {
            let mut pid = None;
            let mut on_screen = false;
            let mut it = args.iter().skip(1);
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--pid" => pid = it.next().and_then(|v| v.parse::<i32>().ok()),
                    "--on-screen" => on_screen = true,
                    _ => {
                        eprintln!("{USAGE}");
                        return ExitCode::from(2);
                    }
                }
            }
            let items: Vec<String> = cg_windows(on_screen)
                .into_iter()
                .filter(|w| pid.is_none_or(|p| w.pid == p))
                .map(|w| {
                    format!(
                        "{{\"id\":{},\"pid\":{},\"bounds\":[{},{},{},{}],\"layer\":{},\"on_screen\":{},\"order\":{}}}",
                        w.id, w.pid, w.bounds.x, w.bounds.y, w.bounds.w, w.bounds.h, w.layer, w.on_screen, w.order
                    )
                })
                .collect();
            format!("[{}]", items.join(","))
        }
        Some("apps") => {
            let items: Vec<String> = p
                .running_apps()
                .into_iter()
                .map(|a| {
                    format!(
                        "{{\"pid\":{},\"start_time\":{},\"bundle_id\":{},\"name\":{},\"frontmost\":{},\"hidden\":{}}}",
                        a.pid,
                        a.start_time,
                        opt(a.bundle_id.as_deref()),
                        quote(&a.name),
                        a.frontmost,
                        a.hidden
                    )
                })
                .collect();
            format!("[{}]", items.join(","))
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    println!("{out}");
    ExitCode::SUCCESS
}

#[cfg(not(target_os = "macos"))]
fn main() -> ExitCode {
    eprintln!("fm-ax-probe runs on macOS only");
    ExitCode::from(1)
}
