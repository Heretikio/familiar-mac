//! Our role table and the small word rules of DESIGN 6.3: short English role
//! words from AXRole and AXSubrole, which roles count as interactive, which
//! containers are anonymous, and how values are shown.

use fm_ax_api::names::{role, subrole};

/// The short role word for an element: subrole first, then role, then the
/// app's own role description, then the role name split into words.
pub(crate) fn role_word(ax_role: &str, sub: Option<&str>, role_desc: Option<&str>) -> String {
    if let Some(s) = sub
        && let Some(w) = subrole_word(ax_role, s)
    {
        return w.to_string();
    }
    if let Some(w) = plain_role_word(ax_role) {
        return w.to_string();
    }
    if let Some(d) = role_desc.map(str::trim).filter(|d| !d.is_empty()) {
        return d.to_lowercase();
    }
    split_words(ax_role.strip_prefix("AX").unwrap_or(ax_role))
}

fn subrole_word(ax_role: &str, sub: &str) -> Option<&'static str> {
    Some(match sub {
        subrole::AXSecureTextField => "password field",
        subrole::AXSearchField => "search field",
        subrole::AXSwitch => "switch",
        subrole::AXToggle => "toggle button",
        subrole::AXTabButton => "tab",
        subrole::AXSortButton => "sort button",
        subrole::AXCloseButton => "close button",
        subrole::AXMinimizeButton => "minimize button",
        subrole::AXZoomButton => "zoom button",
        subrole::AXFullScreenButton => "full screen button",
        subrole::AXDialog | subrole::AXSystemDialog if ax_role == role::AXWindow => "dialog",
        subrole::AXFloatingWindow | subrole::AXSystemFloatingWindow
            if ax_role == role::AXWindow =>
        {
            "panel"
        }
        subrole::AXOutlineRow | subrole::AXTableRow => "row",
        subrole::AXTextLink => "link",
        subrole::AXContentList | subrole::AXDefinitionList => "list",
        subrole::AXRatingIndicator => "rating",
        subrole::AXTimeline => "timeline",
        _ => return None,
    })
}

fn plain_role_word(ax_role: &str) -> Option<&'static str> {
    Some(match ax_role {
        role::AXApplication => "application",
        role::AXWindow => "window",
        role::AXSheet => "sheet",
        role::AXDrawer => "drawer",
        role::AXPopover => "popover",
        role::AXButton => "button",
        role::AXRadioButton => "radio button",
        role::AXRadioGroup => "radio group",
        role::AXCheckBox => "checkbox",
        role::AXPopUpButton => "pop up button",
        role::AXMenuButton => "menu button",
        role::AXComboBox => "combo box",
        role::AXTextField => "text field",
        role::AXTextArea => "text area",
        role::AXStaticText => "text",
        role::AXSlider => "slider",
        role::AXIncrementor => "stepper",
        role::AXDateField => "date field",
        role::AXTimeField => "time field",
        role::AXColorWell => "color well",
        role::AXDisclosureTriangle => "disclosure triangle",
        role::AXGroup => "group",
        role::AXSplitGroup => "split group",
        role::AXSplitter => "splitter",
        role::AXScrollArea => "scroll area",
        role::AXScrollBar => "scroll bar",
        role::AXLayoutArea => "layout area",
        role::AXLayoutItem => "layout item",
        role::AXToolbar => "toolbar",
        role::AXTabGroup => "tab group",
        role::AXTable => "table",
        role::AXOutline => "outline",
        role::AXBrowser => "column browser",
        role::AXList => "list",
        role::AXRow => "row",
        role::AXColumn => "column",
        role::AXCell => "cell",
        role::AXGrid => "grid",
        role::AXMenuBar => "menu bar",
        role::AXMenuBarItem => "menu bar item",
        role::AXMenu => "menu",
        role::AXMenuItem => "menu item",
        role::AXImage => "image",
        role::AXLink => "link",
        role::AXHeading => "heading",
        role::AXWebArea => "web area",
        role::AXProgressIndicator => "progress bar",
        role::AXBusyIndicator => "busy indicator",
        role::AXLevelIndicator => "level indicator",
        role::AXValueIndicator => "value indicator",
        role::AXRelevanceIndicator => "relevance indicator",
        role::AXHelpTag => "help tag",
        role::AXMatte => "matte",
        role::AXRuler => "ruler",
        role::AXRulerMarker => "ruler marker",
        role::AXGrowArea => "grow area",
        role::AXHandle => "handle",
        _ => return None,
    })
}

/// `PopUpButton` becomes `pop up button`.
fn split_words(s: &str) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            out.push(' ');
        }
        out.extend(c.to_lowercase());
    }
    if out.is_empty() {
        "element".to_string()
    } else {
        out
    }
}

/// Actions that mean the element does something when used. AXShowMenu and
/// AXScrollToVisible alone do not: many plain texts and groups offer them.
pub(crate) const MEANINGFUL_ACTIONS: &[&str] = &[
    "AXPress",
    "AXConfirm",
    "AXPick",
    "AXOpen",
    "AXIncrement",
    "AXDecrement",
];

pub(crate) fn has_meaningful_action(actions: &[String]) -> bool {
    actions
        .iter()
        .any(|a| MEANINGFUL_ACTIONS.contains(&a.as_str()))
}

/// Controls an agent acts on.
pub(crate) fn is_control_role(ax_role: &str) -> bool {
    matches!(
        ax_role,
        "AXButton"
            | "AXRadioButton"
            | "AXCheckBox"
            | "AXPopUpButton"
            | "AXMenuButton"
            | "AXComboBox"
            | "AXTextField"
            | "AXTextArea"
            | "AXSlider"
            | "AXIncrementor"
            | "AXDateField"
            | "AXTimeField"
            | "AXColorWell"
            | "AXDisclosureTriangle"
            | "AXLink"
            | "AXMenuItem"
            | "AXMenuBarItem"
            | "AXRow"
            | "AXCell"
    )
}

/// Containers that are hoisted through when they carry no name and no action.
pub(crate) fn is_anonymous_container_role(ax_role: &str) -> bool {
    matches!(
        ax_role,
        "AXGroup" | "AXSplitGroup" | "AXScrollArea" | "AXLayoutArea" | "AXUnknown"
    )
}

/// Dialog-like containers that are always listed and block the rest of a window.
pub(crate) fn is_dialog_role(ax_role: &str, sub: Option<&str>) -> bool {
    ax_role == role::AXSheet
        || ax_role == role::AXPopover
        || (ax_role == role::AXWindow
            && matches!(sub, Some(subrole::AXDialog) | Some(subrole::AXSystemDialog)))
}

/// Containers worth a ref even without actions: reading one part with
/// `ref_id` or `mac_get_text` needs a handle on it.
pub(crate) fn is_ref_container(ax_role: &str) -> bool {
    matches!(
        ax_role,
        "AXSheet"
            | "AXPopover"
            | "AXWebArea"
            | "AXTable"
            | "AXOutline"
            | "AXList"
            | "AXBrowser"
            | "AXTabGroup"
            | "AXRadioGroup"
    )
}

/// Layout noise dropped by the auto and interactive filters (kept by `all`).
pub(crate) fn is_noise(ax_role: &str, sub: Option<&str>) -> bool {
    matches!(
        ax_role,
        "AXScrollBar" | "AXGrowArea" | "AXValueIndicator" | "AXMatte" | "AXSplitter"
    ) || matches!(
        sub,
        Some("AXCloseButton")
            | Some("AXMinimizeButton")
            | Some("AXZoomButton")
            | Some("AXFullScreenButton")
    )
}

/// Roles a person types into: a click on one focuses it.
pub(crate) fn is_text_entry(ax_role: &str) -> bool {
    matches!(ax_role, "AXTextField" | "AXTextArea" | "AXComboBox")
}

/// Roles whose value is an on, off or mixed state.
pub(crate) fn is_toggle(ax_role: &str) -> bool {
    matches!(ax_role, "AXCheckBox" | "AXRadioButton")
}

/// Cuts `s` to `max` characters, adding `...(N chars)` with the full length.
pub(crate) fn cut_value(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    format!("{}...({} chars)", head.trim_end(), thousands(n))
}

/// `1204` becomes `1,204`.
pub(crate) fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// One line of text: newlines and tabs become spaces, quotes are escaped.
pub(crate) fn one_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !space && !out.is_empty() {
                out.push(' ');
            }
            space = true;
            continue;
        }
        space = false;
        if c == '"' {
            out.push('\\');
        }
        out.push(c);
    }
    out.trim_end().to_string()
}

/// A quoted, one-line, cut string: `"Dear Sam...(1,204 chars)"`.
pub(crate) fn quoted(s: &str, max: usize) -> String {
    format!("\"{}\"", cut_value(&one_line(s), max))
}

/// A quoted string kept exactly (spaces included), with quotes, newlines
/// and tabs escaped, cut at `max` characters: for text an agent typed.
pub(crate) fn quoted_exact(s: &str, max: usize) -> String {
    let mut esc = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => esc.push_str("\\\""),
            '\n' => esc.push_str("\\n"),
            '\t' => esc.push_str("\\t"),
            '\r' => esc.push_str("\\r"),
            c => esc.push(c),
        }
    }
    format!("\"{}\"", cut_value(&esc, max))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_come_from_our_table() {
        assert_eq!(role_word("AXButton", None, None), "button");
        assert_eq!(
            role_word("AXTextField", Some("AXSecureTextField"), None),
            "password field"
        );
        assert_eq!(role_word("AXCheckBox", Some("AXSwitch"), None), "switch");
        assert_eq!(role_word("AXWindow", Some("AXDialog"), None), "dialog");
        assert_eq!(
            role_word("AXWindow", Some("AXStandardWindow"), None),
            "window"
        );
        assert_eq!(role_word("AXPopUpButton", None, None), "pop up button");
        assert_eq!(role_word("AXStaticText", None, None), "text");
        // Unknown roles fall back to the description, then to split words.
        assert_eq!(
            role_word("AXFancyThing", None, Some("Fancy Thing")),
            "fancy thing"
        );
        assert_eq!(role_word("AXFancyThing", None, None), "fancy thing");
        // An unknown subrole does not hide the role.
        assert_eq!(role_word("AXButton", Some("AXWhatever"), None), "button");
    }

    #[test]
    fn values_are_cut_with_their_length() {
        assert_eq!(cut_value("short", 80), "short");
        let long = "x".repeat(1204);
        let cut = cut_value(&long, 80);
        assert!(cut.ends_with("...(1,204 chars)"));
        assert_eq!(cut.chars().filter(|c| *c == 'x').count(), 80);
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(thousands(12), "12");
        assert_eq!(one_line("a\n b\t\"c\""), "a b \\\"c\\\"");
        assert_eq!(quoted("Save", 80), "\"Save\"");
        assert_eq!(quoted_exact(" a\n\"b\" ", 80), "\" a\\n\\\"b\\\" \"");
    }
}
