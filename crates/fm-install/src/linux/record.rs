//! `~/.config/familiar/linux/build.json`: what setup installed and from
//! where, and whether setup changed the accessibility setting (so uninstall
//! puts back only what setup changed). Nothing secret is kept here.

use serde::{Deserialize, Serialize};

use crate::ctx::Ctx;

use super::layout::Layout;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct Installed {
    pub version: String,
    pub commit: String,
    /// The folder the binaries were copied from.
    pub source: String,
    /// ISO 8601 UTC.
    pub installed_at: String,
    /// Setup switched `toolkit-accessibility` on (it does not by default,
    /// LINUX-SPIKES spike 3); uninstall switches it off again only then.
    #[serde(default)]
    pub toolkit_accessibility_changed: bool,
    /// Folders setup created because they did not exist (relative to the
    /// home folder, for example `.local/bin`); uninstall removes them again
    /// when they are empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub created_dirs: Vec<String>,
}

impl Installed {
    pub fn to_json(&self) -> String {
        let mut s = serde_json::to_string_pretty(self).expect("plain struct serializes");
        s.push('\n');
        s
    }
}

/// `Ok(None)` when there is no build.json.
pub fn read(ctx: &Ctx, l: &Layout) -> Result<Option<Installed>, String> {
    if !ctx.fs.exists(&l.build_json) {
        return Ok(None);
    }
    let text = ctx
        .read_string(&l.build_json)
        .ok_or_else(|| format!("cannot read {}", l.build_json.display()))?;
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|e| format!("{} is not valid: {e}", l.build_json.display()))
}

pub fn write(ctx: &Ctx, l: &Layout, i: &Installed) -> Result<(), String> {
    ctx.fs
        .write(&l.build_json, i.to_json().as_bytes())
        .map_err(|e| format!("writing {} failed: {e}", l.build_json.display()))
}

/// `familiar-desktop 0.1.0 (commit abc1234)` (or `..., build <salt>)`) as
/// printed by `familiar-desktop version`: the version and the commit.
pub fn parse_version_line(line: &str) -> Option<(String, String)> {
    let line = line.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut words = line.split_whitespace();
    let _name = words.next()?;
    let version = words.next()?.to_string();
    let commit = line
        .split_once("(commit ")?
        .1
        .split([',', ')'])
        .next()?
        .trim()
        .to_string();
    (!version.is_empty() && !commit.is_empty()).then_some((version, commit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_version_line() {
        assert_eq!(
            parse_version_line("familiar-desktop 0.1.0 (commit abc1234)\n"),
            Some(("0.1.0".into(), "abc1234".into()))
        );
        assert_eq!(
            parse_version_line("familiar-desktop 0.2.0 (commit def, build 7)"),
            Some(("0.2.0".into(), "def".into()))
        );
        assert_eq!(parse_version_line("nonsense"), None);
        assert_eq!(parse_version_line(""), None);
    }

    #[test]
    fn old_files_without_the_flag_read_as_unchanged() {
        let i: Installed = serde_json::from_str(
            r#"{"version":"0.1.0","commit":"a","source":"/s","installed_at":"t"}"#,
        )
        .unwrap();
        assert!(!i.toolkit_accessibility_changed);
    }
}
