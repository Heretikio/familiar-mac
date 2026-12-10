//! Redaction of audit arguments (DESIGN 12): a password field's input is
//! never written; other text is cut at 2,000 characters; secrets become
//! REDACTED. The secret rules follow the behaviour of the browser product
//! (credential-like names and user:pass@ in URLs), extended with a few token
//! shapes; this is our own implementation.

use serde_json::{Map, Value};

/// Longest text kept in the audit, in characters.
pub const TEXT_CAP: usize = 2000;
/// What replaces a secret.
pub const REDACTED: &str = "REDACTED";
/// What replaces a password field's input.
pub const PASSWORD_OMITTED: &str = "(password field input not recorded)";

/// Argument names that carry typed text, or a guess at a field's text
/// (`mac_wait_for` `value_is`, which may be aimed at a password field).
const TEXT_FIELDS: &[&str] = fm_proto::audit_view::TYPED_KEYS;

/// How the typed text of a call (`value`, `text`) is recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedText {
    /// Kept, after secret redaction and the cap.
    Keep,
    /// The target is a password field: not recorded at all.
    Password,
    /// The target was never checked: its length only.
    LengthOnly,
}

/// Redacts a call's arguments for the audit.
pub fn redact_args(args: &Value, password_input: bool) -> Value {
    redact_args_as(
        args,
        if password_input {
            TypedText::Password
        } else {
            TypedText::Keep
        },
    )
}

/// Redacts a call's arguments, recording typed text as `typed` says.
pub fn redact_args_as(args: &Value, typed: TypedText) -> Value {
    match args {
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, v) in m {
                let text_field = TEXT_FIELDS.contains(&k.as_str());
                let v = if typed == TypedText::Password && text_field {
                    Value::String(PASSWORD_OMITTED.to_string())
                } else if typed == TypedText::LengthOnly && text_field && !v.is_null() {
                    let n = match v {
                        Value::String(s) => s.chars().count(),
                        other => other.to_string().chars().count(),
                    };
                    Value::String(format!("({n} chars; the target field was not checked)"))
                } else if is_secret_name(k) && !v.is_null() {
                    Value::String(REDACTED.to_string())
                } else {
                    // Nested objects keep the mode: a batch's steps carry
                    // their typed text under `actions[].input`.
                    redact_args_as(v, typed)
                };
                out.insert(k.clone(), v);
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(|v| redact_args_as(v, typed)).collect()),
        Value::String(s) => Value::String(redact_text(s)),
        other => other.clone(),
    }
}

/// Secrets replaced, then cut at [`TEXT_CAP`] characters with the full length noted.
pub fn redact_text(s: &str) -> String {
    cut(&redact_secrets(s), TEXT_CAP)
}

/// Cuts `s` to `cap` characters, noting the full length.
pub fn cut(s: &str, cap: usize) -> String {
    let n = s.chars().count();
    if n <= cap {
        return s.to_string();
    }
    let kept: String = s.chars().take(cap).collect();
    format!("{kept}...(cut, {n} chars)")
}

const SECRET_WORDS: &[&str] = &[
    "token",
    "key",
    "secret",
    "password",
    "passwd",
    "pwd",
    "auth",
    "authorization",
    "signature",
    "sig",
    "session",
    "code",
    "credential",
    "otp",
    "pin",
];
const SECRET_ENDINGS: &[&str] = &[
    "token",
    "key",
    "secret",
    "password",
    "passwd",
    "signature",
    "credential",
];

/// Whether a parameter or field name names a credential: one of its words
/// is a credential word (access_token, X-Api-Key, sessionId), or a
/// run-together name ends in one (apikey). Short words such as "code" and
/// "sig" count only as whole words, so "zipcode" stays readable.
pub fn is_secret_name(name: &str) -> bool {
    let words = split_words(name);
    let plural = |w: &str, list: &[&str]| {
        let w = w.to_ascii_lowercase();
        list.iter()
            .any(|s| w == *s || w.strip_suffix('s') == Some(s))
    };
    if words.iter().any(|w| plural(w, SECRET_WORDS)) {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    let lower = lower.trim_end_matches('s');
    SECRET_ENDINGS.iter().any(|e| lower.ends_with(e))
}

/// Splits on non-alphanumerics and lower-to-upper case changes.
fn split_words(name: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        cur.push(c);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

/// Replaces secrets inside free text: user:pass@ in URLs, credential-like
/// `name=value` and `name: value` pairs (query strings included), bearer
/// tokens, and well-known token shapes.
pub fn redact_secrets(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut bearer_next = false;
    let mut value_next = false;
    for piece in split_keep_ws(s) {
        if piece.chars().all(char::is_whitespace) {
            out.push_str(piece);
            continue;
        }
        let lower = piece.to_ascii_lowercase();
        if !bearer_next && (lower == "bearer" || lower == "basic") {
            // "Authorization: Bearer <token>": the scheme stays, the token goes.
            out.push_str(piece);
            bearer_next = true;
            value_next = false;
            continue;
        }
        if bearer_next || value_next {
            bearer_next = false;
            value_next = false;
            out.push_str(REDACTED);
            continue;
        }
        // "password:" followed by a separate value word.
        if let Some(name) = piece.strip_suffix(':')
            && is_secret_name(name)
            && !name.contains("://")
        {
            out.push_str(piece);
            value_next = true;
            continue;
        }
        out.push_str(&redact_word(piece));
    }
    out
}

/// Splits into alternating runs of whitespace and non-whitespace.
fn split_keep_ws(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_ws: Option<bool> = None;
    for (i, c) in s.char_indices() {
        let ws = c.is_whitespace();
        if in_ws.is_some_and(|w| w != ws) {
            parts.push(&s[start..i]);
            start = i;
        }
        in_ws = Some(ws);
    }
    if start < s.len() {
        parts.push(&s[start..]);
    }
    parts
}

/// Redacts one whitespace-free word.
fn redact_word(w: &str) -> String {
    if looks_like_token(w) {
        return REDACTED.to_string();
    }
    let mut s = w.to_string();
    // user:pass@host right after a scheme.
    if let Some(i) = s.find("://") {
        let after = i + 3;
        let end = s[after..]
            .find(['/', '?', '#'])
            .map(|e| after + e)
            .unwrap_or(s.len());
        if let Some(at) = s[after..end].rfind('@') {
            s.replace_range(after..after + at, REDACTED);
        }
    }
    redact_pairs(&s)
}

/// `name=value` pairs separated by `?`, `&`, `#` or `;` (and a leading pair).
fn redact_pairs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    loop {
        let sep = rest.find(['?', '&', '#', ';']);
        let (seg, tail) = match sep {
            Some(i) => (&rest[..i], Some((&rest[i..i + 1], &rest[i + 1..]))),
            None => (rest, None),
        };
        match seg.split_once(['=', ':']) {
            Some((name, value))
                if !value.is_empty() && !value.starts_with("//") && is_secret_name(name) =>
            {
                let delim = &seg[name.len()..name.len() + 1];
                out.push_str(name);
                out.push_str(delim);
                out.push_str(REDACTED);
            }
            _ => out.push_str(seg),
        }
        match tail {
            Some((sep, t)) => {
                out.push_str(sep);
                rest = t;
            }
            None => break,
        }
    }
    out
}

/// Well-known token shapes: API keys and JWTs.
fn looks_like_token(w: &str) -> bool {
    let w = w.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | '.' | ')' | '('));
    let prefixed = [
        "sk-",
        "sk_live_",
        "sk_test_",
        "ghp_",
        "gho_",
        "ghs_",
        "ghu_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "glpat-",
        "AIza",
    ];
    if prefixed
        .iter()
        .any(|p| w.starts_with(p) && w.len() >= p.len() + 12)
    {
        return true;
    }
    if w.len() == 20
        && (w.starts_with("AKIA") || w.starts_with("ASIA"))
        && w.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return true;
    }
    // A JWT: three base64url parts, the first starting with eyJ.
    let parts: Vec<&str> = w.split('.').collect();
    parts.len() == 3
        && parts[0].starts_with("eyJ")
        && parts.iter().all(|p| {
            p.len() >= 8
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_value_is_guess_follows_the_typed_text_rules() {
        let a = json!({"ref": "m5", "value_is": "hunter2"});
        assert_eq!(redact_args(&a, true)["value_is"], PASSWORD_OMITTED);
        assert_eq!(redact_args(&a, false)["value_is"], "hunter2");
        assert_eq!(
            redact_args_as(&a, TypedText::LengthOnly)["value_is"],
            "(7 chars; the target field was not checked)"
        );
    }

    #[test]
    fn password_input_is_never_written() {
        let args = json!({"ref": "m10", "value": "hunter2-very-secret", "mode": "replace"});
        let r = redact_args(&args, true);
        let s = r.to_string();
        assert!(!s.contains("hunter2"), "{s}");
        assert_eq!(r["value"], PASSWORD_OMITTED);
        assert_eq!(r["ref"], "m10");
        let t = redact_args(&json!({"text": "pa55word!"}), true);
        assert!(!t.to_string().contains("pa55word"));
    }

    #[test]
    fn long_text_is_cut_at_2000_characters() {
        let long: String = "é".repeat(3000);
        let r = redact_args(&json!({"text": long}), false);
        let v = r["text"].as_str().unwrap();
        assert!(v.starts_with(&"é".repeat(2000)));
        assert!(!v.starts_with(&"é".repeat(2001)));
        assert!(
            v.ends_with("...(cut, 3000 chars)"),
            "{}",
            &v[v.len() - 30..]
        );
        assert_eq!(cut("short", TEXT_CAP), "short");
    }

    #[test]
    fn secrets_are_redacted() {
        let cases = [
            (
                "https://bob:s3cret@example.com/x?a=1",
                "https://REDACTED@example.com/x?a=1",
            ),
            (
                "https://x.com/cb?code=abc&state=ok",
                "https://x.com/cb?code=REDACTED&state=ok",
            ),
            (
                "https://x.com/?access_token=zzz#id_token=yyy",
                "https://x.com/?access_token=REDACTED#id_token=REDACTED",
            ),
            (
                "https://x.com/?zipcode=90210",
                "https://x.com/?zipcode=90210",
            ),
            (
                "Authorization: Bearer abc.def.ghi",
                "Authorization: Bearer REDACTED",
            ),
            ("password: hunter2 and more", "password: REDACTED and more"),
            ("apikey=12345 ok", "apikey=REDACTED ok"),
            (
                "my key is sk-abcdefghijklmnopqrstuvwxyz now",
                "my key is REDACTED now",
            ),
            ("AKIAABCDEFGHIJKLMNOP", "REDACTED"),
            (
                "Dear Sam: thanks for the letter",
                "Dear Sam: thanks for the letter",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(redact_secrets(input), want, "{input}");
        }
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";
        assert_eq!(redact_secrets(jwt), "REDACTED");
        // Secret-named arguments are redacted whole.
        let r = redact_args(&json!({"api_key": "abc", "query": "token=xyz"}), false);
        assert_eq!(r["api_key"], REDACTED);
        assert_eq!(r["query"], "token=REDACTED");
    }

    #[test]
    fn secret_names() {
        for n in [
            "access_token",
            "X-Api-Key",
            "sessionId",
            "authCode",
            "apikey",
            "passwords",
            "client_secret",
        ] {
            assert!(is_secret_name(n), "{n}");
        }
        for n in [
            "zipcode",
            "design",
            "ref",
            "value",
            "text",
            "app",
            "query",
            "monkeys_list",
        ] {
            assert!(!is_secret_name(n), "{n}");
        }
    }
}
