//! Mouse input as data (DESIGN 8.1 ladder step 3, M3): the events a
//! coordinate click, drag, scroll or hover becomes. The live platform turns
//! them into CGEvents posted to one pid (fm-ax-live `cgmouse.rs`, never the
//! global stream, so the real cursor does not move); FakePlatform records
//! them.

use crate::input::Modifiers;

/// What a mouse event does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseKind {
    Down,
    Up,
    /// The pointer moves with no button held (hover).
    Moved,
    /// The pointer moves with the button held (a drag).
    Dragged,
    /// A scroll wheel turn by [`MouseEvent::wheel`].
    Scroll,
}

/// Which button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MouseButton {
    #[default]
    Left,
    Right,
}

/// One mouse event for one process.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MouseEvent {
    pub kind: MouseKind,
    pub button: MouseButton,
    /// Where, in global top-left points.
    pub x: f64,
    pub y: f64,
    /// The click count the event carries (1, 2 for the second click of a
    /// double click, 3 for a triple click); 0 for moves and scrolls.
    pub clicks: u32,
    /// Modifier flags the event carries (the user's real modifiers never
    /// mix in).
    pub mods: Modifiers,
    /// The window under the pointer (its `CgWindow::id`), set in the
    /// public window-under-pointer event fields so the app routes the event
    /// to that window although the real cursor is elsewhere.
    pub window: Option<u32>,
    /// Wheel lines for [`MouseKind::Scroll`]: vertical (positive scrolls
    /// up) and horizontal (positive scrolls left).
    pub wheel: (i32, i32),
}

impl MouseEvent {
    /// An event of `kind` at `x`, `y` with the left button and nothing else.
    pub fn at(kind: MouseKind, x: f64, y: f64) -> MouseEvent {
        MouseEvent {
            kind,
            button: MouseButton::Left,
            x,
            y,
            clicks: 0,
            mods: Modifiers::default(),
            window: None,
            wheel: (0, 0),
        }
    }
}

/// The text of [`crate::Platform::post_mouse`]'s default.
pub const NO_MOUSE_POSTING: &str = "pid-targeted mouse events are not available";
