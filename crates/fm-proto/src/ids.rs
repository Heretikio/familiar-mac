//! Identifiers (DESIGN 7): elements `m<n>`, windows `w<CGWindowID>`,
//! screenshots `s<n>`, sessions, and app specs. A browser `ref_N` is never
//! guessed at: it is recognized and answered with `browser_ref`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::errors::{ErrorCode, ToolError};

fn parse_prefixed<T: FromStr>(s: &str, prefix: char) -> Option<T> {
    let rest = s.strip_prefix(prefix)?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if rest.len() > 1 && rest.starts_with('0') {
        return None;
    }
    rest.parse().ok()
}

macro_rules! prefixed_id {
    ($name:ident, $inner:ty, $prefix:literal, $what:literal) => {
        #[doc = concat!($what, ", written `", $prefix, "<n>`.")]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub $inner);

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!($prefix, "{}"), self.0)
            }
        }

        impl FromStr for $name {
            type Err = ToolError;
            fn from_str(s: &str) -> Result<Self, ToolError> {
                let s = s.trim();
                if is_browser_ref(s) {
                    return Err(browser_ref_error(s));
                }
                let prefix = $prefix.chars().next().unwrap();
                // Trees print refs as `[m13]`; a copied bracket or a capital
                // prefix still names exactly one ref.
                let bare = s
                    .strip_prefix('[')
                    .and_then(|x| x.strip_suffix(']'))
                    .map(str::trim)
                    .unwrap_or(s);
                let lowered = match bare.strip_prefix(prefix.to_ascii_uppercase()) {
                    Some(rest) => format!("{prefix}{rest}"),
                    None => bare.to_string(),
                };
                parse_prefixed(&lowered, prefix).map($name).ok_or_else(|| {
                    let digits = !bare.is_empty() && bare.bytes().all(|b| b.is_ascii_digit());
                    // A bare number sent as an element ref is most often a
                    // screenshot mark: marks have their own numbers, so
                    // m<same digits> would be another element.
                    if digits && prefix == 'm' {
                        return ToolError::new(
                            ErrorCode::InvalidArgs,
                            format!(
                                "{s:?} looks like a screenshot mark number, not an element ref: marks have their own numbers, listed with their refs under the screenshot (\"[{bare}] = m17 ...\"); send that m ref."
                            ),
                        );
                    }
                    let example = if digits {
                        format!("{prefix}{bare}")
                    } else {
                        format!("{prefix}13")
                    };
                    ToolError::new(
                        ErrorCode::InvalidArgs,
                        format!(
                            concat!(
                                "{:?} is not ",
                                $what,
                                ": write it as ",
                                $prefix,
                                "<number>, for example {}."
                            ),
                            s, example
                        ),
                    )
                })
            }
        }

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.collect_str(self)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let s = String::deserialize(d)?;
                s.parse()
                    .map_err(|e: ToolError| serde::de::Error::custom(e.message))
            }
        }
    };
}

prefixed_id!(ElementRef, u64, "m", "an element ref");
prefixed_id!(WindowRef, u32, "w", "a window ref");
prefixed_id!(ShotRef, u64, "s", "a screenshot ref");

/// True for the browser product's refs (`ref_7`), which this server never resolves.
pub fn is_browser_ref(s: &str) -> bool {
    s.trim()
        .strip_prefix("ref_")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The `browser_ref` error for a browser ref passed to a Mac tool.
pub fn browser_ref_error(s: &str) -> ToolError {
    ToolError::new(
        ErrorCode::BrowserRef,
        format!(
            "{} is a browser ref from the familiar server, not a {} element ref.",
            s.trim(),
            crate::os::PRODUCT
        ),
    )
}

/// A session id: `FAMILIAR_SESSION` when the client set it, else `s` plus 4 hex.
/// Also a folder name under the audit root, so it is limited to
/// `[A-Za-z0-9._-]`, 1 to 64 characters, not starting with a dot.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SessionId(String);

impl SessionId {
    /// Accepts a client-supplied id if it is safe as a folder name.
    pub fn new(s: &str) -> Option<SessionId> {
        let ok = !s.is_empty()
            && s.len() <= 64
            && !s.starts_with('.')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        ok.then(|| SessionId(s.to_string()))
    }

    /// A new id `s` plus 4 lowercase hex digits.
    pub fn generate() -> SessionId {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let mut h = RandomState::new().build_hasher();
        h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        if let Ok(t) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            h.write_u128(t.as_nanos());
        }
        h.write_u32(std::process::id());
        SessionId(format!("s{:04x}", h.finish() as u16))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for SessionId {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        SessionId::new(&s).ok_or_else(|| format!("invalid session id {s:?}"))
    }
}

impl From<SessionId> for String {
    fn from(s: SessionId) -> String {
        s.0
    }
}

/// How an agent names an app: by name, bundle id, `pid:N`, or (for
/// `mac_open`) a path to an app bundle.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AppSpec {
    Name(String),
    BundleId(String),
    Pid(i32),
    Path(String),
}

impl AppSpec {
    /// Classifies a string. `pid:812` is a pid; a path starts with `/` or `~`;
    /// a reverse-DNS string without spaces is a bundle id (`com.apple.TextEdit`);
    /// anything else, including `TextEdit.app`, is a name.
    pub fn parse(s: &str) -> AppSpec {
        let t = s.trim();
        if let Some(n) = t.strip_prefix("pid:")
            && let Ok(pid) = n.trim().parse::<i32>()
            && pid > 0
        {
            return AppSpec::Pid(pid);
        }
        if t.starts_with('/') || t.starts_with('~') {
            return AppSpec::Path(t.to_string());
        }
        if looks_like_bundle_id(t) {
            return AppSpec::BundleId(t.to_string());
        }
        AppSpec::Name(t.to_string())
    }
}

fn looks_like_bundle_id(s: &str) -> bool {
    if s.to_ascii_lowercase().ends_with(".app") {
        return false;
    }
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() >= 2
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        && parts[0].bytes().any(|b| b.is_ascii_alphabetic())
}

impl fmt::Display for AppSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AppSpec::Name(s) | AppSpec::BundleId(s) | AppSpec::Path(s) => f.write_str(s),
            AppSpec::Pid(p) => write!(f, "pid:{p}"),
        }
    }
}

impl FromStr for AppSpec {
    type Err = std::convert::Infallible;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(AppSpec::parse(s))
    }
}

impl Serialize for AppSpec {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for AppSpec {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(AppSpec::parse(&String::deserialize(d)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_parse_and_display() {
        let m: ElementRef = "m13".parse().unwrap();
        assert_eq!(m, ElementRef(13));
        assert_eq!(m.to_string(), "m13");
        let w: WindowRef = "w4821".parse().unwrap();
        assert_eq!(w, WindowRef(4821));
        assert_eq!(w.to_string(), "w4821");
        let s: ShotRef = "s3".parse().unwrap();
        assert_eq!(s.to_string(), "s3");
        for bad in ["", "m", "13", "mx", "m-1", "m01", "w", "m 3", "[13]", "w13"] {
            assert!(bad.parse::<ElementRef>().is_err(), "{bad} parsed");
        }
        // Copied from a tree line, or with a capital prefix: one ref only.
        for good in ["[m13]", " [ m13 ] ", "M13", "[M13]"] {
            assert_eq!(
                good.parse::<ElementRef>().unwrap(),
                ElementRef(13),
                "{good}"
            );
        }
        assert_eq!("[w4821]".parse::<WindowRef>().unwrap(), WindowRef(4821));
        // A bare number is not guessed at: it is most likely a screenshot
        // mark, whose number is not the ref's, so no m<number> is offered.
        for mark in ["13", "[13]"] {
            let e = mark.parse::<ElementRef>().unwrap_err();
            assert!(
                e.message.contains("screenshot mark number"),
                "{}",
                e.message
            );
            assert!(!e.message.contains("m13"), "{}", e.message);
        }
        // Windows and screenshots still show the form.
        let e = "13".parse::<WindowRef>().unwrap_err();
        assert!(e.message.contains("for example w13"), "{}", e.message);
        assert_eq!(
            "x7".parse::<ElementRef>().unwrap_err().code,
            ErrorCode::InvalidArgs
        );
    }

    #[test]
    fn browser_refs_are_detected() {
        assert!(is_browser_ref("ref_7"));
        assert!(is_browser_ref(" ref_123 "));
        assert!(!is_browser_ref("ref_"));
        assert!(!is_browser_ref("ref_x"));
        assert!(!is_browser_ref("m7"));
        let e = "ref_7".parse::<ElementRef>().unwrap_err();
        assert_eq!(e.code, ErrorCode::BrowserRef);
        assert!(e.message.starts_with("ref_7 "));
    }

    #[test]
    fn refs_serialize_as_strings() {
        let m = ElementRef(7);
        assert_eq!(serde_json::to_string(&m).unwrap(), r#""m7""#);
        let back: ElementRef = serde_json::from_str(r#""m7""#).unwrap();
        assert_eq!(back, m);
        assert!(serde_json::from_str::<ElementRef>(r#""ref_7""#).is_err());
    }

    #[test]
    fn app_specs() {
        assert_eq!(AppSpec::parse("pid:812"), AppSpec::Pid(812));
        assert_eq!(AppSpec::Pid(812).to_string(), "pid:812");
        assert_eq!(
            AppSpec::parse("com.apple.TextEdit"),
            AppSpec::BundleId("com.apple.TextEdit".into())
        );
        assert_eq!(AppSpec::parse("TextEdit"), AppSpec::Name("TextEdit".into()));
        assert_eq!(
            AppSpec::parse("TextEdit.app"),
            AppSpec::Name("TextEdit.app".into())
        );
        assert_eq!(
            AppSpec::parse("System Settings"),
            AppSpec::Name("System Settings".into())
        );
        assert_eq!(
            AppSpec::parse("/System/Applications/TextEdit.app"),
            AppSpec::Path("/System/Applications/TextEdit.app".into())
        );
        assert_eq!(AppSpec::parse("pid:x"), AppSpec::Name("pid:x".into()));
        assert_eq!(AppSpec::parse("1.5"), AppSpec::Name("1.5".into()));
    }

    #[test]
    fn session_ids() {
        for _ in 0..50 {
            let s = SessionId::generate();
            let t = s.as_str();
            assert_eq!(t.len(), 5);
            assert!(t.starts_with('s'));
            assert!(
                t[1..]
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            );
        }
        assert!(SessionId::new("s7f3a").is_some());
        assert!(SessionId::new("letter-2026_12.a").is_some());
        for bad in ["", ".hidden", "a/b", "a b", &"x".repeat(65)] {
            assert!(SessionId::new(bad).is_none(), "{bad} accepted");
        }
        assert!(serde_json::from_str::<SessionId>(r#""../x""#).is_err());
    }
}
