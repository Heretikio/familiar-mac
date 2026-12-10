//! AT-SPI role (plus states) to the AX role and subrole words the engine
//! already shapes (package 1), for example `push button` to `AXButton`,
//! `password text` to `AXTextField` with `AXSecureTextField`, `frame`,
//! `dialog` and GTK4's top-level `filler` to `AXWindow`. Package 2 keys its
//! action table on the words this returns.
//!
//! [`ax_role`] is the plain table (LINUX-VIABILITY 4.3); [`ax_role_in`]
//! adds what depends on the element's place and states:
//!
//! - **Top-level windows.** A direct child of the application is a window
//!   whatever its role (GTK 4.22 top-levels are `filler`, LINUX-SPIKES
//!   spike 2 finding 1): `AXWindow`, subrole `AXDialog` for dialog-like
//!   roles, else `AXStandardWindow`.
//! - **Text.** `text` and `paragraph` are a text area when editable and
//!   multi-line, a text field when editable otherwise, and static
//!   text when not editable. `terminal` stays a text area (its text reads).
//! - **Combo boxes.** An editable one is `AXComboBox`, else
//!   `AXPopUpButton` (GTK4's drop-down).
//! - **Menus in a menu bar** are `AXMenuBarItem` (LibreOffice).
//!
//! Names are accepted in both spellings in use: libatspi's `GetRoleName`
//! (`push button`) and the atspi crate's [`atspi::Role::name`] (`button`).

use atspi::{State, StateSet};
use fm_ax_api::names::{role as r, subrole as s};

/// An AX role and optional subrole.
pub type AxRole = (&'static str, Option<&'static str>);

/// The AX role and optional subrole for an AT-SPI role name (as
/// `GetRoleName` returns it, for example "push button"). `None` for a role
/// with no AX counterpart (the engine then shows it as unknown).
pub fn ax_role(atspi_role: &str) -> Option<AxRole> {
    let plain = |role: &'static str| Some((role, None));
    match atspi_role {
        "application" => plain(r::AXApplication),

        // Windows.
        "frame" | "window" => Some((r::AXWindow, Some(s::AXStandardWindow))),
        "dialog" => Some((r::AXWindow, Some(s::AXDialog))),
        "alert" => Some((r::AXGroup, None)),
        "input method window" => Some((r::AXWindow, Some(s::AXFloatingWindow))),

        // Buttons and toggles.
        "push button" | "button" => plain(r::AXButton),
        "push button menu" => plain(r::AXMenuButton),
        "toggle button" => Some((r::AXCheckBox, Some(s::AXToggle))),
        "switch" => Some((r::AXCheckBox, Some(s::AXSwitch))),
        "check box" => plain(r::AXCheckBox),
        "radio button" => plain(r::AXRadioButton),
        "combo box" => plain(r::AXPopUpButton),
        "autocomplete" => plain(r::AXComboBox),
        "arrow" => plain(r::AXButton),

        // Text.
        "entry" | "editbar" => plain(r::AXTextField),
        "password text" => Some((r::AXTextField, Some(s::AXSecureTextField))),
        "text" | "terminal" => plain(r::AXTextArea),
        "label" | "static" | "caption" | "accelerator label" | "paragraph" | "description term"
        | "description value" | "mark" | "subscript" | "superscript" | "content deletion"
        | "content insertion" | "suggestion" | "math fraction" | "math root" => {
            plain(r::AXStaticText)
        }
        "heading" => plain(r::AXHeading),
        "link" => plain(r::AXLink),

        // Values.
        "slider" | "dial" => plain(r::AXSlider),
        "spin button" => plain(r::AXIncrementor),
        "progress bar" => plain(r::AXProgressIndicator),
        "level bar" => plain(r::AXLevelIndicator),
        "rating" => Some((r::AXLevelIndicator, Some(s::AXRatingIndicator))),
        "scroll bar" => plain(r::AXScrollBar),
        "date editor" => plain(r::AXDateField),
        "ruler" => plain(r::AXRuler),

        // Containers.
        "scroll pane" | "viewport" => plain(r::AXScrollArea),
        "split pane" => plain(r::AXSplitGroup),
        "tool bar" => plain(r::AXToolbar),
        "page tab list" => plain(r::AXTabGroup),
        "page tab" => Some((r::AXRadioButton, Some(s::AXTabButton))),
        "filler"
        | "panel"
        | "grouping"
        | "section"
        | "form"
        | "landmark"
        | "article"
        | "block quote"
        | "html container"
        | "layered pane"
        | "root pane"
        | "glass pane"
        | "option pane"
        | "internal frame"
        | "embedded"
        | "status bar"
        | "info bar"
        | "notification"
        | "log"
        | "marquee"
        | "timer"
        | "definition"
        | "footnote"
        | "comment"
        | "header"
        | "footer"
        | "title bar"
        | "directory pane"
        | "file chooser"
        | "font chooser"
        | "color chooser"
        | "calendar"
        | "canvas"
        | "drawing area"
        | "chart"
        | "audio"
        | "video"
        | "math"
        | "page"
        | "description list"
        | "desktop frame"
        | "document frame"
        | "document text"
        | "document spreadsheet"
        | "document presentation"
        | "document email" => plain(r::AXGroup),
        "document web" => plain(r::AXWebArea),

        // Lists, tables and trees.
        "list" | "list box" => plain(r::AXList),
        "list item" | "table row" => plain(r::AXRow),
        "tree item" => Some((r::AXRow, Some(s::AXOutlineRow))),
        "table" | "tree table" => plain(r::AXTable),
        "tree" => plain(r::AXOutline),
        "table cell"
        | "column header"
        | "row header"
        | "table column header"
        | "table row header" => plain(r::AXCell),

        // Menus.
        "menu bar" => plain(r::AXMenuBar),
        "menu" | "popup menu" => plain(r::AXMenu),
        "menu item" | "check menu item" | "radio menu item" | "tearoff menu item" => {
            plain(r::AXMenuItem)
        }

        // Pictures.
        "image" | "icon" | "desktop icon" | "image map" | "animation" => plain(r::AXImage),
        "tool tip" => plain(r::AXHelpTag),

        _ => None,
    }
}

/// AT-SPI roles that deliberately have no AX counterpart: the engine shows
/// them as unknown (separators carry nothing an agent uses; `invalid` is
/// what GTK4's menu item label objects report, read only through
/// `labelled-by`).
pub const UNMAPPED: &[&str] = &[
    "invalid",
    "unknown",
    "extended",
    "focus traversable",
    "redundant object",
    "separator",
];

/// Roles that make a top-level window a dialog.
fn dialog_like(atspi_role: &str) -> bool {
    matches!(
        atspi_role,
        "dialog" | "alert" | "file chooser" | "font chooser" | "color chooser"
    )
}

/// Where an element sits, for [`ax_role_in`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Place {
    /// A direct child of the application.
    pub top_level: bool,
    /// The parent is a `menu bar`.
    pub in_menu_bar: bool,
}

/// The AX role and subrole of an element with AT-SPI role `atspi_role`,
/// states `states`, at `place` (see the module documentation). `None` as
/// in [`ax_role`].
pub fn ax_role_in(atspi_role: &str, states: StateSet, place: Place) -> Option<AxRole> {
    if atspi_role == "application" {
        return ax_role(atspi_role);
    }
    if place.top_level {
        let sub = if dialog_like(atspi_role) || states.contains(State::Modal) {
            s::AXDialog
        } else {
            s::AXStandardWindow
        };
        return Some((r::AXWindow, Some(sub)));
    }
    let editable = states.contains(State::Editable);
    match atspi_role {
        "text" | "paragraph" => Some(if !editable {
            (r::AXStaticText, None)
        } else if !states.contains(State::MultiLine) {
            // GTK4 entries say neither single-line nor multi-line: only
            // multi-line makes a text area.
            (r::AXTextField, None)
        } else {
            (r::AXTextArea, None)
        }),
        "combo box" if editable => Some((r::AXComboBox, None)),
        "menu" if place.in_menu_bar => Some((r::AXMenuBarItem, None)),
        other => ax_role(other),
    }
}

/// Whether elements of this AT-SPI role carry an on or off value in their
/// CHECKED state (the AX value 0 or 1, 2 when mixed).
pub fn checkable(atspi_role: &str) -> bool {
    matches!(
        atspi_role,
        "check box"
            | "toggle button"
            | "switch"
            | "radio button"
            | "check menu item"
            | "radio menu item"
    )
}

/// Whether the role is a password field: never read, never typed into
/// (LINUX-VIABILITY 4.7 fixed guard).
pub fn is_password(atspi_role: &str) -> bool {
    atspi_role == "password text"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_role_names() -> Vec<&'static str> {
        (0..=129u32)
            .filter_map(|n| atspi::Role::try_from(n).ok())
            .map(|r| r.name())
            .collect()
    }

    #[test]
    fn every_atspi_role_is_decided() {
        let names = all_role_names();
        assert!(names.len() > 120, "{}", names.len());
        for n in names {
            assert!(
                ax_role(n).is_some() || UNMAPPED.contains(&n),
                "role {n:?} has no AX mapping and is not listed as unmapped"
            );
            assert!(
                !(ax_role(n).is_some() && UNMAPPED.contains(&n)),
                "role {n:?} is both mapped and unmapped"
            );
        }
    }

    #[test]
    fn mapped_words_are_engine_names() {
        let roles = fm_ax_api::names::role::ALL;
        let subs = fm_ax_api::names::subrole::ALL;
        for n in all_role_names().into_iter().chain(["push button"]) {
            if let Some((role, sub)) = ax_role(n) {
                assert!(roles.contains(&role), "{n}: {role}");
                if let Some(sub) = sub {
                    assert!(subs.contains(&sub), "{n}: {sub}");
                }
            }
        }
    }

    #[test]
    fn the_study_table() {
        assert_eq!(ax_role("push button"), Some((r::AXButton, None)));
        assert_eq!(ax_role("button"), Some((r::AXButton, None)));
        assert_eq!(
            ax_role("password text"),
            Some((r::AXTextField, Some(s::AXSecureTextField)))
        );
        assert_eq!(
            ax_role("frame"),
            Some((r::AXWindow, Some(s::AXStandardWindow)))
        );
        assert_eq!(ax_role("dialog"), Some((r::AXWindow, Some(s::AXDialog))));
        assert_eq!(ax_role("check box"), Some((r::AXCheckBox, None)));
        assert_eq!(
            ax_role("toggle button"),
            Some((r::AXCheckBox, Some(s::AXToggle)))
        );
        assert_eq!(
            ax_role("page tab"),
            Some((r::AXRadioButton, Some(s::AXTabButton)))
        );
        assert_eq!(ax_role("menu item"), Some((r::AXMenuItem, None)));
        assert_eq!(ax_role("label"), Some((r::AXStaticText, None)));
        assert_eq!(ax_role("document web"), Some((r::AXWebArea, None)));
        assert_eq!(ax_role("separator"), None);
        assert_eq!(ax_role("invalid"), None);
        assert_eq!(ax_role("no such role"), None);
    }

    #[test]
    fn a_top_level_filler_is_a_window() {
        let top = Place {
            top_level: true,
            in_menu_bar: false,
        };
        assert_eq!(
            ax_role_in("filler", StateSet::empty(), top),
            Some((r::AXWindow, Some(s::AXStandardWindow)))
        );
        assert_eq!(
            ax_role_in("frame", StateSet::empty(), top),
            Some((r::AXWindow, Some(s::AXStandardWindow)))
        );
        assert_eq!(
            ax_role_in("dialog", StateSet::empty(), top),
            Some((r::AXWindow, Some(s::AXDialog)))
        );
        assert_eq!(
            ax_role_in("filler", StateSet::new(State::Modal), top),
            Some((r::AXWindow, Some(s::AXDialog)))
        );
        // The same filler inside a window is a group.
        assert_eq!(
            ax_role_in("filler", StateSet::empty(), Place::default()),
            Some((r::AXGroup, None))
        );
        assert_eq!(
            ax_role_in("application", StateSet::empty(), top),
            Some((r::AXApplication, None))
        );
    }

    #[test]
    fn text_depends_on_its_states() {
        let p = Place::default();
        let ed = State::Editable | State::Focusable;
        assert_eq!(
            ax_role_in("text", StateSet::new(ed | State::MultiLine), p),
            Some((r::AXTextArea, None))
        );
        assert_eq!(
            ax_role_in("text", StateSet::new(ed | State::SingleLine), p),
            Some((r::AXTextField, None))
        );
        assert_eq!(
            ax_role_in("text", StateSet::new(ed), p),
            Some((r::AXTextField, None)),
            "a GTK4 entry (editable, no line state) is a text field"
        );
        assert_eq!(
            ax_role_in("text", StateSet::empty(), p),
            Some((r::AXStaticText, None))
        );
        assert_eq!(
            ax_role_in("paragraph", StateSet::new(ed | State::MultiLine), p),
            Some((r::AXTextArea, None))
        );
        assert_eq!(
            ax_role_in("terminal", StateSet::empty(), p),
            Some((r::AXTextArea, None))
        );
        assert_eq!(
            ax_role_in("password text", StateSet::new(ed | State::SingleLine), p),
            Some((r::AXTextField, Some(s::AXSecureTextField)))
        );
    }

    #[test]
    fn combo_boxes_and_menu_bars() {
        let p = Place::default();
        assert_eq!(
            ax_role_in("combo box", StateSet::empty(), p),
            Some((r::AXPopUpButton, None))
        );
        assert_eq!(
            ax_role_in("combo box", StateSet::new(State::Editable), p),
            Some((r::AXComboBox, None))
        );
        let bar = Place {
            top_level: false,
            in_menu_bar: true,
        };
        assert_eq!(
            ax_role_in("menu", StateSet::empty(), bar),
            Some((r::AXMenuBarItem, None))
        );
        assert_eq!(
            ax_role_in("menu", StateSet::empty(), p),
            Some((r::AXMenu, None))
        );
    }

    #[test]
    fn checkable_and_password_roles() {
        assert!(checkable("check box"));
        assert!(checkable("toggle button"));
        assert!(checkable("check menu item"));
        assert!(!checkable("push button"));
        assert!(is_password("password text"));
        assert!(!is_password("entry"));
    }
}
