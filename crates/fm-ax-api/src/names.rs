//! AX attribute, action, role, subrole and notification names. They are C
//! macros in Apple's headers, so objc2 does not export them; this is our own
//! table. The live backend turns them into cached CFStrings; FakeAx uses the
//! same constants, so a typo cannot hide in unit tests. The constants keep
//! Apple's spelling so they read and grep like the headers.

macro_rules! names {
    ($list:ident: $($name:ident),* $(,)?) => {
        $(
            #[allow(non_upper_case_globals)]
            pub const $name: &str = stringify!($name);
        )*
        /// Every name in this group.
        pub const $list: &[&str] = &[$($name),*];
    };
}

/// Attributes.
pub mod attr {
    names!(ALL:
        AXRole, AXSubrole, AXRoleDescription, AXTitle, AXDescription, AXValue,
        AXValueDescription, AXHelp, AXPlaceholderValue, AXIdentifier, AXEnabled,
        AXFocused, AXSelected, AXExpanded, AXPosition, AXSize, AXFrame,
        AXChildren, AXVisibleChildren, AXSelectedChildren, AXParent, AXWindow,
        AXTopLevelUIElement, AXTitleUIElement, AXWindows, AXMainWindow,
        AXFocusedWindow, AXFocusedUIElement, AXFocusedApplication, AXMenuBar,
        AXExtrasMenuBar, AXFrontmost, AXHidden, AXMain, AXMinimized, AXModal,
        AXDefaultButton, AXCancelButton, AXCloseButton, AXMinimizeButton,
        AXZoomButton, AXFullScreenButton, AXSelectedText, AXSelectedTextRange,
        AXSelectedTextRanges, AXNumberOfCharacters, AXVisibleCharacterRange,
        AXInsertionPointLineNumber, AXMinValue, AXMaxValue, AXValueIncrement,
        AXURL, AXDocument, AXRows, AXColumns, AXVisibleRows, AXSelectedRows,
        AXDisclosing, AXDisclosureLevel, AXIndex, AXMenuItemCmdChar,
        AXMenuItemCmdVirtualKey, AXMenuItemCmdGlyph, AXMenuItemCmdModifiers,
        AXMenuItemMarkChar, AXMenuItemPrimaryUIElement, AXManualAccessibility,
        AXEnhancedUserInterface, AXEdited, AXTabs, AXContents, AXOrientation,
        AXFullScreen,
    );
}

/// Parameterized attributes.
pub mod param {
    names!(ALL:
        AXStringForRange, AXAttributedStringForRange, AXBoundsForRange,
        AXRangeForLine, AXLineForIndex, AXRangeForPosition,
    );
}

/// Actions.
pub mod action {
    names!(ALL:
        AXPress, AXConfirm, AXCancel, AXPick, AXOpen, AXShowMenu, AXIncrement,
        AXDecrement, AXScrollToVisible, AXRaise, AXShowAlternateUI,
        AXShowDefaultUI,
    );
}

/// Roles.
pub mod role {
    names!(ALL:
        AXApplication, AXSystemWide, AXWindow, AXSheet, AXDrawer, AXPopover,
        AXButton, AXRadioButton, AXRadioGroup, AXCheckBox, AXPopUpButton,
        AXMenuButton, AXComboBox, AXTextField, AXTextArea, AXStaticText,
        AXSlider, AXIncrementor, AXDateField, AXTimeField, AXColorWell,
        AXDisclosureTriangle, AXGroup, AXSplitGroup, AXSplitter, AXScrollArea,
        AXScrollBar, AXLayoutArea, AXLayoutItem, AXUnknown, AXToolbar,
        AXTabGroup, AXTable, AXOutline, AXBrowser, AXList, AXRow, AXColumn,
        AXCell, AXGrid, AXMenuBar, AXMenuBarItem, AXMenu, AXMenuItem, AXImage,
        AXLink, AXHeading, AXWebArea, AXProgressIndicator, AXBusyIndicator,
        AXLevelIndicator, AXValueIndicator, AXRelevanceIndicator, AXHelpTag,
        AXMatte, AXRuler, AXRulerMarker, AXGrowArea, AXHandle,
    );
}

/// Subroles.
pub mod subrole {
    names!(ALL:
        AXSecureTextField, AXSearchField, AXStandardWindow, AXDialog,
        AXSystemDialog, AXFloatingWindow, AXSystemFloatingWindow,
        AXCloseButton, AXMinimizeButton, AXZoomButton, AXFullScreenButton,
        AXToolbarButton, AXSwitch, AXToggle, AXTabButton, AXSortButton,
        AXOutlineRow, AXTableRow, AXContentList, AXDefinitionList,
        AXDecrementArrow, AXIncrementArrow, AXDecrementPage, AXIncrementPage,
        AXTextAttachment, AXTextLink, AXTimeline, AXRatingIndicator,
        AXApplicationDockItem, AXDocumentDockItem, AXUnknown,
    );
}

/// Notifications (observers arrive in M2).
pub mod notification {
    names!(ALL:
        AXFocusedUIElementChanged, AXFocusedWindowChanged, AXMainWindowChanged,
        AXValueChanged, AXUIElementDestroyed, AXCreated, AXWindowCreated,
        AXWindowMoved, AXWindowResized, AXWindowMiniaturized,
        AXWindowDeminiaturized, AXTitleChanged, AXSheetCreated, AXDrawerCreated,
        AXLayoutChanged, AXResized, AXMoved, AXMenuOpened, AXMenuClosed,
        AXMenuItemSelected, AXSelectedTextChanged, AXSelectedChildrenChanged,
        AXSelectedRowsChanged, AXRowCountChanged, AXApplicationActivated,
        AXApplicationDeactivated, AXApplicationHidden, AXApplicationShown,
        AXAnnouncementRequested,
    );
}

/// Finds the `&'static str` for a name that arrived as a `String` (from a
/// snapshot or a live attribute list), so it can be passed to the traits.
pub fn intern(name: &str) -> Option<&'static str> {
    [
        attr::ALL,
        param::ALL,
        action::ALL,
        role::ALL,
        subrole::ALL,
        notification::ALL,
    ]
    .into_iter()
    .flat_map(|l| l.iter())
    .find(|n| **n == name)
    .copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn names_are_unique_within_groups_and_start_with_ax() {
        for group in [
            attr::ALL,
            param::ALL,
            action::ALL,
            role::ALL,
            subrole::ALL,
            notification::ALL,
        ] {
            let mut seen = HashSet::new();
            for n in group {
                assert!(n.starts_with("AX"), "{n}");
                assert!(
                    n.len() > 2 && n.bytes().all(|b| b.is_ascii_alphanumeric()),
                    "{n}"
                );
                assert!(seen.insert(*n), "{n} twice");
            }
        }
    }

    #[test]
    fn constants_equal_their_names() {
        assert_eq!(attr::AXRole, "AXRole");
        assert_eq!(action::AXPress, "AXPress");
        assert_eq!(subrole::AXSecureTextField, "AXSecureTextField");
        assert_eq!(notification::AXValueChanged, "AXValueChanged");
        assert_eq!(intern("AXTitle"), Some(attr::AXTitle));
        assert_eq!(intern("AXNotAThing"), None);
    }
}
