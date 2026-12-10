//! Hit-testing (package 2): `Component.GetAccessibleAtPoint` with the WINDOW
//! coordinate type. A global point cannot be answered on Wayland, so
//! `element_at` answers `IllegalArgument` and the engine uses
//! `element_at_in`.
//!
//! Toolkits answer with the direct child under the point (GTK) or the
//! deepest one (Gecko), so the search goes down until no deeper child
//! answers.

use fm_ax_api::AxErr;
use zbus::zvariant::OwnedObjectPath;

use crate::act::{self, COMPONENT, COORD_WINDOW};
use crate::{Conn, El};

/// How deep the search goes at most (a cycle guard).
const MAX_DEPTH: usize = 64;

pub fn element_at(_c: &Conn, _app: &El, _x: f64, _y: f64) -> Result<Option<El>, AxErr> {
    Err(AxErr::IllegalArgument)
}

/// The deepest element of `window` at `x`, `y` measured from the window's
/// top-left; `None` when nothing in the window is there.
pub fn element_at_in(
    c: &Conn,
    _app: &El,
    window: &El,
    x: f64,
    y: f64,
) -> Result<Option<El>, AxErr> {
    if !x.is_finite() || !y.is_finite() {
        return Err(AxErr::IllegalArgument);
    }
    let (px, py) = (x.floor() as i32, y.floor() as i32);
    let mut cur = window.clone();
    let mut found = None;
    for _ in 0..MAX_DEPTH {
        if !act::has_interface(c, &cur, COMPONENT)? {
            break;
        }
        let (bus, path): (String, OwnedObjectPath) = act::call(
            c,
            &cur,
            COMPONENT,
            "GetAccessibleAtPoint",
            &(px, py, COORD_WINDOW),
        )?;
        match act::el_from_ref(&cur, &bus, &path) {
            Some(next) if next != cur => {
                found = Some(next.clone());
                cur = next;
            }
            _ => break,
        }
    }
    Ok(found)
}
