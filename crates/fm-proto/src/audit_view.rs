//! Reading the audit back (DESIGN 12, M4): the sessions under the audit
//! root, their actions, filters by app, outcome and time, and the text the
//! Activity window and `familiar-mac audit` show. It lives here, not in
//! fm-core, because the helper does not link fm-core (DECISIONS provisional
//! "M3 and M4 build packages" item 8); the CLI reads the files directly,
//! with no running app.
//!
//! Typed text never appears in what this module renders. The audit keeps a
//! password field's input out entirely and text aimed at a field that was
//! never checked by length only; text that was kept is still shown here by
//! its length, and where it also appears in the agent's summary or the
//! change lines it is masked. A line whose typed text is only a marker
//! (password, unchecked, lengths-only setting) shows neither its summary
//! nor its change lines, since those could carry the text.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::audit::{ACTIONS_FILE, AuditRecord, Decision, Mode, SESSION_FILE, SessionMeta};
use crate::ids::SessionId;
use crate::results::VerdictCode;

/// Argument names that carry typed text; fm-core's redaction uses this list
/// too (`mac_wait_for` `value_is` may be aimed at a password field).
pub const TYPED_KEYS: &[&str] = &["value", "text", "value_is"];

/// What fm-core writes for a password field's input.
pub const PASSWORD_MARKER: &str = "(password field input not recorded)";

/// What a view shows in place of masked typed text.
pub const TYPED_MASK: &str = "(typed text)";

// ---------------------------------------------------------------------------
// Time

/// Parses the audit's `2026-12-07T21:14:03.412Z` (UTC, optional fraction).
pub fn parse_rfc3339_utc(s: &str) -> Option<SystemTime> {
    let b = s.as_bytes();
    if b.len() < 20 || !s.ends_with('Z') {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let t = s.get(r)?;
        t.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| t.parse().ok())?
    };
    if b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let frac = &s[19..s.len() - 1];
    let ms = if frac.is_empty() {
        0
    } else {
        let digits = frac.strip_prefix('.')?;
        if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let mut three: String = digits.chars().take(3).collect();
        while three.len() < 3 {
            three.push('0');
        }
        three.parse::<u64>().ok()?
    };
    let days = days_from_civil(y, mo as u32, d as u32);
    let secs = days * 86_400 + h * 3600 + mi * 60 + sec;
    if secs < 0 {
        return None;
    }
    Some(UNIX_EPOCH + Duration::from_secs(secs as u64) + Duration::from_millis(ms))
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// How times are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeStyle {
    /// The Mac's time zone (what people see).
    Local,
    /// UTC (tests, exports that must not depend on the machine).
    Utc,
}

/// Year, month, day, hour, minute, second of `t` in `style`.
// libc marks `time_t` deprecated on musl (its width changed in musl 1.2);
// it is the type localtime_r takes, and 64 bits on every target we build.
#[allow(deprecated)]
fn civil(t: SystemTime, style: TimeStyle) -> (i64, u32, u32, u32, u32, u32) {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    if style == TimeStyle::Local {
        let tt = secs as libc::time_t;
        // SAFETY: localtime_r writes into the struct we own; a null return
        // leaves it zeroed and we fall back to UTC below.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let ok = unsafe { !libc::localtime_r(&tt, &mut tm).is_null() };
        if ok {
            return (
                i64::from(tm.tm_year) + 1900,
                (tm.tm_mon + 1) as u32,
                tm.tm_mday as u32,
                tm.tm_hour as u32,
                tm.tm_min as u32,
                tm.tm_sec as u32,
            );
        }
    }
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    (
        y,
        m,
        d,
        (rem / 3600) as u32,
        ((rem % 3600) / 60) as u32,
        (rem % 60) as u32,
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `21:14:03` for an audit timestamp (the text itself when it does not parse).
pub fn clock(t: &str, style: TimeStyle) -> String {
    match parse_rfc3339_utc(t) {
        Some(st) => {
            let (_, _, _, h, mi, s) = civil(st, style);
            format!("{h:02}:{mi:02}:{s:02}")
        }
        None => t.to_string(),
    }
}

/// `2026-12-07 21:14` for an audit timestamp.
pub fn day_and_minute(t: &str, style: TimeStyle) -> String {
    match parse_rfc3339_utc(t) {
        Some(st) => {
            let (y, m, d, h, mi, _) = civil(st, style);
            format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02}")
        }
        None => t.to_string(),
    }
}

/// Parses `90s`, `30m`, `1h`, `2d`, `1w` (a bare number is minutes).
pub fn parse_since(s: &str) -> Option<Duration> {
    let s = s.trim();
    let (num, unit) = match s.find(|c: char| !c.is_ascii_digit()) {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, "m"),
    };
    let n: u64 = num.parse().ok()?;
    let mult = match unit {
        "s" => 1,
        "m" | "min" => 60,
        "h" => 3600,
        "d" => 86_400,
        "w" => 7 * 86_400,
        _ => return None,
    };
    n.checked_mul(mult).map(Duration::from_secs)
}

// ---------------------------------------------------------------------------
// Typed text

/// How a line's typed text was stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Typed {
    /// The line carries no typed text.
    None,
    /// The text was kept; views show its length and mask it elsewhere.
    Kept { chars: usize, texts: Vec<String> },
    /// Only its length was stored (field not checked, or the lengths-only setting).
    LengthOnly { chars: Option<usize> },
    /// A password field: nothing was stored.
    Password,
}

impl Typed {
    /// Whether summary and change lines must be hidden (the text is unknown).
    pub fn hides_context(&self) -> bool {
        matches!(self, Typed::LengthOnly { .. } | Typed::Password)
    }

    /// `typed 6 chars`, `typed 6 chars (field not checked)`, `password field (not recorded)`.
    pub fn label(&self) -> Option<String> {
        match self {
            Typed::None => None,
            Typed::Kept { chars, .. } => Some(format!("typed {}", chars_word(*chars))),
            Typed::LengthOnly { chars: Some(n) } => Some(format!(
                "typed {} (only the length was recorded)",
                chars_word(*n)
            )),
            Typed::LengthOnly { chars: None } => {
                Some("typed text (only the length was recorded)".into())
            }
            Typed::Password => Some("password field (input not recorded)".into()),
        }
    }
}

fn chars_word(n: usize) -> String {
    if n == 1 {
        "1 char".into()
    } else {
        format!("{n} chars")
    }
}

/// How one stored typed string reads back.
fn classify(s: &str) -> Typed {
    if s == PASSWORD_MARKER {
        return Typed::Password;
    }
    // "(6 chars)" from the lengths-only setting, "(6 chars; the target field
    // was not checked)" from a call that failed before its field was read.
    if let Some(inner) = s.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
        let (head, tail) = inner.split_once(' ').unwrap_or((inner, ""));
        if let Ok(n) = head.parse::<usize>()
            && (tail == "chars" || tail.starts_with("chars;"))
        {
            return Typed::LengthOnly { chars: Some(n) };
        }
    }
    // Kept text cut at 2,000 characters ends "...(cut, 2412 chars)".
    if let Some(start) = s.rfind("...(cut, ")
        && let Some(n) = s[start + 9..]
            .strip_suffix(" chars)")
            .and_then(|n| n.parse::<usize>().ok())
    {
        return Typed::Kept {
            chars: n,
            texts: vec![s[..start].to_string()],
        };
    }
    Typed::Kept {
        chars: s.chars().count(),
        texts: vec![s.to_string()],
    }
}

fn merge(a: Typed, b: Typed) -> Typed {
    use Typed::*;
    match (a, b) {
        (None, x) | (x, None) => x,
        (Password, _) | (_, Password) => Password,
        (LengthOnly { chars: x }, LengthOnly { chars: y }) => LengthOnly {
            chars: x.zip(y).map(|(x, y)| x + y),
        },
        (LengthOnly { chars }, Kept { chars: k, .. })
        | (Kept { chars: k, .. }, LengthOnly { chars }) => LengthOnly {
            chars: chars.map(|c| c + k),
        },
        (
            Kept {
                chars: x,
                texts: mut t,
            },
            Kept { chars: y, texts: u },
        ) => {
            t.extend(u);
            Kept {
                chars: x + y,
                texts: t,
            }
        }
    }
}

/// The typed text under `k`, when `k` is a typed-text key: a string as
/// stored, any other non-null value (`mac_set_value` takes numbers and
/// true/false too, and a number aimed at a text field is typed) in its JSON
/// form, as fm-core's lengths-only redaction counts it.
fn typed_string(k: &str, v: &Value) -> Option<String> {
    if !TYPED_KEYS.contains(&k) {
        return None;
    }
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// What typed text a line's arguments carry (any depth: batch steps too).
pub fn typed_of(args: &Value) -> Typed {
    match args {
        Value::Object(m) => m.iter().fold(Typed::None, |acc, (k, v)| {
            let t = match typed_string(k, v) {
                Some(s) => classify(&s),
                None => typed_of(v),
            };
            merge(acc, t)
        }),
        Value::Array(a) => a.iter().map(typed_of).fold(Typed::None, merge),
        _ => Typed::None,
    }
}

/// The arguments with every typed string replaced by its length.
pub fn safe_args(args: &Value) -> Value {
    match args {
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, v) in m {
                let v = match typed_string(k, v) {
                    Some(s) => Value::String(match classify(&s) {
                        Typed::Kept { chars, .. } => format!("({})", chars_word(chars)),
                        _ => s,
                    }),
                    None => safe_args(v),
                };
                out.insert(k.clone(), v);
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(safe_args).collect()),
        other => other.clone(),
    }
}

/// A kept typed text in every form a summary or change line may carry it:
/// as typed; with whitespace runs merged into one space (how the engine
/// quotes a value, `one_line`), with and without its quotes escaped; with
/// quotes, newlines and tabs escaped (`quoted_exact`); and JSON-escaped.
fn written_forms(t: &str) -> Vec<Vec<char>> {
    let mut merged = String::with_capacity(t.len());
    for c in t.chars() {
        if c.is_whitespace() {
            if !merged.is_empty() && !merged.ends_with(' ') {
                merged.push(' ');
            }
        } else {
            merged.push(c);
        }
    }
    let merged = merged.trim_end().to_string();
    let mut escaped = String::with_capacity(t.len());
    for c in t.chars() {
        match c {
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\t' => escaped.push_str("\\t"),
            '\r' => escaped.push_str("\\r"),
            c => escaped.push(c),
        }
    }
    let json = serde_json::to_string(t).unwrap_or_default();
    let json = json
        .strip_prefix('"')
        .and_then(|j| j.strip_suffix('"'))
        .unwrap_or("")
        .to_string();
    let mut out: Vec<Vec<char>> = Vec::new();
    for f in [
        t.to_string(),
        merged.replace('"', "\\\""),
        merged,
        escaped,
        json,
    ] {
        let f: Vec<char> = f.chars().collect();
        if !f.is_empty() && !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

/// How many leading characters of a long typed text identify it: a line
/// that holds them holds the text, maybe cut short (the engine quotes a
/// value at 80 characters, the audit cuts a summary at 2,000).
const MASK_HEAD: usize = 12;

/// Marks in `hide` where `form` (one written form of a typed text) appears
/// in `s`. A text of 3 characters or more is found anywhere, and from its
/// first [`MASK_HEAD`] characters on as far as the line still agrees with
/// it; a 1 or 2 character text only as a whole word (`Types 42 into`), so
/// that it does not mask every word it is part of.
fn mark_form(s: &[char], form: &[char], hide: &mut [bool]) {
    let n = form.len();
    if n == 0 || s.len() < n.min(MASK_HEAD) {
        return;
    }
    if n < 3 {
        for i in 0..=s.len().saturating_sub(n) {
            if s.len() < i + n || s[i..i + n] != *form {
                continue;
            }
            let before = i == 0 || !s[i - 1].is_alphanumeric();
            let after = i + n == s.len() || !s[i + n].is_alphanumeric();
            if before && after {
                hide[i..i + n].iter_mut().for_each(|h| *h = true);
            }
        }
        return;
    }
    let head = n.min(MASK_HEAD);
    let mut i = 0;
    while i + head <= s.len() {
        if s[i..i + head] == form[..head] {
            let mut k = head;
            while k < n && i + k < s.len() && s[i + k] == form[k] {
                k += 1;
            }
            hide[i..i + k].iter_mut().for_each(|h| *h = true);
            i += k;
        } else {
            i += 1;
        }
    }
}

/// `s` with every kept typed text masked as [`TYPED_MASK`], in any of its
/// written forms, whole or cut short.
fn mask(s: &str, typed: &Typed) -> String {
    let Typed::Kept { texts, .. } = typed else {
        return s.to_string();
    };
    let chars: Vec<char> = s.chars().collect();
    let mut hide = vec![false; chars.len()];
    for t in texts {
        for form in written_forms(t) {
            mark_form(&chars, &form, &mut hide);
        }
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if hide[i] {
            out.push_str(TYPED_MASK);
            while i < chars.len() && hide[i] {
                i += 1;
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// What the engine writes before a field's new value (`value now "..."`,
/// the value last on the line).
const VALUE_NOW: &str = "value now \"";

/// A change line of a line with kept typed text: a field's new value is
/// replaced outright (whatever its length, whitespace or cut), and the rest
/// is masked like the summary.
fn mask_change(c: &str, typed: &Typed) -> String {
    if !matches!(typed, Typed::Kept { .. }) {
        return c.to_string();
    }
    match c.find(VALUE_NOW) {
        Some(i) => format!("{}{VALUE_NOW}{TYPED_MASK}\"", mask(&c[..i], typed)),
        None => mask(c, typed),
    }
}

/// The record as views and exports may show it: typed text by length, the
/// summary and change lines masked or dropped.
pub fn safe_record(rec: &AuditRecord) -> AuditRecord {
    let typed = typed_of(&rec.args);
    let mut r = rec.clone();
    r.args = safe_args(&rec.args);
    if typed.hides_context() {
        r.summary = rec
            .summary
            .as_ref()
            .map(|_| "(not shown: typed text)".into());
        r.changes = if rec.changes.is_empty() {
            vec![]
        } else {
            vec![format!(
                "({} not shown: typed text)",
                plural(rec.changes.len(), "change")
            )]
        };
    } else {
        r.summary = rec.summary.as_deref().map(|s| mask(s, &typed));
        r.changes = rec.changes.iter().map(|c| mask_change(c, &typed)).collect();
    }
    r
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

// ---------------------------------------------------------------------------
// Outcomes and apps

/// What became of one call, for filters and labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Verified,
    NoChange,
    Unverifiable,
    /// Done, with no verdict (reads, lookups).
    Ok,
    /// A refused app or field (the always-refused list, Familiar's windows).
    Refused,
    /// Denied by the person, a setting, or a missing approval.
    Denied,
    /// Any other error.
    Error,
}

impl Outcome {
    pub const ALL: [Outcome; 7] = [
        Outcome::Verified,
        Outcome::NoChange,
        Outcome::Unverifiable,
        Outcome::Ok,
        Outcome::Refused,
        Outcome::Denied,
        Outcome::Error,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Verified => "verified",
            Outcome::NoChange => "no_change",
            Outcome::Unverifiable => "unverifiable",
            Outcome::Ok => "ok",
            Outcome::Refused => "refused",
            Outcome::Denied => "denied",
            Outcome::Error => "error",
        }
    }

    /// Accepts the names above, plus `no-change` and `errors`.
    pub fn parse(s: &str) -> Option<Outcome> {
        let s = s.trim().to_ascii_lowercase().replace('-', "_");
        let s = s.strip_suffix('s').filter(|_| s == "errors").unwrap_or(&s);
        Outcome::ALL.into_iter().find(|o| o.as_str() == s)
    }

    /// Whether the call was stopped by policy (refused or denied).
    pub fn is_refusal(self) -> bool {
        matches!(self, Outcome::Refused | Outcome::Denied)
    }
}

/// The outcome of a record.
pub fn outcome(rec: &AuditRecord) -> Outcome {
    let code = rec.result.strip_prefix("error:");
    match (rec.decision, code) {
        (Decision::Refused, _) | (_, Some("refused_app" | "refused_field")) => Outcome::Refused,
        (Decision::Denied, _) | (_, Some("denied" | "permission_required")) => Outcome::Denied,
        (_, Some(_)) => Outcome::Error,
        (_, None) => match rec.verdict {
            Some(VerdictCode::Verified) => Outcome::Verified,
            Some(VerdictCode::NoChange) => Outcome::NoChange,
            Some(VerdictCode::Unverifiable) => Outcome::Unverifiable,
            None => Outcome::Ok,
        },
    }
}

/// `verified`, `no change`, `refused (refused_app)`, `error (stale_ref)`.
pub fn outcome_label(rec: &AuditRecord) -> String {
    let o = outcome(rec);
    let base = match o {
        Outcome::NoChange => "no change",
        other => other.as_str(),
    };
    match rec.result.strip_prefix("error:") {
        Some(code) if code != base => format!("{base} ({code})"),
        _ => base.to_string(),
    }
}

/// The app a record touched, as people say it: the app brought forward,
/// else the last part of the bundle id, else what the agent named.
pub fn app_label(rec: &AuditRecord) -> Option<String> {
    if let Some(a) = &rec.activation
        && !a.app.is_empty()
    {
        return Some(a.app.clone());
    }
    let named = rec
        .args
        .get("app")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    if let Some(b) = rec.target.as_ref().and_then(|t| t.bundle_id.as_deref()) {
        let last = b.rsplit('.').next().unwrap_or(b);
        // "Keychain Access" for com.apple.keychainaccess, when the agent
        // named the app the same way; the bundle id otherwise decides.
        let squash = |s: &str| {
            s.chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect::<String>()
        };
        return Some(match named {
            Some(n) if squash(n) == squash(last) => n.to_string(),
            _ => last.to_string(),
        });
    }
    named.map(str::to_string)
}

/// Whether `needle` names the record's app (case-insensitive, by label,
/// bundle id or the name the agent used).
pub fn app_matches(rec: &AuditRecord, needle: &str) -> bool {
    let n = needle.trim().to_lowercase();
    if n.is_empty() {
        return true;
    }
    let mut names: Vec<String> = Vec::new();
    names.extend(app_label(rec));
    names.extend(rec.target.as_ref().and_then(|t| t.bundle_id.clone()));
    names.extend(
        rec.args
            .get("app")
            .and_then(Value::as_str)
            .map(String::from),
    );
    names.iter().any(|s| s.to_lowercase().contains(&n))
}

// ---------------------------------------------------------------------------
// Filters

/// Which records to show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Case-insensitive part of the app's name or bundle id.
    pub app: Option<String>,
    /// Any of these outcomes (empty: all).
    pub outcomes: Vec<Outcome>,
    /// Only records at or after this time (RFC 3339 UTC, compared as text).
    pub since: Option<String>,
}

impl Filter {
    /// Only records from the last `d` before `now`.
    pub fn since_ago(mut self, d: Duration, now: SystemTime) -> Filter {
        let t = now.checked_sub(d).unwrap_or(UNIX_EPOCH);
        self.since = Some(crate::audit::rfc3339_utc(t));
        self
    }

    pub fn is_empty(&self) -> bool {
        self.app.is_none() && self.outcomes.is_empty() && self.since.is_none()
    }

    pub fn matches(&self, rec: &AuditRecord) -> bool {
        if let Some(a) = &self.app
            && !app_matches(rec, a)
        {
            return false;
        }
        if !self.outcomes.is_empty() && !self.outcomes.contains(&outcome(rec)) {
            return false;
        }
        if let Some(s) = &self.since
            && rec.t.as_str() < s.as_str()
        {
            return false;
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Reading

/// One session's files, read.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionLog {
    pub id: String,
    pub dir: PathBuf,
    /// `mac-session.json`, when it is there and parses.
    pub meta: Option<SessionMeta>,
    pub records: Vec<AuditRecord>,
    /// Lines that did not parse (skipped).
    pub bad_lines: usize,
}

/// The session folders under `root` that hold Familiar for Mac files.
/// Folders of the browser product alone are skipped.
pub fn session_ids(root: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(root) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for e in entries.flatten() {
        let Some(name) = e.file_name().to_str().map(String::from) else {
            continue;
        };
        if SessionId::new(&name).is_none() || !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let p = e.path();
        if p.join(ACTIONS_FILE).is_file() || p.join(SESSION_FILE).is_file() {
            out.push(name);
        }
    }
    out.sort();
    Ok(out)
}

/// Parses the complete lines of an actions file.
pub fn parse_lines(text: &str) -> (Vec<AuditRecord>, usize) {
    let mut recs = Vec::new();
    let mut bad = 0;
    for l in text.lines() {
        if l.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<AuditRecord>(l) {
            Ok(r) => recs.push(r),
            Err(_) => bad += 1,
        }
    }
    (recs, bad)
}

/// Reads one session. `id` must be a valid session id (no path tricks).
pub fn read_session(root: &Path, id: &str) -> io::Result<SessionLog> {
    read_session_upto(root, id).map(|(l, _)| l)
}

/// The session and how many bytes of its actions file it was read from
/// (up to the last complete line).
fn read_session_upto(root: &Path, id: &str) -> io::Result<(SessionLog, u64)> {
    if SessionId::new(id).is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{id:?} is not a session id"),
        ));
    }
    let dir = root.join(id);
    let meta = fs::read_to_string(dir.join(SESSION_FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<SessionMeta>(&t).ok());
    let (records, bad_lines, upto) = match fs::read_to_string(dir.join(ACTIONS_FILE)) {
        Ok(t) => {
            let part = complete_part(&t);
            let (records, bad) = parse_lines(part);
            (records, bad, part.len() as u64)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (vec![], 0, 0),
        Err(e) => return Err(e),
    };
    if meta.is_none() && records.is_empty() && !dir.join(ACTIONS_FILE).is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("no session {id} under {}", root.display()),
        ));
    }
    Ok((
        SessionLog {
            id: id.to_string(),
            dir,
            meta,
            records,
            bad_lines,
        },
        upto,
    ))
}

/// The text up to and including its last newline (a line being written
/// is left for later).
fn complete_part(t: &str) -> &str {
    match t.rfind('\n') {
        Some(i) => &t[..=i],
        None => "",
    }
}

/// Every session, newest activity first.
pub fn read_all(root: &Path) -> io::Result<Vec<SessionLog>> {
    read_all_and_follow(root).map(|(logs, _)| logs)
}

/// [`read_all`], with a [`Follower`] that starts exactly where each file
/// was read up to: a line is either in the logs or returned by a later
/// [`Follower::poll`], never both and never neither (`audit follow`).
pub fn read_all_and_follow(root: &Path) -> io::Result<(Vec<SessionLog>, Follower)> {
    let mut logs = Vec::new();
    let mut fol = Follower::default();
    for id in session_ids(root)? {
        match read_session_upto(root, &id) {
            Ok((l, upto)) => {
                fol.offsets.insert(id, upto);
                logs.push(l);
            }
            Err(_) => {
                // Not shown now: follow it from its current end, like at_end.
                let path = root.join(&id).join(ACTIONS_FILE);
                let len = fs::metadata(&path).map_or(0, |m| m.len());
                fol.offsets.insert(id, complete_len(&path, len));
            }
        }
    }
    logs.sort_by(|a, b| {
        last_activity(b)
            .cmp(&last_activity(a))
            .then(a.id.cmp(&b.id))
    });
    Ok((logs, fol))
}

/// The latest timestamp of a session (RFC 3339 text).
pub fn last_activity(l: &SessionLog) -> String {
    let mut t = l.records.last().map(|r| r.t.clone()).unwrap_or_default();
    if let Some(m) = &l.meta {
        for s in [Some(&m.started), m.ended.as_ref()].into_iter().flatten() {
            if *s > t {
                t = s.clone();
            }
        }
    }
    t
}

// ---------------------------------------------------------------------------
// Summaries

/// One session in a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub client: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// RFC 3339 UTC.
    pub started: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<String>,
    pub last: String,
    pub approval_mode: String,
    /// Matching actions.
    pub actions: usize,
    /// Apps touched, most actions first.
    pub apps: Vec<String>,
    /// Counts per outcome (only outcomes that occur).
    pub outcomes: BTreeMap<Outcome, usize>,
    /// Actions done with the take-over lease.
    pub takeover: usize,
    /// Steps that brought an app forward.
    pub activations: usize,
    pub bad_lines: usize,
}

impl SessionSummary {
    pub fn refusals(&self) -> usize {
        self.count(Outcome::Refused) + self.count(Outcome::Denied)
    }

    pub fn count(&self, o: Outcome) -> usize {
        self.outcomes.get(&o).copied().unwrap_or(0)
    }
}

/// Summarizes the records of `l` that `f` matches.
pub fn summarize(l: &SessionLog, f: &Filter) -> SessionSummary {
    let mut apps: HashMap<String, (usize, usize)> = HashMap::new();
    let mut outcomes = BTreeMap::new();
    let (mut actions, mut takeover, mut activations) = (0, 0, 0);
    for (i, r) in l.records.iter().enumerate() {
        if !f.matches(r) {
            continue;
        }
        actions += 1;
        *outcomes.entry(outcome(r)).or_insert(0) += 1;
        if r.mode == Mode::Takeover {
            takeover += 1;
        }
        if r.activation.is_some() {
            activations += 1;
        }
        if let Some(a) = app_label(r) {
            let e = apps.entry(a).or_insert((0, i));
            e.0 += 1;
        }
    }
    let mut apps: Vec<(String, (usize, usize))> = apps.into_iter().collect();
    apps.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.1.1.cmp(&b.1.1)));
    let m = l.meta.as_ref();
    SessionSummary {
        id: l.id.clone(),
        client: m.map_or_else(|| "unknown client".into(), |m| m.client_name.clone()),
        cwd: m.and_then(|m| m.cwd.clone()),
        started: m.map_or_else(
            || l.records.first().map(|r| r.t.clone()).unwrap_or_default(),
            |m| m.started.clone(),
        ),
        ended: m.and_then(|m| m.ended.clone()),
        last: last_activity(l),
        approval_mode: m.map_or_else(|| "unknown".into(), |m| m.approval_mode.clone()),
        actions,
        apps: apps.into_iter().map(|(a, _)| a).collect(),
        outcomes,
        takeover,
        activations,
        bad_lines: l.bad_lines,
    }
}

/// Re-reads only the sessions whose files changed since the last call (the
/// Activity window refreshes once a second).
#[derive(Default)]
pub struct Index {
    cache: HashMap<String, (Stamp, SessionSummary)>,
}

/// A session's files as they stand (length and modification time of each):
/// when it is unchanged, so is what was read from them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    actions: Option<(u64, SystemTime)>,
    meta: Option<(u64, SystemTime)>,
}

impl Stamp {
    /// The stamp of session `id` under `root` now.
    pub fn of(root: &Path, id: &str) -> Stamp {
        let dir = root.join(id);
        Stamp {
            actions: stamp_of(&dir.join(ACTIONS_FILE)),
            meta: stamp_of(&dir.join(SESSION_FILE)),
        }
    }
}

fn stamp_of(p: &Path) -> Option<(u64, SystemTime)> {
    let m = fs::metadata(p).ok()?;
    Some((m.len(), m.modified().ok()?))
}

impl Index {
    /// Summaries of every session, newest activity first.
    pub fn refresh(&mut self, root: &Path) -> io::Result<Vec<SessionSummary>> {
        let ids = session_ids(root)?;
        self.cache.retain(|k, _| ids.contains(k));
        let mut out = Vec::new();
        for id in ids {
            let st = Stamp::of(root, &id);
            match self.cache.get(&id) {
                Some((s, sum)) if *s == st => out.push(sum.clone()),
                _ => {
                    let Ok(l) = read_session(root, &id) else {
                        continue;
                    };
                    let sum = summarize(&l, &Filter::default());
                    self.cache.insert(id, (st, sum.clone()));
                    out.push(sum);
                }
            }
        }
        out.sort_by(|a, b| b.last.cmp(&a.last).then(a.id.cmp(&b.id)));
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// Text

/// One line per session.
pub fn session_line(s: &SessionSummary, style: TimeStyle) -> String {
    let start = day_and_minute(&s.started, style);
    let span = match &s.ended {
        Some(e) => format!("{start} to {}", clock(e, style).get(..5).unwrap_or("")),
        None => format!("{start}, open"),
    };
    let mut line = format!(
        "{}  {span}  {}  {}",
        s.id,
        s.client,
        plural(s.actions, "action")
    );
    if !s.apps.is_empty() {
        line.push_str(&format!("  {}", s.apps.join(", ")));
    }
    let r = s.refusals();
    if r > 0 {
        line.push_str(&format!("  {}", plural(r, "refusal")));
    }
    let e = s.count(Outcome::Error);
    if e > 0 {
        line.push_str(&format!("  {}", plural(e, "error")));
    }
    line
}

/// The header of one session (`show`, Copy as text).
pub fn session_header(s: &SessionSummary, style: TimeStyle) -> Vec<String> {
    let mut out = vec![format!("Session {}: {}", s.id, s.client)];
    if let Some(c) = &s.cwd {
        out.push(format!("  folder: {c}"));
    }
    let ended = match &s.ended {
        Some(e) => format!("ended {}", day_and_minute(e, style)),
        None => "still open".into(),
    };
    out.push(format!(
        "  started {}, {ended}, approval {}",
        day_and_minute(&s.started, style),
        s.approval_mode
    ));
    let apps = if s.apps.is_empty() {
        "none".to_string()
    } else {
        s.apps.join(", ")
    };
    out.push(format!("  apps touched: {apps}"));
    let mut counts: Vec<String> = s
        .outcomes
        .iter()
        .map(|(o, n)| format!("{n} {}", o.as_str().replace('_', " ")))
        .collect();
    if s.takeover > 0 {
        counts.push(format!("{} with take-over", s.takeover));
    }
    if s.activations > 0 {
        counts.push(format!("{} brought an app forward", s.activations));
    }
    out.push(format!(
        "  {}{}",
        plural(s.actions, "action"),
        if counts.is_empty() {
            String::new()
        } else {
            format!(": {}", counts.join(", "))
        }
    ));
    if s.bad_lines > 0 {
        out.push(format!(
            "  {} could not be read and were skipped",
            plural(s.bad_lines, "line")
        ));
    }
    out
}

/// What the call was about: the agent's summary, else the element, else the route.
fn what(rec: &AuditRecord) -> Option<String> {
    if let Some(s) = rec.summary.as_deref().filter(|s| !s.is_empty()) {
        return Some(s.to_string());
    }
    if let Some(e) = rec.target.as_ref().and_then(|t| t.element.as_ref()) {
        return Some(if e.name.is_empty() {
            e.role.clone()
        } else {
            format!("{} \"{}\"", e.role, e.name)
        });
    }
    if let Some(path) = rec.args.get("path").and_then(Value::as_array) {
        let items: Vec<&str> = path.iter().filter_map(Value::as_str).collect();
        if !items.is_empty() && items.len() == path.len() {
            return Some(items.join(" > "));
        }
    }
    rec.target
        .as_ref()
        .and_then(|t| t.title.clone())
        .map(|t| format!("window \"{t}\""))
}

/// The pieces of one action as views show them (typed text already reduced).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionParts {
    pub time: String,
    pub seq: u64,
    pub app: String,
    pub tool: String,
    pub what: Option<String>,
    pub typed: Option<String>,
    pub outcome: Outcome,
    pub outcome_label: String,
    /// `asked: allowed once`, `take-over`, `activation brought forward`.
    pub flags: Vec<String>,
}

/// The pieces of one action. The record goes through [`safe_record`] first.
pub fn action_parts(rec: &AuditRecord, style: TimeStyle) -> ActionParts {
    let typed = typed_of(&rec.args);
    let r = safe_record(rec);
    let mut flags = Vec::new();
    match r.decision {
        Decision::AskedAllowedOnce => flags.push("asked: allowed once".to_string()),
        Decision::AskedAllowedApp => flags.push("asked: allowed for the app".to_string()),
        _ => {}
    }
    if r.mode == Mode::Takeover {
        flags.push("take-over".into());
    }
    if let Some(a) = &r.activation {
        flags.push(format!("activation {}", activation_word(a.outcome)));
    }
    ActionParts {
        time: clock(&r.t, style),
        seq: r.seq,
        app: app_label(&r).unwrap_or_else(|| "-".into()),
        tool: r.tool.clone(),
        what: what(&r),
        typed: typed.label(),
        outcome: outcome(&r),
        outcome_label: outcome_label(&r),
        flags,
    }
}

/// One line for one action.
pub fn action_line(rec: &AuditRecord, style: TimeStyle) -> String {
    let p = action_parts(rec, style);
    let mut parts = vec![p.time, format!("#{}", p.seq), p.app, p.tool];
    parts.extend(p.what);
    parts.extend(p.typed);
    let mut tail = vec![p.outcome_label];
    tail.extend(p.flags);
    parts.push(format!("-> {}", tail.join(", ")));
    parts.join("  ")
}

/// The indented detail lines of one action (without the action line).
pub fn action_extra(rec: &AuditRecord) -> Vec<String> {
    action_detail(rec, TimeStyle::Utc).split_off(1)
}

fn activation_word(o: crate::audit::ActivationOutcome) -> &'static str {
    use crate::audit::ActivationOutcome::*;
    match o {
        BroughtForward => "brought forward",
        UserActive => "skipped (you were active)",
        Off => "off",
        Refused => match crate::os::Os::CURRENT {
            crate::os::Os::Mac => "refused by macOS",
            crate::os::Os::Linux => "refused by the desktop",
        },
        Guarded => "guarded",
        SelfActivated => "app came forward by itself",
    }
}

/// The action line plus indented details (`show`).
pub fn action_detail(rec: &AuditRecord, style: TimeStyle) -> Vec<String> {
    let r = safe_record(rec);
    let mut out = vec![action_line(rec, style)];
    let args = serde_json::to_string(&r.args).unwrap_or_default();
    if args != "{}" && args != "null" {
        out.push(format!("    args: {}", cut_chars(&args, 300)));
    }
    if let Some(route) = &r.route {
        out.push(format!("    route: {route}, {} ms", r.ms));
    }
    if let Some(t) = &r.target {
        let mut s = format!("    target: pid {}", t.pid);
        if let Some(b) = &t.bundle_id {
            s.push_str(&format!(", {b}"));
        }
        if let Some(w) = &t.window {
            s.push_str(&format!(", window {w}"));
        }
        if let Some(ti) = &t.title {
            s.push_str(&format!(" \"{ti}\""));
        }
        out.push(s);
    }
    for c in &r.changes {
        out.push(format!("    change: {c}"));
    }
    if let Some(a) = &r.activation {
        let mut s = format!("    activation: {} {}", activation_word(a.outcome), a.app);
        if let Some(p) = &a.previous {
            s.push_str(&format!(
                ", {} {p}",
                if a.returned {
                    "focus returned to"
                } else {
                    "was in front:"
                }
            ));
        }
        out.push(s);
    }
    if let Some(sh) = &r.screenshot {
        out.push(format!(
            "    screenshot: {} bytes, sha256 {}",
            sh.bytes,
            sh.sha256.get(..12).unwrap_or(&sh.sha256)
        ));
    }
    out
}

fn cut_chars(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let k: String = s.chars().take(n).collect();
        format!("{k}...")
    }
}

/// A whole session as text: header and every matching action with details
/// ("Copy as text", `show`, `export --format text`).
pub fn session_text(l: &SessionLog, f: &Filter, style: TimeStyle) -> String {
    let s = summarize(l, f);
    let mut out = session_header(&s, style);
    if !f.is_empty() {
        out.push(format!("  (filtered: {})", filter_words(f)));
    }
    out.push(String::new());
    let mut any = false;
    for r in l.records.iter().filter(|r| f.matches(r)) {
        out.extend(action_detail(r, style));
        any = true;
    }
    if !any {
        out.push("  no actions".into());
    }
    let mut t = out.join("\n");
    t.push('\n');
    t
}

/// The filter in words.
pub fn filter_words(f: &Filter) -> String {
    let mut w = Vec::new();
    if let Some(a) = &f.app {
        w.push(format!("app {a}"));
    }
    if !f.outcomes.is_empty() {
        let o: Vec<&str> = f.outcomes.iter().map(|o| o.as_str()).collect();
        w.push(format!("outcome {}", o.join(" or ")));
    }
    if let Some(s) = &f.since {
        w.push(format!("since {s}"));
    }
    w.join(", ")
}

// ---------------------------------------------------------------------------
// Following

/// New complete lines appended to actions files since the last poll.
#[derive(Default)]
pub struct Follower {
    offsets: HashMap<String, u64>,
}

impl Follower {
    /// Starts at the current end of every file: only lines written after
    /// this call are returned by [`Follower::poll`].
    pub fn at_end(root: &Path) -> Follower {
        let mut f = Follower::default();
        for id in session_ids(root).unwrap_or_default() {
            let path = root.join(&id).join(ACTIONS_FILE);
            let len = fs::metadata(&path).map_or(0, |m| m.len());
            f.offsets.insert(id, complete_len(&path, len));
        }
        f
    }

    /// Records written since the last poll, oldest first; `only` limits it
    /// to one session. A file that shrank (pruned, rewritten) is read again
    /// from the start.
    pub fn poll(&mut self, root: &Path, only: Option<&str>) -> Vec<(String, AuditRecord)> {
        let mut out = Vec::new();
        for id in session_ids(root).unwrap_or_default() {
            if only.is_some_and(|o| o != id) {
                continue;
            }
            let path = root.join(&id).join(ACTIONS_FILE);
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            let from = self.offsets.get(&id).copied().unwrap_or(0);
            let from = if meta.len() < from { 0 } else { from };
            if meta.len() == from {
                self.offsets.insert(id, from);
                continue;
            }
            let Ok(mut f) = fs::File::open(&path) else {
                continue;
            };
            let mut buf = Vec::new();
            if f.seek(SeekFrom::Start(from)).is_err() || f.read_to_end(&mut buf).is_err() {
                continue;
            }
            let Some(last_nl) = buf.iter().rposition(|&b| b == b'\n') else {
                self.offsets.insert(id, from);
                continue;
            };
            let text = String::from_utf8_lossy(&buf[..=last_nl]);
            for r in parse_lines(&text).0 {
                out.push((id.clone(), r));
            }
            self.offsets.insert(id, from + last_nl as u64 + 1);
        }
        out.sort_by(|a, b| a.1.t.cmp(&b.1.t).then(a.1.seq.cmp(&b.1.seq)));
        out
    }
}

/// The length of a file up to its last newline, at most `len`.
fn complete_len(path: &Path, len: u64) -> u64 {
    match fs::read(path) {
        Ok(b) => {
            let b = &b[..(len as usize).min(b.len())];
            b.iter()
                .rposition(|&c| c == b'\n')
                .map_or(0, |i| i as u64 + 1)
        }
        Err(_) => 0,
    }
}

// ---------------------------------------------------------------------------
// Tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::{
        ActivationOutcome, AuditActivation, AuditElement, AuditTarget, rfc3339_utc,
    };
    use serde_json::json;

    pub(crate) fn scratch(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let base = std::env::var_os("FM_TEST_SCRATCH")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("fpa");
        let d = base.join(format!(
            "{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn rec(seq: u64, t: &str, tool: &str) -> AuditRecord {
        AuditRecord {
            t: t.into(),
            seq,
            tool: tool.into(),
            args: json!({}),
            target: None,
            route: None,
            decision: Decision::Auto,
            mode: Mode::Background,
            result: "ok".into(),
            verdict: None,
            changes: vec![],
            ms: 5,
            summary: None,
            activation: None,
            screenshot: None,
        }
    }

    fn textedit(mut r: AuditRecord) -> AuditRecord {
        r.target = Some(AuditTarget {
            bundle_id: Some("com.apple.TextEdit".into()),
            pid: 812,
            window: Some("w4821".into()),
            title: Some("Untitled 2".into()),
            element: Some(AuditElement {
                element_ref: "m10".into(),
                role: "text field".into(),
                name: "Save As:".into(),
            }),
        });
        r
    }

    #[test]
    fn timestamps_parse_back() {
        let t = UNIX_EPOCH + Duration::from_millis(1_796_678_043_412);
        assert_eq!(parse_rfc3339_utc(&rfc3339_utc(t)), Some(t));
        assert_eq!(
            parse_rfc3339_utc("2000-02-29T00:00:00Z"),
            Some(UNIX_EPOCH + Duration::from_secs(951_782_400))
        );
        for bad in [
            "",
            "2026-12-07",
            "2026-13-07T00:00:00Z",
            "2026-12-07T21:14:03.Z",
            "x026-12-07T21:14:03Z",
        ] {
            assert_eq!(parse_rfc3339_utc(bad), None, "{bad}");
        }
        assert_eq!(
            clock("2026-12-07T21:14:03.412Z", TimeStyle::Utc),
            "21:14:03"
        );
        assert_eq!(
            day_and_minute("2026-12-07T21:14:03.412Z", TimeStyle::Utc),
            "2026-12-07 21:14"
        );
        assert_eq!(clock("garbage", TimeStyle::Utc), "garbage");
        // Local time is a real clock reading of the same instant.
        assert_eq!(clock("2026-12-07T21:14:03.412Z", TimeStyle::Local).len(), 8);
    }

    #[test]
    fn since_durations() {
        assert_eq!(parse_since("90s"), Some(Duration::from_secs(90)));
        assert_eq!(parse_since("30m"), Some(Duration::from_secs(1800)));
        assert_eq!(parse_since("1h"), Some(Duration::from_secs(3600)));
        assert_eq!(parse_since("2d"), Some(Duration::from_secs(172_800)));
        assert_eq!(parse_since("1w"), Some(Duration::from_secs(604_800)));
        assert_eq!(parse_since("15"), Some(Duration::from_secs(900)));
        assert_eq!(parse_since("1y"), None);
        assert_eq!(parse_since("h"), None);
    }

    #[test]
    fn typed_text_is_never_rendered() {
        let mut r = textedit(rec(3, "2026-12-07T21:14:03.412Z", "mac_set_value"));
        r.args = json!({"ref": "m10", "value": "Letter to Ann"});
        r.summary = Some("Names the file Letter to Ann".into());
        r.changes = vec!["value now \"Letter to Ann\"".into()];
        r.verdict = Some(VerdictCode::Verified);
        let line = action_line(&r, TimeStyle::Utc);
        assert_eq!(
            line,
            "21:14:03  #3  TextEdit  mac_set_value  Names the file (typed text)  typed 13 chars  -> verified"
        );
        let detail = action_detail(&r, TimeStyle::Utc).join("\n");
        assert!(!detail.contains("Ann"), "{detail}");
        assert!(detail.contains("\"value\":\"(13 chars)\""), "{detail}");
        assert!(
            detail.contains("change: value now \"(typed text)\""),
            "{detail}"
        );
    }

    /// Everything a person can see of one action: the line, the details,
    /// and Copy as text (the session text).
    fn shown(r: &AuditRecord) -> String {
        let l = SessionLog {
            id: "s1".into(),
            dir: PathBuf::from("/x/s1"),
            meta: None,
            records: vec![r.clone()],
            bad_lines: 0,
        };
        format!(
            "{}\n{}\n{}\n{}",
            action_line(r, TimeStyle::Utc),
            action_detail(r, TimeStyle::Utc).join("\n"),
            session_text(&l, &Filter::default(), TimeStyle::Utc),
            serde_json::to_string(&safe_record(r)).unwrap()
        )
    }

    /// The engine's `value now` change for `v` (fm-engine's `quoted(v, 80)`).
    fn value_now(v: &str) -> String {
        let mut one = String::new();
        for c in v.chars() {
            if c.is_whitespace() {
                if !one.is_empty() && !one.ends_with(' ') {
                    one.push(' ');
                }
                continue;
            }
            if c == '"' {
                one.push('\\');
            }
            one.push(c);
        }
        let one = one.trim_end().to_string();
        let n = one.chars().count();
        let cut = if n <= 80 {
            one
        } else {
            let head: String = one.chars().take(80).collect();
            format!("{}...({n} chars)", head.trim_end())
        };
        format!("value now \"{cut}\"")
    }

    #[test]
    fn typed_text_in_any_written_form_is_masked() {
        let long: String = (0..12)
            .map(|i| format!("word{i:02} ab "))
            .collect::<String>()
            + "the end";
        let huge = "z".repeat(1900) + "q".repeat(700).as_str();
        let stored_huge = format!("{}...(cut, 2600 chars)", &huge[..2000]);
        for (typed, stored, summary, secrets) in [
            (
                "Dear Ann,\nmy SSN is 078-05-1120",
                "Dear Ann,\nmy SSN is 078-05-1120".to_string(),
                "Types \"Dear Ann, my SSN is 078-05-1120\" into the letter".to_string(),
                vec!["Ann", "078-05-1120"],
            ),
            (
                "Tab\there and \"quoted\"  twice",
                "Tab\there and \"quoted\"  twice".to_string(),
                "Types Tab\\there and \\\"quoted\\\"  twice".to_string(),
                vec!["quoted", "twice"],
            ),
            (
                long.as_str(),
                long.clone(),
                format!("Types {long}"),
                vec!["word00", "word07", "the end"],
            ),
            (
                huge.as_str(),
                stored_huge.clone(),
                format!("Types {}...(cut, 2606 chars)", &huge[..1994]),
                vec!["zzzzzzzzzzzz", "qqqqqqqqqqqq"],
            ),
        ] {
            let mut r = textedit(rec(4, "2026-12-07T21:14:03.412Z", "mac_type"));
            r.args = json!({"ref": "m10", "text": stored});
            r.summary = Some(summary.clone());
            r.changes = vec![
                format!("text area [m10] {}", value_now(typed)),
                format!("window title now {}", &value_now(typed)[10..]),
            ];
            let all = shown(&r);
            for secret in &secrets {
                assert!(!all.contains(secret), "{secret} shown:\n{all}");
            }
            assert!(
                all.contains("text area [m10] value now \"(typed text)\""),
                "{all}"
            );
            let summary = safe_record(&r).summary.unwrap();
            assert!(summary.starts_with("Types "), "{summary}");
            assert!(summary.contains(TYPED_MASK), "{summary}");
            assert!(
                safe_record(&r).changes[1].starts_with("window title now \"(typed text)"),
                "{all}"
            );
        }
    }

    #[test]
    fn short_typed_text_is_masked_as_a_word() {
        let mut r = textedit(rec(5, "2026-12-07T21:14:03.412Z", "mac_set_value"));
        r.args = json!({"ref": "m3", "value": "42"});
        r.summary = Some("Sets the count to 42 (was 142)".into());
        r.changes = vec!["value now \"42\"".into()];
        let s = safe_record(&r);
        assert_eq!(
            s.summary.as_deref(),
            Some("Sets the count to (typed text) (was 142)")
        );
        assert_eq!(s.changes, vec!["value now \"(typed text)\"".to_string()]);
        assert_eq!(s.args["value"], "(2 chars)");
    }

    #[test]
    fn numbers_and_booleans_count_as_typed_text() {
        let mut r = textedit(rec(6, "2026-12-07T21:14:03.412Z", "mac_set_value"));
        r.args = json!({"ref": "m3", "value": 4321});
        r.summary = Some("Enters the PIN 4321".into());
        r.changes = vec!["value now \"4321\"".into()];
        let all = shown(&r);
        assert!(!all.contains("4321"), "{all}");
        assert!(all.contains("typed 4 chars"), "{all}");
        assert!(all.contains("\"value\":\"(4 chars)\""), "{all}");
        assert_eq!(
            typed_of(&json!({"value": true})),
            Typed::Kept {
                chars: 4,
                texts: vec!["true".into()]
            }
        );
        assert_eq!(typed_of(&json!({"value": null})), Typed::None);
        // Lines with no typed text keep their change lines as they were.
        let mut r = textedit(rec(7, "2026-12-07T21:14:03.412Z", "mac_press"));
        r.changes = vec!["value now \"3 items\"".into()];
        assert_eq!(safe_record(&r).changes, r.changes);
    }

    #[test]
    fn markers_hide_summary_and_changes() {
        for (stored, label) in [
            (PASSWORD_MARKER, "password field (input not recorded)"),
            (
                "(7 chars; the target field was not checked)",
                "typed 7 chars (only the length was recorded)",
            ),
            ("(7 chars)", "typed 7 chars (only the length was recorded)"),
        ] {
            let mut r = rec(1, "2026-12-07T21:14:03.412Z", "mac_type");
            r.args = json!({"text": stored, "app": "Safari"});
            r.summary = Some("Types hunter2 into the login".into());
            r.changes = vec!["value now \"hunter2\"".into()];
            let all = format!(
                "{}\n{}",
                action_line(&r, TimeStyle::Utc),
                action_detail(&r, TimeStyle::Utc).join("\n")
            );
            assert!(!all.contains("hunter2"), "{all}");
            assert!(all.contains(label), "{all}");
            assert!(all.contains("1 change not shown"), "{all}");
            let s = safe_record(&r);
            assert_eq!(s.args["text"], stored);
        }
    }

    #[test]
    fn a_wait_for_value_is_guess_is_typed_text() {
        let args = json!({"ref": "m5", "value_is": "hunter2", "timeout_s": 2});
        assert_eq!(safe_args(&args)["value_is"], "(7 chars)");
        assert!(matches!(typed_of(&args), Typed::Kept { chars: 7, .. }));
    }

    #[test]
    fn batch_steps_and_cut_text_count() {
        let args = json!({"steps": [
            {"tool": "mac_type", "args": {"text": "abc"}},
            {"tool": "mac_set_value", "args": {"value": "x".repeat(10) + "...(cut, 2412 chars)"}},
            {"tool": "mac_set_value", "args": {"value": 3}}
        ]});
        match typed_of(&args) {
            Typed::Kept { chars, .. } => assert_eq!(chars, 2416),
            other => panic!("{other:?}"),
        }
        let safe = safe_args(&args);
        assert_eq!(safe["steps"][0]["args"]["text"], "(3 chars)");
        assert_eq!(safe["steps"][1]["args"]["value"], "(2412 chars)");
        assert_eq!(safe["steps"][2]["args"]["value"], "(1 char)");
        // A password step anywhere makes the whole line a password line.
        let args =
            json!({"steps": [{"args": {"text": "abc"}}, {"args": {"text": PASSWORD_MARKER}}]});
        assert_eq!(typed_of(&args), Typed::Password);
    }

    #[test]
    fn outcomes_from_decision_result_and_verdict() {
        let mut r = rec(1, "t", "mac_press");
        assert_eq!(outcome(&r), Outcome::Ok);
        r.verdict = Some(VerdictCode::NoChange);
        assert_eq!(outcome(&r), Outcome::NoChange);
        assert_eq!(outcome_label(&r), "no change");
        r.result = "error:stale_ref".into();
        assert_eq!(outcome(&r), Outcome::Error);
        assert_eq!(outcome_label(&r), "error (stale_ref)");
        r.result = "error:refused_app".into();
        assert_eq!(outcome(&r), Outcome::Refused);
        assert_eq!(outcome_label(&r), "refused (refused_app)");
        r.result = "error:denied".into();
        r.decision = Decision::Denied;
        assert_eq!(outcome_label(&r), "denied");
        r.result = "ok".into();
        r.decision = Decision::Refused;
        assert_eq!(outcome(&r), Outcome::Refused);
        assert!(Outcome::Denied.is_refusal());
        assert_eq!(Outcome::parse("no-change"), Some(Outcome::NoChange));
        assert_eq!(Outcome::parse("Errors"), Some(Outcome::Error));
        assert_eq!(Outcome::parse("verified"), Some(Outcome::Verified));
        assert_eq!(Outcome::parse("maybe"), None);
    }

    #[test]
    fn app_names_and_filters() {
        let r = textedit(rec(1, "2026-12-07T21:14:03.412Z", "mac_press"));
        assert_eq!(app_label(&r).as_deref(), Some("TextEdit"));
        assert!(app_matches(&r, "textedit"));
        assert!(app_matches(&r, "com.apple"));
        assert!(!app_matches(&r, "safari"));
        let mut s = rec(2, "2026-12-07T22:00:00.000Z", "mac_open");
        s.args = json!({"app": "Safari"});
        assert_eq!(app_label(&s).as_deref(), Some("Safari"));
        let mut a = s.clone();
        a.activation = Some(AuditActivation {
            outcome: ActivationOutcome::BroughtForward,
            app: "Safari Technology Preview".into(),
            previous: Some("Terminal".into()),
            returned: true,
            idle_ms: Some(4200),
        });
        assert_eq!(app_label(&a).as_deref(), Some("Safari Technology Preview"));
        let mut k = rec(3, "2026-12-07T22:00:00.000Z", "mac_read");
        k.target = Some(AuditTarget {
            bundle_id: Some("com.apple.keychainaccess".into()),
            pid: 9,
            ..AuditTarget::default()
        });
        k.args = json!({"app": "Keychain Access"});
        assert_eq!(app_label(&k).as_deref(), Some("Keychain Access"));
        k.args = json!({"app": "Passwords"});
        assert_eq!(app_label(&k).as_deref(), Some("keychainaccess"));
        let mut m = rec(4, "2026-12-07T22:00:00.000Z", "mac_menu");
        m.args = json!({"app": "TextEdit", "path": ["Format", "Font", "Bold"]});
        assert!(
            action_line(&m, TimeStyle::Utc).contains("  mac_menu  Format > Font > Bold  -> ok"),
            "{}",
            action_line(&m, TimeStyle::Utc)
        );

        let f = Filter {
            app: Some("TextEdit".into()),
            ..Filter::default()
        };
        assert!(f.matches(&r) && !f.matches(&s));
        let f = Filter {
            outcomes: vec![Outcome::Ok],
            since: Some("2026-12-07T21:30:00.000Z".into()),
            ..Filter::default()
        };
        assert!(!f.matches(&r) && f.matches(&s));
        let now = parse_rfc3339_utc("2026-12-07T22:10:00.000Z").unwrap();
        let f = Filter::default().since_ago(Duration::from_secs(3600), now);
        assert_eq!(f.since.as_deref(), Some("2026-12-07T21:10:00.000Z"));
        assert_eq!(filter_words(&f), "since 2026-12-07T21:10:00.000Z");
    }

    fn write_session(root: &Path, id: &str, meta: Option<SessionMeta>, recs: &[AuditRecord]) {
        let d = root.join(id);
        fs::create_dir_all(&d).unwrap();
        if let Some(m) = meta {
            fs::write(d.join(SESSION_FILE), serde_json::to_vec(&m).unwrap()).unwrap();
        }
        let mut t = String::new();
        for r in recs {
            t.push_str(&serde_json::to_string(r).unwrap());
            t.push('\n');
        }
        fs::write(d.join(ACTIONS_FILE), t).unwrap();
    }

    pub(crate) fn meta(id: &str, started: &str, ended: Option<&str>) -> SessionMeta {
        SessionMeta {
            session: id.into(),
            client_name: "Claude Code in ~/git/foo".into(),
            process_chain: vec![],
            cwd: Some("/Users/u/git/foo".into()),
            started: started.into(),
            ended: ended.map(String::from),
            app_version: "0.1.0".into(),
            approval_mode: "automatic".into(),
            linked_browser_session: None,
        }
    }

    #[test]
    fn reads_sessions_newest_first_and_skips_bad_lines() {
        let root = scratch("view-read");
        let mut press = textedit(rec(1, "2026-12-07T21:14:03.412Z", "mac_press"));
        press.verdict = Some(VerdictCode::Verified);
        let mut refused = rec(2, "2026-12-07T21:15:00.000Z", "mac_read");
        refused.args = json!({"app": "1Password"});
        refused.result = "error:refused_app".into();
        refused.decision = Decision::Refused;
        write_session(
            &root,
            "s7f3a",
            Some(meta(
                "s7f3a",
                "2026-12-07T21:14:00.000Z",
                Some("2026-12-07T21:40:00.000Z"),
            )),
            &[press.clone(), refused],
        );
        write_session(
            &root,
            "s0001",
            Some(meta("s0001", "2026-12-08T09:00:00.000Z", None)),
            &[],
        );
        // A bad line and a half-written last line.
        let p = root.join("s7f3a").join(ACTIONS_FILE);
        let mut t = fs::read_to_string(&p).unwrap();
        t.push_str("not json\n{\"t\":\"2026-12");
        fs::write(&p, t).unwrap();
        // The browser product's folder and a folder with a bad name.
        fs::create_dir_all(root.join("browser-only")).unwrap();
        fs::write(root.join("browser-only").join("audit.json"), "{}").unwrap();
        fs::create_dir_all(root.join(".hidden")).unwrap();
        fs::write(root.join(".hidden").join(ACTIONS_FILE), "").unwrap();

        assert_eq!(session_ids(&root).unwrap(), vec!["s0001", "s7f3a"]);
        let all = read_all(&root).unwrap();
        assert_eq!(all[0].id, "s0001");
        let l = &all[1];
        assert_eq!(l.records.len(), 2);
        assert_eq!(l.bad_lines, 1);
        let s = summarize(l, &Filter::default());
        assert_eq!(s.actions, 2);
        assert_eq!(s.apps, vec!["TextEdit", "1Password"]);
        assert_eq!(s.refusals(), 1);
        assert_eq!(
            session_line(&s, TimeStyle::Utc),
            "s7f3a  2026-12-07 21:14 to 21:40  Claude Code in ~/git/foo  2 actions  TextEdit, 1Password  1 refusal"
        );
        let text = session_text(l, &Filter::default(), TimeStyle::Utc);
        assert!(
            text.starts_with(
                "Session s7f3a: Claude Code in ~/git/foo\n  folder: /Users/u/git/foo\n"
            ),
            "{text}"
        );
        assert!(
            text.contains("  2 actions: 1 verified, 1 refused\n"),
            "{text}"
        );
        assert!(text.contains("1 line could not be read"), "{text}");
        assert!(
            text.contains("#2  1Password  mac_read  -> refused (refused_app)"),
            "{text}"
        );
        let only = Filter {
            outcomes: vec![Outcome::Refused],
            ..Filter::default()
        };
        let text = session_text(l, &only, TimeStyle::Utc);
        assert!(!text.contains("#1 "), "{text}");
        assert!(text.contains("(filtered: outcome refused)"), "{text}");

        // Path tricks and missing sessions.
        assert!(read_session(&root, "../etc").is_err());
        assert_eq!(
            read_session(&root, "nope").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(read_all(&root.join("missing")).unwrap().is_empty());
    }

    #[test]
    fn index_reuses_unchanged_sessions() {
        let root = scratch("view-index");
        write_session(
            &root,
            "a1",
            Some(meta("a1", "2026-12-07T10:00:00.000Z", None)),
            &[],
        );
        let mut ix = Index::default();
        let first = ix.refresh(&root).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].actions, 0);
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(root.join("a1").join(ACTIONS_FILE))
            .unwrap();
        use std::io::Write;
        writeln!(
            f,
            "{}",
            serde_json::to_string(&rec(1, "2026-12-07T10:01:00.000Z", "mac_read")).unwrap()
        )
        .unwrap();
        let second = ix.refresh(&root).unwrap();
        assert_eq!(second[0].actions, 1);
        assert_eq!(second[0].last, "2026-12-07T10:01:00.000Z");
        fs::remove_dir_all(root.join("a1")).unwrap();
        assert!(ix.refresh(&root).unwrap().is_empty());
    }

    #[test]
    fn read_all_and_follow_shows_each_line_once() {
        let root = scratch("view-follow-once");
        let line = |seq, t: &str| serde_json::to_string(&rec(seq, t, "mac_press")).unwrap();
        let l2 = line(2, "2026-12-07T10:00:02.000Z");
        // A complete line and a half-written one in a1; b2 has no actions yet.
        fs::create_dir_all(root.join("a1")).unwrap();
        fs::write(
            root.join("a1").join(ACTIONS_FILE),
            format!("{}\n{}", line(1, "2026-12-07T10:00:01.000Z"), &l2[..10]),
        )
        .unwrap();
        write_session(
            &root,
            "b2",
            Some(meta("b2", "2026-12-07T09:00:00.000Z", None)),
            &[],
        );
        let (logs, mut fol) = read_all_and_follow(&root).unwrap();
        let seen: Vec<(String, u64)> = logs
            .iter()
            .flat_map(|l| l.records.iter().map(|r| (l.id.clone(), r.seq)))
            .collect();
        assert_eq!(seen, vec![("a1".to_string(), 1)]);
        // Nothing read is returned again, even before anything new is written.
        assert!(fol.poll(&root, None).is_empty());
        // The half line, once complete, is returned (once); so is a first line in b2.
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(root.join("a1").join(ACTIONS_FILE))
            .unwrap();
        use std::io::Write;
        writeln!(f, "{}", &l2[10..]).unwrap();
        fs::write(
            root.join("b2").join(ACTIONS_FILE),
            format!("{}\n", line(1, "2026-12-07T10:00:03.000Z")),
        )
        .unwrap();
        let got: Vec<(String, u64)> = fol
            .poll(&root, None)
            .into_iter()
            .map(|(s, r)| (s, r.seq))
            .collect();
        assert_eq!(got, vec![("a1".to_string(), 2), ("b2".to_string(), 1)]);
        assert!(fol.poll(&root, None).is_empty());
    }

    #[test]
    fn follower_returns_only_new_complete_lines() {
        let root = scratch("view-follow");
        write_session(
            &root,
            "a1",
            None,
            &[rec(1, "2026-12-07T10:00:00.000Z", "mac_read")],
        );
        let mut fol = Follower::at_end(&root);
        assert!(fol.poll(&root, None).is_empty());
        let append = |id: &str, text: &str| {
            fs::create_dir_all(root.join(id)).unwrap();
            let mut f = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(root.join(id).join(ACTIONS_FILE))
                .unwrap();
            use std::io::Write;
            f.write_all(text.as_bytes()).unwrap();
        };
        let line = |seq, t: &str| serde_json::to_string(&rec(seq, t, "mac_press")).unwrap();
        let l2 = line(2, "2026-12-07T10:00:02.000Z");
        append("a1", &format!("{}\n{}", l2, &l2[..10]));
        append("b2", &format!("{}\n", line(1, "2026-12-07T10:00:01.000Z")));
        let got = fol.poll(&root, None);
        assert_eq!(
            got.iter()
                .map(|(s, r)| (s.as_str(), r.seq))
                .collect::<Vec<_>>(),
            vec![("b2", 1), ("a1", 2)]
        );
        // The rest of the half line arrives.
        append("a1", &format!("{}\n", &l2[10..]));
        let got = fol.poll(&root, Some("a1"));
        assert_eq!(got.len(), 1);
        assert!(fol.poll(&root, None).is_empty());
        // A rewritten (shorter) file is read from the start.
        fs::write(
            root.join("a1").join(ACTIONS_FILE),
            format!("{}\n", line(9, "2026-12-07T11:00:00.000Z")),
        )
        .unwrap();
        let got = fol.poll(&root, None);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1.seq, 9);
    }
}
