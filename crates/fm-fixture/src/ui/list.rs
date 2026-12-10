//! The list window: a 500-row table, an outline, and the recreating table
//! (DESIGN 15.2, 19.7 item 11).

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSOutlineView, NSScrollView, NSTableColumn, NSTableView, NSTextField, NSView,
    NSWindow,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use serde_json::json;

use super::classes::LiveDelegate;
use super::{Watched, button, keep, label, set_id, vstack, watch, with};

/// Rows of the static table.
pub const TABLE_ROWS: usize = 500;

/// The outline's parents and children.
pub const OUTLINE: &[(&str, &[&str])] = &[
    ("Fruits", &["Apple", "Banana", "Cherry"]),
    ("Vegetables", &["Carrot", "Leek"]),
    ("Grains", &["Rice", "Oats", "Barley"]),
];

#[derive(Default)]
pub struct ListState {
    /// Rows of the recreating table.
    pub live_rows: Vec<String>,
    /// How many times the recreating table was reloaded.
    pub reloads: u64,
    /// Outline items, kept alive and compared by pointer: (parent, children).
    pub outline: Vec<(Retained<NSString>, Vec<Retained<NSString>>)>,
    pub live_table: Option<Retained<NSTableView>>,
    pub table: Option<Retained<NSTableView>>,
    pub outline_view: Option<Retained<NSOutlineView>>,
}

/// Text of the static table's cells: `Invoice 1001` and `$1.00` for row 0.
pub fn static_cell(col: &str, row: usize) -> Option<String> {
    if row >= TABLE_ROWS {
        return None;
    }
    Some(match col {
        "price" => format!("${}.00", row + 1),
        _ => format!("Invoice {}", 1001 + row),
    })
}

pub fn row_count(table: &str) -> usize {
    match table {
        "list.table" => TABLE_ROWS,
        "list.live" => with(|s| s.list.live_rows.len()),
        _ => 0,
    }
}

pub fn cell_text(table: &str, col: &str, row: usize) -> Option<String> {
    match table {
        "list.table" => static_cell(col, row),
        "list.live" => with(|s| s.list.live_rows.get(row).cloned()),
        _ => None,
    }
}

/// A new view for a row of the recreating table, every time.
pub fn fresh_row_view(row: usize, mtm: MainThreadMarker) -> Retained<NSView> {
    let text = with(|s| s.list.live_rows.get(row).cloned()).unwrap_or_default();
    let f = NSTextField::labelWithString(&NSString::from_str(&text), mtm);
    set_id(&f, &format!("list.live.row{row}"));
    Retained::into_super(Retained::into_super(f))
}

pub fn outline_children(item: Option<&AnyObject>) -> usize {
    with(|s| match item {
        None => s.list.outline.len(),
        Some(i) => s
            .list
            .outline
            .iter()
            .find(|(p, _)| std::ptr::eq(&**p as *const NSString as *const AnyObject, i))
            .map(|(_, c)| c.len())
            .unwrap_or(0),
    })
}

pub fn outline_child(item: Option<&AnyObject>, index: usize) -> Retained<AnyObject> {
    let s: Retained<NSString> = with(|s| match item {
        None => s.list.outline[index].0.clone(),
        Some(i) => s
            .list
            .outline
            .iter()
            .find(|(p, _)| std::ptr::eq(&**p as *const NSString as *const AnyObject, i))
            .and_then(|(_, c)| c.get(index).cloned())
            .unwrap_or_else(|| NSString::from_str("?")),
    });
    Retained::into_super(Retained::into_super(s))
}

fn column(mtm: MainThreadMarker, id: &str, title: &str, width: f64) -> Retained<NSTableColumn> {
    let c = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &NSString::from_str(id));
    c.setTitle(&NSString::from_str(title));
    c.setWidth(width);
    c
}

fn scroller(mtm: MainThreadMarker, doc: &NSView, w: f64, h: f64) -> Retained<NSScrollView> {
    let s = NSScrollView::initWithFrame(
        NSScrollView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, h)),
    );
    s.setHasVerticalScroller(true);
    s.setDocumentView(Some(doc));
    s.setFrameSize(NSSize::new(w, h));
    // A scroll view has no height of its own, so the stack view would give
    // the first one all the room and squeeze the others to nothing (the
    // Tasks table showed one row, Groups none): hold each to its height.
    s.heightAnchor()
        .constraintEqualToConstant(h)
        .setActive(true);
    s
}

pub fn build(mtm: MainThreadMarker) -> Retained<NSWindow> {
    let win = super::window(mtm, "Fixture List", "list", 520.0, 640.0);
    let target = with(|s| s.target.clone());
    let source = ProtocolObject::from_ref(&*target);

    let table = NSTableView::new(mtm);
    set_id(&table, "list.table");
    table.setAccessibilityLabel(Some(&NSString::from_str("Invoices")));
    table.addTableColumn(&column(mtm, "item", "Item", 200.0));
    table.addTableColumn(&column(mtm, "price", "Price", 120.0));
    unsafe { table.setDataSource(Some(source)) };
    let table_scroll = scroller(mtm, &table, 460.0, 200.0);
    watch("list.table", Watched::Table(table.clone()));

    // Outline items live as long as the fixture: AppKit compares them by pointer.
    let items: Vec<(Retained<NSString>, Vec<Retained<NSString>>)> = OUTLINE
        .iter()
        .map(|(p, cs)| {
            (
                NSString::from_str(p),
                cs.iter().map(|c| NSString::from_str(c)).collect(),
            )
        })
        .collect();
    with(|s| s.list.outline = items);
    let outline = NSOutlineView::new(mtm);
    set_id(&outline, "list.outline");
    outline.setAccessibilityLabel(Some(&NSString::from_str("Groups")));
    let col = column(mtm, "name", "Name", 300.0);
    outline.addTableColumn(&col);
    unsafe { outline.setOutlineTableColumn(Some(&col)) };
    unsafe { outline.setDataSource(Some(ProtocolObject::from_ref(&*target))) };
    let outline_scroll = scroller(mtm, &outline, 460.0, 150.0);
    watch("list.outline", Watched::Outline(outline.clone()));

    with(|s| {
        s.list.live_rows = (1..=5).map(|i| format!("Task {i}")).collect();
    });
    let live = NSTableView::new(mtm);
    set_id(&live, "list.live");
    live.setAccessibilityLabel(Some(&NSString::from_str("Tasks")));
    live.addTableColumn(&column(mtm, "task", "Task", 300.0));
    let delegate = LiveDelegate::new(mtm);
    unsafe {
        live.setDataSource(Some(ProtocolObject::from_ref(&*target)));
        live.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    }
    keep(&delegate);
    let live_scroll = scroller(mtm, &live, 460.0, 120.0);
    watch("list.live", Watched::Table(live.clone()));
    let add = button(mtm, "Add Task", "list.live.add");

    with(|s| {
        s.list.table = Some(table.clone());
        s.list.live_table = Some(live.clone());
        s.list.outline_view = Some(outline.clone());
    });
    let content = vstack(
        mtm,
        &[
            &label(mtm, "Invoices"),
            &table_scroll,
            &label(mtm, "Groups"),
            &outline_scroll,
            &label(mtm, "Tasks (rows are rebuilt on every change)"),
            &live_scroll,
            &add,
        ],
    );
    win.setContentView(Some(&content));
    table.reloadData();
    outline.reloadData();
    live.reloadData();
    win
}

/// Reloads the recreating table: every row view is built anew.
pub fn reload_live() {
    let (t, reloads, rows) = with(|s| {
        s.list.reloads += 1;
        (
            s.list.live_table.clone(),
            s.list.reloads,
            s.list.live_rows.len(),
        )
    });
    if let Some(t) = t {
        t.reloadData();
    }
    super::log(
        "reload",
        Some("list.live"),
        Some(crate::log::reload_value(reloads, rows)),
    );
}

pub fn on_action(id: &str) {
    if id == "list.live.add" {
        let n = with(|s| {
            let n = s.list.live_rows.len() + 1;
            s.list.live_rows.push(format!("Task {n}"));
            n
        });
        super::log("action", Some(id), Some(json!(n)));
        reload_live();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_cells() {
        assert_eq!(static_cell("item", 0).as_deref(), Some("Invoice 1001"));
        assert_eq!(static_cell("price", 249).as_deref(), Some("$250.00"));
        assert_eq!(static_cell("item", 499).as_deref(), Some("Invoice 1500"));
        assert_eq!(static_cell("item", 500), None);
        assert_eq!(OUTLINE.iter().map(|(_, c)| c.len()).sum::<usize>(), 8);
    }
}
