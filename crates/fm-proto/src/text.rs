//! Name normalization for apps and menu items (DESIGN 5.3): case-insensitive,
//! a trailing `.app` ignored, `...` and the ellipsis character equal, runs of
//! white space collapsed.

/// Normalizes a menu item or other UI title for comparison.
pub fn normalize_title(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.trim().chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        if c == '\u{2026}' {
            out.push_str("...");
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}

/// Normalizes an app name: like [`normalize_title`], and a trailing `.app` is dropped.
pub fn normalize_app_name(s: &str) -> String {
    let n = normalize_title(s);
    match n.strip_suffix(".app") {
        Some(base) if !base.is_empty() => base.trim_end().to_string(),
        _ => n,
    }
}

/// True when two app names are the same after normalization.
pub fn app_names_match(a: &str, b: &str) -> bool {
    normalize_app_name(a) == normalize_app_name(b)
}

/// True when two menu titles are the same after normalization.
pub fn titles_match(a: &str, b: &str) -> bool {
    normalize_title(a) == normalize_title(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_names() {
        assert!(app_names_match("TextEdit", "textedit"));
        assert!(app_names_match("TextEdit.app", "TextEdit"));
        assert!(app_names_match("  System   Settings ", "system settings"));
        assert!(app_names_match(
            "Visual Studio Code.APP",
            "visual studio code"
        ));
        assert!(!app_names_match("Text", "TextEdit"));
        assert_eq!(normalize_app_name(".app"), ".app");
    }

    #[test]
    fn menu_titles() {
        assert!(titles_match("Export as PDF\u{2026}", "export as pdf..."));
        assert!(titles_match("Save As...", "Save As\u{2026}"));
        assert!(!titles_match("Save", "Save As..."));
        assert_eq!(normalize_title("Ünïcode TITLE"), "ünïcode title");
    }
}
