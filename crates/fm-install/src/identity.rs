//! Signing identities from `security find-identity -v -p codesigning`, kept
//! by name only (DESIGN 14.2 step 2, DECISIONS 14). The parser takes the
//! quoted name from each line and drops the rest, hash included, so nothing
//! downstream can print one.

/// The prefix of the identities setup signs with.
pub const APPLE_DEVELOPMENT: &str = "Apple Development: ";

/// What setup tells the person when the keychain has no Apple Development identity.
pub const NO_IDENTITY_TODO: &str = "signing: no valid \"Apple Development\" identity in the keychain. Create one in Xcode > Settings > Accounts (sign in with the Apple ID, select the team, Manage Certificates, + Apple Development), then run setup again";

/// Valid identities, by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Identities {
    /// Every valid identity's name, in the order listed, without duplicates.
    pub names: Vec<String>,
}

impl Identities {
    /// How many valid identities were listed.
    pub fn valid(&self) -> usize {
        self.names.len()
    }

    /// The valid "Apple Development: ..." names.
    pub fn apple_development(&self) -> Vec<&str> {
        self.names
            .iter()
            .map(String::as_str)
            .filter(|n| n.starts_with(APPLE_DEVELOPMENT))
            .collect()
    }
}

/// Parses `security find-identity -v -p codesigning`. A line looks like
/// `  1) <hex> "Name"`; a trailing `(CSSMERR_...)` marks an invalid one,
/// which is left out.
pub fn parse(output: &str) -> Identities {
    let mut names: Vec<String> = Vec::new();
    for line in output.lines() {
        let t = line.trim();
        let Some((num, rest)) = t.split_once(") ") else {
            continue;
        };
        if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Some((hash, quoted)) = rest.split_once(' ') else {
            continue;
        };
        if hash.len() < 40 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let quoted = quoted.trim();
        let Some(inner) = quoted.strip_prefix('"') else {
            continue;
        };
        let Some(end) = inner.rfind('"') else {
            continue;
        };
        let (name, after) = (&inner[..end], inner[end + 1..].trim());
        if name.is_empty() || !after.is_empty() {
            // Empty, or followed by a status such as (CSSMERR_TP_CERT_REVOKED).
            continue;
        }
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    Identities { names }
}

/// Which identity setup signs with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    Chosen(String),
    /// No valid Apple Development identity.
    None,
    /// More than one; the person picks with `--identity`.
    Many(Vec<String>),
    /// `--identity` names something the keychain does not hold as valid.
    NotFound(String),
}

/// `--identity` when given (it must be a valid identity), else the single
/// valid Apple Development identity.
pub fn choose(ids: &Identities, requested: Option<&str>) -> Choice {
    if let Some(r) = requested {
        return if ids.names.iter().any(|n| n == r) {
            Choice::Chosen(r.to_string())
        } else {
            Choice::NotFound(r.to_string())
        };
    }
    let dev = ids.apple_development();
    match dev.len() {
        0 => Choice::None,
        1 => Choice::Chosen(dev[0].to_string()),
        _ => Choice::Many(dev.iter().map(|s| s.to_string()).collect()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H1: &str = "0123456789ABCDEF0123456789ABCDEF01234567";
    const H2: &str = "89ABCDEF0123456789ABCDEF0123456789ABCDEF";

    fn zero() -> String {
        "     0 valid identities found\n".to_string()
    }

    fn one() -> String {
        format!(
            "  1) {H1} \"Apple Development: Sam Example (AAAA111111)\"\n     1 valid identities found\n"
        )
    }

    fn two() -> String {
        format!(
            "  1) {H1} \"Apple Development: Sam Example (AAAA111111)\"\n  2) {H2} \"Apple Development: Sam Example (ZZZZ999999)\"\n     2 valid identities found\n"
        )
    }

    #[test]
    fn zero_identities() {
        let ids = parse(&zero());
        assert_eq!(ids.valid(), 0);
        assert_eq!(choose(&ids, None), Choice::None);
    }

    #[test]
    fn one_identity_keeps_the_name_and_drops_the_hash() {
        let ids = parse(&one());
        assert_eq!(ids.valid(), 1);
        assert_eq!(
            ids.names,
            vec!["Apple Development: Sam Example (AAAA111111)"]
        );
        assert!(!format!("{ids:?}").contains(H1));
        assert_eq!(
            choose(&ids, None),
            Choice::Chosen("Apple Development: Sam Example (AAAA111111)".into())
        );
    }

    #[test]
    fn two_identities_need_a_choice() {
        let ids = parse(&two());
        assert_eq!(ids.valid(), 2);
        let dbg = format!("{ids:?}");
        assert!(!dbg.contains(H1) && !dbg.contains(H2));
        match choose(&ids, None) {
            Choice::Many(v) => assert_eq!(v.len(), 2),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            choose(&ids, Some("Apple Development: Sam Example (ZZZZ999999)")),
            Choice::Chosen("Apple Development: Sam Example (ZZZZ999999)".into())
        );
        assert_eq!(
            choose(&ids, Some("Apple Development: Someone Else")),
            Choice::NotFound("Apple Development: Someone Else".into())
        );
    }

    #[test]
    fn invalid_and_other_kinds() {
        let out = format!(
            "  1) {H1} \"Developer ID Application: X (ABC)\"\n  2) {H2} \"Apple Development: Old (OLD)\" (CSSMERR_TP_CERT_EXPIRED)\n  3) {H1} \"Developer ID Application: X (ABC)\"\nPolicy: Code Signing\n"
        );
        let ids = parse(&out);
        assert_eq!(ids.names, vec!["Developer ID Application: X (ABC)"]);
        assert_eq!(choose(&ids, None), Choice::None);
        assert!(NO_IDENTITY_TODO.contains("Xcode > Settings > Accounts"));
    }
}
