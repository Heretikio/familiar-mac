//! The fixture's JSONL log (DESIGN 15.2): one JSON object per line, appended
//! and flushed as each control receives something, so tests check effects
//! independently of AX.
//!
//! Line format, pinned by the tests here and read by fm-livetest:
//!
//! ```json
//! {"seq":3,"t_ms":812,"event":"value","control":"form.name","value":"Ada"}
//! ```
//!
//! - `seq` counts from 1, `t_ms` is milliseconds since the fixture started.
//! - `event` is one of [`EVENTS`]; `control` is the control's id, which is
//!   also its AXIdentifier; `value` is present when the event carries one.
//! - The first line is `ready` with the pid, the mode and the windows.
//! - Password fields log only their length (`{"len": n}`), never the text.
//! - M2: `window` lines for each window moved, resized, minimized,
//!   deminiaturized or closed (`{"change": "moved", "frame": [x, y, w, h]}`,
//!   whole points from the primary display's top-left); `key` lines for
//!   every keyDown the Key Log (`form.keys`) receives (`{"key_code": 4, "chars": "h",
//!   "modifiers": ["shift"]}`); `reload` lines for each reload of the
//!   recreating table (`{"reloads": 2, "rows": 6}`).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Every event the fixture writes.
pub const EVENTS: &[&str] = &[
    "ready",
    "action",
    "value",
    "select",
    "open",
    "close",
    "appear",
    "label",
    "slow_start",
    "slow_end",
    "ignored",
    "menu",
    "click",
    "web",
    "quit",
    "window",
    "key",
    "reload",
];

/// The changes a `window` line reports.
pub const WINDOW_CHANGES: &[&str] = &["moved", "resized", "minimized", "deminiaturized", "closed"];

/// The value of a `window` line. The frame is in whole points with a
/// top-left origin (the way AX and the eval checkers see windows).
pub fn window_value(change: &str, x: f64, y: f64, w: f64, h: f64) -> Value {
    debug_assert!(WINDOW_CHANGES.contains(&change), "unknown change {change}");
    let n = |v: f64| v.round() as i64;
    serde_json::json!({"change": change, "frame": [n(x), n(y), n(w), n(h)]})
}

/// An AppKit window frame (bottom-left origin) as a top-left origin, given
/// the primary display's height: `(x, y)` of the top-left corner.
pub fn top_left(screen_h: f64, x: f64, y_bottom: f64, h: f64) -> (f64, f64) {
    (x, screen_h - (y_bottom + h))
}

/// NSEventModifierFlags bits and the names a `key` line uses, in order.
pub const MODIFIERS: &[(u64, &str)] = &[
    (1 << 17, "shift"),
    (1 << 18, "control"),
    (1 << 19, "option"),
    (1 << 20, "command"),
    (1 << 16, "caps_lock"),
    (1 << 23, "function"),
];

pub fn modifier_names(flags: u64) -> Vec<&'static str> {
    MODIFIERS
        .iter()
        .filter(|(bit, _)| flags & bit != 0)
        .map(|(_, n)| *n)
        .collect()
}

/// The value of a `key` line.
pub fn key_value(key_code: u16, chars: &str, flags: u64) -> Value {
    serde_json::json!({"key_code": key_code, "chars": chars, "modifiers": modifier_names(flags)})
}

/// The value of a `reload` line.
pub fn reload_value(reloads: u64, rows: usize) -> Value {
    serde_json::json!({"reloads": reloads, "rows": rows})
}

/// One log line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub seq: u64,
    pub t_ms: u64,
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

/// Appends lines to the log file.
#[derive(Debug)]
pub struct Logger {
    path: PathBuf,
    file: Mutex<File>,
    seq: AtomicU64,
    start: Instant,
}

impl Logger {
    /// Opens `path` for appending, creating it and its folder.
    pub fn open(path: &Path) -> std::io::Result<Logger> {
        if let Some(dir) = path.parent()
            && !dir.as_os_str().is_empty()
        {
            std::fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Logger {
            path: path.to_path_buf(),
            file: Mutex::new(file),
            seq: AtomicU64::new(0),
            start: Instant::now(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes one line. Errors are reported on stderr and otherwise ignored:
    /// a test sees the missing line.
    pub fn log(&self, event: &str, control: Option<&str>, value: Option<Value>) -> Line {
        debug_assert!(EVENTS.contains(&event), "unknown event {event}");
        let line = Line {
            seq: self.seq.fetch_add(1, Ordering::SeqCst) + 1,
            t_ms: self.start.elapsed().as_millis() as u64,
            event: event.to_string(),
            control: control.map(String::from),
            value,
        };
        let mut text = serde_json::to_string(&line).expect("log lines serialize");
        text.push('\n');
        let mut f = self.file.lock().unwrap_or_else(|p| p.into_inner());
        if let Err(e) = f.write_all(text.as_bytes()).and_then(|_| f.flush()) {
            eprintln!(
                "familiar-fixture: cannot write {}: {e}",
                self.path.display()
            );
        }
        line
    }
}

/// Reads a log file back (lines that do not parse are skipped).
pub fn read(path: &Path) -> Vec<Line> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("fm-fixture-log-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("sub").join("log.jsonl")
    }

    #[test]
    fn lines_append_and_read_back() {
        let p = scratch("a");
        let l = Logger::open(&p).unwrap();
        l.log("ready", None, Some(json!({"pid": 7})));
        l.log("value", Some("form.name"), Some(json!("Ada")));
        l.log("action", Some("form.ok"), None);
        let lines = read(&p);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].seq, 1);
        assert_eq!(lines[1].control.as_deref(), Some("form.name"));
        assert_eq!(lines[1].value, Some(json!("Ada")));
        assert_eq!(lines[2].value, None);
        // A second logger on the same file appends.
        let l2 = Logger::open(&p).unwrap();
        l2.log("quit", None, None);
        assert_eq!(read(&p).len(), 4);
        let _ = std::fs::remove_dir_all(p.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn m2_window_lines() {
        assert_eq!(
            window_value("moved", 600.0, 99.6, 520.0, 640.4),
            json!({"change": "moved", "frame": [600, 100, 520, 640]})
        );
        for c in WINDOW_CHANGES {
            assert_eq!(window_value(c, 0.0, 0.0, 1.0, 1.0)["change"], json!(c));
        }
        // A 640-point window whose bottom edge is 200 points up a 900-point screen.
        assert_eq!(top_left(900.0, 40.0, 200.0, 640.0), (40.0, 60.0));
        let line = Line {
            seq: 9,
            t_ms: 10,
            event: "window".into(),
            control: Some("list".into()),
            value: Some(window_value("closed", 540.0, 60.0, 520.0, 640.0)),
        };
        assert_eq!(
            serde_json::to_string(&line).unwrap(),
            r#"{"seq":9,"t_ms":10,"event":"window","control":"list","value":{"change":"closed","frame":[540,60,520,640]}}"#
        );
    }

    #[test]
    fn m2_key_lines() {
        assert_eq!(
            key_value(4, "h", 0),
            json!({"key_code": 4, "chars": "h", "modifiers": []})
        );
        let shift_cmd = (1 << 17) | (1 << 20);
        assert_eq!(
            key_value(1, "S", shift_cmd)["modifiers"],
            json!(["shift", "command"])
        );
        assert_eq!(key_value(36, "\r", 0)["key_code"], 36);
        assert_eq!(
            modifier_names(u64::MAX),
            vec![
                "shift",
                "control",
                "option",
                "command",
                "caps_lock",
                "function"
            ]
        );
    }

    #[test]
    fn m2_reload_lines_and_events() {
        assert_eq!(reload_value(2, 6), json!({"reloads": 2, "rows": 6}));
        for e in ["window", "key", "reload"] {
            assert!(EVENTS.contains(&e), "{e}");
        }
    }

    #[test]
    fn the_line_format_is_stable() {
        let line = Line {
            seq: 3,
            t_ms: 812,
            event: "value".into(),
            control: Some("form.name".into()),
            value: Some(json!("Ada")),
        };
        assert_eq!(
            serde_json::to_string(&line).unwrap(),
            r#"{"seq":3,"t_ms":812,"event":"value","control":"form.name","value":"Ada"}"#
        );
        let bare: Line = serde_json::from_str(r#"{"seq":1,"t_ms":0,"event":"quit"}"#).unwrap();
        assert_eq!(bare.control, None);
    }
}
