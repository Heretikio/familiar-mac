//! `~/.config/familiar/mac/build.json`: what this Mac built and installed
//! (DESIGN 3.2 rule 8, 14.2). Names only: the identity is its name, never a
//! hash or key. `scripts/bundle.sh` reads the `identity` key back.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::ctx::Ctx;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct BuildInfo {
    /// The signing identity's name, e.g. "Apple Development: Sam Example (AAAA111111)".
    pub identity: String,
    /// The certificate's last valid day, `YYYY-MM-DD`, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_expiry: Option<String>,
    /// The app's designated requirement (`codesign -d -r-`), normalized.
    pub dr: String,
    /// The helper's designated requirement.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub helper_dr: String,
    /// The checkout it was built from (update pulls there).
    pub checkout: String,
    pub version: String,
    pub commit: String,
    /// When it was installed, ISO 8601 UTC.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub installed_at: String,
}

impl BuildInfo {
    pub fn to_json(&self) -> String {
        let mut s = serde_json::to_string_pretty(self).expect("plain struct serializes");
        s.push('\n');
        s
    }

    pub fn from_json(text: &str) -> Result<BuildInfo, String> {
        serde_json::from_str(text).map_err(|e| e.to_string())
    }
}

/// Reads build.json: `Ok(None)` when it does not exist.
pub fn read(ctx: &Ctx, path: &Path) -> Result<Option<BuildInfo>, String> {
    if !ctx.fs.exists(path) {
        return Ok(None);
    }
    let text = ctx
        .read_string(path)
        .ok_or_else(|| format!("cannot read {}", path.display()))?;
    BuildInfo::from_json(&text)
        .map(Some)
        .map_err(|e| format!("{} is not valid: {e}", path.display()))
}

pub fn write(ctx: &Ctx, path: &Path, info: &BuildInfo) -> std::io::Result<()> {
    ctx.fs.write(path, info.to_json().as_bytes())
}
