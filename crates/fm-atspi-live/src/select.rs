//! Selection (package 2): `Selection.SelectChild` on the container for rows
//! and list items. GTK4 list rows can be selected but not activated
//! (LINUX-SPIKES spike 2 finding 4): they list no `click` or `activate`, so
//! "open this row" finds no AT-SPI action and answers `ActionUnsupported`;
//! the app action that does it (`win.go-home`, Settings `launch-panel`) is
//! reached through [`crate::gtk_actions`], never a silent success.
//!
//! Settings showed that `SelectChild` can select a different row than the
//! one asked for and still answer true, so the engine reads every
//! selection back (`AXSelected`) and calls one that did not happen
//! unverifiable.

use fm_ax_api::AxErr;

use crate::act::{self, SELECTION};
use crate::{Conn, El};

/// The container of `child` that implements `Selection` (its parent), and
/// the child's index in it; `None` when the parent selects nothing.
pub(crate) fn container_of(c: &Conn, child: &El) -> Result<Option<(El, i32)>, AxErr> {
    let Some(parent) = act::parent(c, child)? else {
        return Ok(None);
    };
    if !act::has_interface(c, &parent, SELECTION)? {
        return Ok(None);
    }
    let index = act::index_in_parent(c, child)?;
    if index < 0 {
        return Ok(None);
    }
    Ok(Some((parent, index)))
}

/// Selects `child` in its container.
pub fn select_child(c: &Conn, child: &El) -> Result<(), AxErr> {
    let (parent, index) = container_of(c, child)?.ok_or(AxErr::AttributeUnsupported)?;
    select_index(c, &parent, index)
}

/// Takes `child` out of its container's selection.
pub fn deselect_child(c: &Conn, child: &El) -> Result<(), AxErr> {
    let (parent, index) = container_of(c, child)?.ok_or(AxErr::AttributeUnsupported)?;
    let ok: bool = act::call(c, &parent, SELECTION, "DeselectChild", &(index,))?;
    if ok {
        Ok(())
    } else {
        Err(AxErr::AttributeUnsupported)
    }
}

/// Makes `kids` the whole selection of `container` (`AXSelectedChildren`,
/// `AXSelectedRows`): cleared, then each child selected and read back.
pub fn select_only(c: &Conn, container: &El, kids: &[El]) -> Result<(), AxErr> {
    if !act::has_interface(c, container, SELECTION)? {
        return Err(AxErr::AttributeUnsupported);
    }
    let mut indexes = Vec::with_capacity(kids.len());
    for k in kids {
        if act::parent(c, k)?.as_ref() != Some(container) {
            return Err(AxErr::IllegalArgument);
        }
        indexes.push(act::index_in_parent(c, k)?);
    }
    // Some containers refuse an empty selection (a single-choice list);
    // selecting the first wanted child replaces the old one there anyway.
    let _: Result<bool, AxErr> = act::call(c, container, SELECTION, "ClearSelection", &());
    for i in indexes {
        select_index(c, container, i)?;
    }
    Ok(())
}

fn select_index(c: &Conn, parent: &El, index: i32) -> Result<(), AxErr> {
    let ok: bool = act::call(c, parent, SELECTION, "SelectChild", &(index,))?;
    if !ok {
        return Err(AxErr::AttributeUnsupported);
    }
    // Said yes: the engine reads `AXSelected` back and calls a selection
    // that did not happen unverifiable.
    Ok(())
}
