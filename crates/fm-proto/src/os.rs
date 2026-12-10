//! What differs by operating system, in one place (LINUX-VIABILITY 4.4 and
//! 4.5): the product name, the tool name prefix and the word for an app's
//! identity. Paths live in [`crate::paths`], which reads [`Os`] too.
//!
//! The tool table keeps its `mac_*` names on every system: they are the
//! engine's internal names, used in the audit and in `ToolCall::name`. What
//! an agent sees is decided here. On the Mac the listed prefix is `mac_` (so
//! nothing changes) and `desktop_*` is accepted as an unlisted alias; on
//! Linux the listed prefix becomes `desktop_` and `mac_*` is the alias, so
//! one skill, eval or batch script runs on both.

use crate::tools::SHIPPED;

/// The operating systems Familiar is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Os {
    Mac,
    Linux,
}

impl Os {
    /// The system this binary was built for. Anything that is not macOS is
    /// treated as Linux (the only other target planned).
    #[cfg(target_os = "macos")]
    pub const CURRENT: Os = Os::Mac;
    #[cfg(not(target_os = "macos"))]
    pub const CURRENT: Os = Os::Linux;

    /// The product name used in messages: "Familiar for Mac".
    pub const fn product(self) -> &'static str {
        match self {
            Os::Mac => "Familiar for Mac",
            Os::Linux => "Familiar for Linux",
        }
    }

    /// The prefix of the tool names `tools/list` shows.
    pub const fn listed_prefix(self) -> &'static str {
        match self {
            Os::Mac => "mac_",
            Os::Linux => "desktop_",
        }
    }

    /// The other prefix: accepted in calls, never listed.
    pub const fn alias_prefix(self) -> &'static str {
        match self {
            Os::Mac => "desktop_",
            Os::Linux => "mac_",
        }
    }

    /// The settings app whose panes are judged one by one: "System
    /// Settings" on the Mac, GNOME's "Settings" on Linux.
    pub const fn settings_app(self) -> &'static str {
        match self {
            Os::Mac => "System Settings",
            Os::Linux => "Settings",
        }
    }

    /// What one page of the settings app is called ("pane", GNOME's "panel"),
    /// and a harmless one to name as an example.
    pub const fn settings_page(self) -> (&'static str, &'static str) {
        match self {
            Os::Mac => ("pane", "General"),
            Os::Linux => ("panel", "Appearance"),
        }
    }

    /// The machine as a sentence names it: "the Mac", "the computer".
    pub const fn machine(self) -> &'static str {
        match self {
            Os::Mac => "the Mac",
            Os::Linux => "the computer",
        }
    }

    /// What brings windows forward, as a sentence names it: "macOS", or
    /// "the desktop" on Linux (the compositor and the window manager).
    pub const fn system(self) -> &'static str {
        match self {
            Os::Mac => "macOS",
            Os::Linux => "the desktop",
        }
    }

    /// The helper binary agents and people run: `familiar-mac`, or
    /// `familiar-desktop` on Linux (DECISIONS 26).
    pub const fn helper(self) -> &'static str {
        match self {
            Os::Mac => "familiar-mac",
            Os::Linux => "familiar-desktop",
        }
    }

    /// The long-running process that holds the backend: the menu bar app on
    /// the Mac, the daemon on Linux (crate fm-linux).
    pub const fn app_executable(self) -> &'static str {
        match self {
            Os::Mac => "familiar-mac-app",
            Os::Linux => "familiar-desktop-app",
        }
    }

    /// What an app's identity is called: a bundle id on the Mac, the
    /// desktop entry id (for example `org.gnome.TextEditor`) on Linux.
    /// `RunningApp::bundle_id` keeps its name and holds either.
    pub const fn app_id_word(self) -> &'static str {
        match self {
            Os::Mac => "bundle id",
            Os::Linux => "app id",
        }
    }
}

/// The product name on this system.
pub const PRODUCT: &str = Os::CURRENT.product();

/// The helper binary's name on this system.
pub const HELPER: &str = Os::CURRENT.helper();

/// The listed tool name prefix on this system.
pub const TOOL_PREFIX: &str = Os::CURRENT.listed_prefix();

/// The prefix of the names in the tool table, on every system.
pub const TABLE_PREFIX: &str = "mac_";

/// The name an agent sees for a tool, from its name without prefix:
/// `tool("read")` is `mac_read` on the Mac. Result and next-step text that
/// names a tool should go through this (or [`listed_tool`]), so the Linux
/// build can say `desktop_read`.
pub fn tool(base: &str) -> String {
    format!("{TOOL_PREFIX}{base}")
}

/// The listed name of a table name on `os`: `mac_read` stays `mac_read` on
/// the Mac and becomes `desktop_read` on Linux. A name outside the table
/// prefix is returned as is.
pub fn listed_tool_on(os: Os, table_name: &str) -> String {
    match table_name.strip_prefix(TABLE_PREFIX) {
        Some(base) => format!("{}{base}", os.listed_prefix()),
        None => table_name.to_string(),
    }
}

/// [`listed_tool_on`] for this system.
pub fn listed_tool(table_name: &str) -> String {
    listed_tool_on(Os::CURRENT, table_name)
}

/// The table name (`mac_*`) of a name a client sent, when it names a
/// shipped tool under either prefix: `desktop_read` and `mac_read` both
/// give `mac_read`. `None` for anything else.
pub fn canonical_tool(name: &str) -> Option<&'static str> {
    let base = [Os::Mac.listed_prefix(), Os::Linux.listed_prefix()]
        .iter()
        .find_map(|p| name.strip_prefix(p))?;
    SHIPPED
        .iter()
        .copied()
        .find(|t| t.strip_prefix(TABLE_PREFIX) == Some(base))
}

/// Text Familiar wrote (tool descriptions, the instructions, catalogue next
/// steps, engine notes) as `os` should show it: on Linux every shipped
/// `mac_*` tool name becomes its listed `desktop_*` name, "Familiar for Mac"
/// becomes the product name and the `familiar-mac` command becomes
/// `familiar-desktop`. On the Mac the text comes back unchanged (borrowed).
/// Only for Familiar's own text: never run app content (titles, values,
/// file names) through it.
pub fn localize_on(os: Os, text: &str) -> std::borrow::Cow<'_, str> {
    if os == Os::Mac || !(text.contains("mac") || text.contains("Mac")) {
        return std::borrow::Cow::Borrowed(text);
    }
    let text = text.replace(Os::Mac.product(), os.product());
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    // "the Mac" (unlock the Mac, the Mac's screen): the system's word.
    let text = {
        let mut out = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(i) = rest.find("the Mac") {
            let (before, at) = rest.split_at(i);
            out.push_str(before);
            let tail = &at["the Mac".len()..];
            let prev_word = before.chars().last().is_some_and(word);
            if prev_word || tail.chars().next().is_some_and(word) {
                out.push_str("the Mac");
            } else {
                out.push_str(os.machine());
            }
            rest = tail;
        }
        out.push_str(rest);
        out
    };
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text.as_str();
    while let Some(i) = rest
        .find("mac_")
        .into_iter()
        .chain(rest.find("familiar-mac"))
        .min()
    {
        let (before, at) = rest.split_at(i);
        out.push_str(before);
        let prev_is_word = out.chars().last().is_some_and(|c| word(c) || c == '-');
        if let Some(tail) = at.strip_prefix("familiar-mac") {
            let next = tail.chars().next();
            if !prev_is_word && !next.is_some_and(|c| word(c) || matches!(c, '-' | '/' | '.')) {
                out.push_str(os.helper());
            } else {
                out.push_str("familiar-mac");
            }
            rest = tail;
            continue;
        }
        let end = at.find(|c: char| !word(c)).unwrap_or(at.len());
        let token = &at[..end];
        if !prev_is_word && SHIPPED.contains(&token) {
            out.push_str(&listed_tool_on(os, token));
        } else {
            out.push_str(token);
        }
        rest = &at[end..];
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

/// [`localize_on`] for this system.
pub fn localize(text: &str) -> std::borrow::Cow<'_, str> {
    localize_on(Os::CURRENT, text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::TOOLS;

    #[test]
    fn the_mac_lists_mac_names_and_accepts_desktop_ones() {
        assert_eq!(Os::Mac.listed_prefix(), "mac_");
        assert_eq!(Os::Mac.alias_prefix(), "desktop_");
        assert_eq!(Os::Mac.product(), "Familiar for Mac");
        assert_eq!(Os::Mac.helper(), crate::paths::HELPER_NAME);
        assert_eq!(Os::Mac.app_executable(), crate::paths::APP_EXECUTABLE);
        for t in TOOLS {
            assert!(t.name.starts_with(TABLE_PREFIX), "{}", t.name);
            // On the Mac the listed name is the table name, unchanged.
            assert_eq!(listed_tool_on(Os::Mac, t.name), t.name);
            let base = &t.name[TABLE_PREFIX.len()..];
            assert_eq!(canonical_tool(t.name), Some(t.name));
            assert_eq!(canonical_tool(&format!("desktop_{base}")), Some(t.name));
        }
    }

    #[test]
    fn the_mac_as_a_machine_is_the_computer_on_linux() {
        assert_eq!(
            localize_on(Os::Linux, "ask the user to unlock the Mac, then call again"),
            "ask the user to unlock the computer, then call again"
        );
        assert_eq!(
            localize_on(Os::Linux, "the Mac's screen is locked"),
            "the computer's screen is locked"
        );
        // Not inside other words, and never on the Mac.
        assert_eq!(
            localize_on(Os::Linux, "the Macintosh HD"),
            "the Macintosh HD"
        );
        assert_eq!(localize_on(Os::Mac, "unlock the Mac"), "unlock the Mac");
    }

    #[test]
    fn linux_lists_desktop_names_and_accepts_mac_ones() {
        assert_eq!(Os::Linux.listed_prefix(), "desktop_");
        assert_eq!(Os::Linux.alias_prefix(), "mac_");
        assert_eq!(Os::Linux.product(), "Familiar for Linux");
        assert_eq!(Os::Linux.app_id_word(), "app id");
        assert_eq!(Os::Linux.helper(), "familiar-desktop");
        assert_eq!(Os::Linux.app_executable(), "familiar-desktop-app");
        assert_eq!(listed_tool_on(Os::Linux, "mac_read"), "desktop_read");
        assert_eq!(listed_tool_on(Os::Linux, "familiar_x"), "familiar_x");
    }

    #[test]
    fn localize_names_listed_tools_and_the_product_on_linux_only() {
        let t = "Call mac_read or mac_menu_list; Familiar for Mac says run `familiar-mac doctor`.";
        assert_eq!(localize_on(Os::Mac, t), t);
        assert!(matches!(
            localize_on(Os::Mac, t),
            std::borrow::Cow::Borrowed(_)
        ));
        assert_eq!(
            localize_on(Os::Linux, t),
            "Call desktop_read or desktop_menu_list; Familiar for Linux says run `familiar-desktop doctor`."
        );
        // Not a shipped tool, inside a word, or part of another name: unchanged.
        for keep in [
            "mac_explode",
            "imac_read",
            "x_mac_read",
            "familiar-mac-app",
            "familiar-mac.sock",
            "~/.config/familiar/mac/",
            "FAMILIAR_MAC_TOOLS",
        ] {
            assert_eq!(localize_on(Os::Linux, keep), keep);
        }
        assert_eq!(
            localize_on(Os::Linux, "(mac_press, mac_type)"),
            "(desktop_press, desktop_type)"
        );
    }

    #[test]
    fn unknown_names_have_no_canonical_tool() {
        for n in [
            "mac_explode",
            "desktop_explode",
            "read",
            "",
            "mac_",
            "desktop_",
            "windows_read",
        ] {
            assert_eq!(canonical_tool(n), None, "{n}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn this_build_is_the_mac_one() {
        assert_eq!(Os::CURRENT, Os::Mac);
        assert_eq!(PRODUCT, "Familiar for Mac");
        assert_eq!(TOOL_PREFIX, "mac_");
        assert_eq!(HELPER, "familiar-mac");
        assert_eq!(tool("read"), "mac_read");
        assert_eq!(listed_tool("mac_press"), "mac_press");
    }
}
