//! Table, outline and list rows (DESIGN 6.3): which children of a container
//! are rows, the text of each cell, the column header, and the one-line row
//! format `row 3 [m55] selected: "Invoice 1042" | "12 Mar" | "$40.00"`.
//!
//! Everything here works on the raw walk, so shaping, fingerprints and the
//! ref ladder compute the same row text from the same element.

use fm_ax_api::Rect;
use fm_ax_api::names::role;

use crate::roles::quoted;
use crate::walk::{RawNode, intersects};

/// Cells are cut at this many characters on a row line.
pub(crate) const CELL_CUT: usize = 60;

/// Subroles of lists in web pages (`<ul>`, `<ol>`, `<dl>`), as WebKit and
/// Chromium give them.
const WEB_LISTS: &[&str] = &["AXContentList", "AXDefinitionList", "AXDescriptionList"];

/// Containers whose children render as one-line rows: tables, outlines,
/// and app lists. A list in a web page is not one: its items hold links
/// and nested menus that need refs of their own.
pub(crate) fn is_row_container<E>(n: &RawNode<E>) -> bool {
    match n.ax_role.as_str() {
        "AXTable" | "AXOutline" => true,
        "AXList" => !n.meta.in_web && !n.subrole.as_deref().is_some_and(|s| WEB_LISTS.contains(&s)),
        _ => false,
    }
}

/// True for a row element on its own (an AXRow, or a row subrole).
pub(crate) fn is_row_role(ax_role: &str, sub: Option<&str>) -> bool {
    ax_role == role::AXRow || matches!(sub, Some("AXTableRow") | Some("AXOutlineRow"))
}

/// True when `child` is a row of a container with role `container`: an
/// AXRow anywhere, and in a list also the groups and cells that stand for
/// its items.
pub(crate) fn is_row<E>(container: &str, child: &RawNode<E>) -> bool {
    is_row_role(&child.ax_role, child.subrole.as_deref())
        || (container == role::AXList
            && matches!(
                child.ax_role.as_str(),
                "AXGroup" | "AXCell" | "AXLayoutItem"
            ))
}

/// A row counts as shown when it has a size and, with a clip rectangle
/// (the window, narrowed to the scroll areas above the rows), overlaps it.
/// The walk and the shaping use the same rule, so the rows whose cells
/// were read are the rows that are shown.
pub(crate) fn row_visible(frame: Option<Rect>, clip: Option<Rect>) -> bool {
    match frame {
        Some(f) if f.is_empty() => false,
        Some(f) => clip.is_none_or(|w| !w.is_empty() && intersects(&f, &w)),
        None => clip.is_none_or(|w| !w.is_empty()),
    }
}

fn own_name<E: Clone>(n: &RawNode<E>) -> Option<String> {
    [n.title.as_deref(), n.desc.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(String::from)
}

/// The text a cell shows: its own title or description, else the text of
/// what it holds (texts, field values, control names), in order.
pub(crate) fn cell_text<E: Clone>(n: &RawNode<E>) -> String {
    if n.is_password() {
        return "(hidden)".into();
    }
    match n.ax_role.as_str() {
        "AXStaticText" => return n.name().trim().to_string(),
        "AXTextField" | "AXTextArea" | "AXComboBox" => {
            return n
                .value_text()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| n.name().trim().to_string());
        }
        "AXDisclosureTriangle" => return String::new(),
        _ => {}
    }
    if let Some(s) = own_name(n) {
        return s;
    }
    if let Some(t) = n.toggle_state() {
        return match t {
            0 => "off",
            1 => "on",
            _ => "mixed",
        }
        .into();
    }
    let mut parts: Vec<String> = Vec::new();
    for c in &n.children {
        if c.ax_role == role::AXImage {
            continue;
        }
        let t = cell_text(c);
        if !t.is_empty() {
            parts.push(t);
        }
    }
    if parts.is_empty() {
        // An icon-only cell: its description, when it has one.
        for c in &n.children {
            if c.ax_role == role::AXImage
                && let Some(s) = own_name(c)
            {
                return s;
            }
        }
        return n.value_text().unwrap_or_default().trim().to_string();
    }
    parts.join(" ")
}

/// The cells of a row: one per child (disclosure triangles left out), or
/// the row's own name when it has no children.
pub(crate) fn cells<E: Clone>(row: &RawNode<E>) -> Vec<String> {
    let kids: Vec<&RawNode<E>> = row
        .children
        .iter()
        .filter(|c| c.ax_role != role::AXDisclosureTriangle)
        .collect();
    if kids.is_empty() {
        let own = own_name(row).unwrap_or_default();
        return if own.is_empty() {
            Vec::new()
        } else {
            vec![own]
        };
    }
    let cells: Vec<String> = kids.iter().map(|c| cell_text(c)).collect();
    if cells.iter().all(String::is_empty) {
        return own_name(row).map(|s| vec![s]).unwrap_or_default();
    }
    cells
}

/// A row's text as one string, `Invoice 1042 | 12 Mar`: its name in
/// fingerprints, find hits and change lines.
pub(crate) fn row_text<E: Clone>(row: &RawNode<E>) -> String {
    cells(row).join(" | ")
}

/// The name the ref store and the ladder give an element: a row's text
/// when the row has no name of its own, else the usual name.
pub(crate) fn fp_name<E: Clone>(n: &RawNode<E>, parent: Option<&RawNode<E>>) -> String {
    let name = n.name();
    if !name.is_empty() {
        return name;
    }
    let row = is_row_role(&n.ax_role, n.subrole.as_deref())
        || parent.is_some_and(|p| is_row_container(p) && is_row(&p.ax_role, n));
    if row { row_text(n) } else { name }
}

/// Column titles, when the container's columns have any.
pub(crate) fn header<E: Clone>(container: &RawNode<E>) -> Option<Vec<String>> {
    let titles: Vec<String> = container
        .children
        .iter()
        .filter(|c| c.ax_role == role::AXColumn)
        .map(|c| c.name().trim().to_string())
        .collect();
    titles.iter().any(|t| !t.is_empty()).then_some(titles)
}

/// True when a row can be expanded: it holds a disclosure triangle.
pub(crate) fn disclosable<E>(row: &RawNode<E>) -> bool {
    fn rec<E>(n: &RawNode<E>, d: usize) -> bool {
        n.ax_role == role::AXDisclosureTriangle
            || (d < 3 && n.children.iter().any(|c| rec(c, d + 1)))
    }
    rec(row, 0)
}

/// True when the row's disclosure triangle reads open.
pub(crate) fn triangle_open<E: Clone>(row: &RawNode<E>) -> bool {
    let mut open = false;
    row.visit(&mut |n, chain| {
        if chain.len() <= 3
            && n.ax_role == role::AXDisclosureTriangle
            && n.toggle_state().unwrap_or(0) == 1
        {
            open = true;
        }
    });
    open
}

/// What a row line shows besides its attributes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RowInfo {
    /// 1-based position among the container's rows.
    pub index: usize,
    /// Outline disclosure level (0 at the top).
    pub level: usize,
    pub cells: Vec<String>,
}

/// The header line: `columns: "Name" | "Date"`.
pub(crate) fn header_line(depth: usize, titles: &[String]) -> String {
    format!(
        "{}columns: {}",
        " ".repeat(depth),
        titles
            .iter()
            .map(|t| quoted(t, CELL_CUT))
            .collect::<Vec<_>>()
            .join(" | ")
    )
}

/// `row 3 [m55] selected: "Invoice 1042" | "12 Mar"`, indented by depth
/// plus the outline level.
pub(crate) fn row_line(depth: usize, r: &RowInfo, label: Option<&str>, attributes: &str) -> String {
    let mut s = " ".repeat(depth + r.level);
    s.push_str(&format!("row {}", r.index));
    if let Some(l) = label {
        s.push_str(&format!(" [{l}]"));
    }
    if !attributes.is_empty() {
        s.push(' ');
        s.push_str(attributes);
    }
    if !r.cells.is_empty() {
        s.push_str(": ");
        s.push_str(
            &r.cells
                .iter()
                .map(|c| quoted(c, CELL_CUT))
                .collect::<Vec<_>>()
                .join(" | "),
        );
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_ax_api::AxValue;

    fn n(id: u32, ax_role: &str) -> RawNode<u32> {
        RawNode {
            el: id,
            ax_role: ax_role.into(),
            subrole: None,
            role_desc: None,
            title: None,
            desc: None,
            value: None,
            help: None,
            placeholder: None,
            identifier: None,
            enabled: None,
            focused: None,
            selected: None,
            expanded: None,
            disclosing: None,
            level: None,
            frame: Some(Rect::new(0.0, 0.0, 10.0, 10.0)),
            url: None,
            title_el_value: None,
            default_button: None,
            cancel_button: None,
            actions: Vec::new(),
            path: Vec::new(),
            children: Vec::new(),
            meta: Default::default(),
        }
    }

    fn text(id: u32, t: &str) -> RawNode<u32> {
        let mut r = n(id, "AXStaticText");
        r.value = Some(AxValue::Str(t.into()));
        r
    }

    fn cell(id: u32, kids: Vec<RawNode<u32>>) -> RawNode<u32> {
        let mut c = n(id, "AXCell");
        c.children = kids;
        c
    }

    #[test]
    fn cells_read_texts_fields_and_icons() {
        let mut field = n(5, "AXTextField");
        field.value = Some(AxValue::Str("12 Mar".into()));
        let mut icon = n(6, "AXImage");
        icon.desc = Some("PDF".into());
        let mut row = n(1, "AXRow");
        row.children = vec![
            cell(
                2,
                vec![n(9, "AXDisclosureTriangle"), text(3, "Invoice 1042")],
            ),
            cell(4, vec![field]),
            cell(7, vec![icon]),
            cell(8, vec![]),
        ];
        assert_eq!(cells(&row), vec!["Invoice 1042", "12 Mar", "PDF", ""]);
        assert_eq!(row_text(&row), "Invoice 1042 | 12 Mar | PDF | ");
        assert_eq!(fp_name(&row, None), row_text(&row));
        // A row with a name of its own and no children shows the name.
        let mut named = n(1, "AXRow");
        named.title = Some("Inbox".into());
        assert_eq!(cells(&named), vec!["Inbox"]);
    }

    #[test]
    fn list_items_are_rows_only_in_lists() {
        let g = n(1, "AXGroup");
        assert!(is_row("AXList", &g));
        assert!(!is_row("AXTable", &g));
        assert!(is_row("AXTable", &n(2, "AXRow")));
        assert!(!is_row("AXList", &n(3, "AXButton")));
    }

    #[test]
    fn lists_in_web_pages_are_not_row_containers() {
        assert!(is_row_container(&n(1, "AXList")));
        assert!(is_row_container(&n(1, "AXTable")));
        let mut ul = n(1, "AXList");
        ul.subrole = Some("AXContentList".into());
        assert!(!is_row_container(&ul));
        let mut inside = n(1, "AXList");
        inside.meta.in_web = true;
        assert!(!is_row_container(&inside));
        // A group in a web list is named by its own name, not as a row.
        let mut li = n(2, "AXGroup");
        li.children = vec![text(3, "Pricing")];
        assert_eq!(fp_name(&li, Some(&ul)), "");
        assert_eq!(fp_name(&li, Some(&n(1, "AXList"))), "Pricing");
    }

    #[test]
    fn row_lines() {
        let r = RowInfo {
            index: 3,
            level: 1,
            cells: vec!["Invoice 1042".into(), "$40.00".into()],
        };
        assert_eq!(
            row_line(2, &r, Some("m55"), "selected"),
            r#"   row 3 [m55] selected: "Invoice 1042" | "$40.00""#
        );
        assert_eq!(
            header_line(2, &["Name".into(), "Amount".into()]),
            r#"  columns: "Name" | "Amount""#
        );
        assert!(!row_visible(Some(Rect::new(0.0, 0.0, 0.0, 0.0)), None));
        assert!(!row_visible(
            Some(Rect::new(0.0, 900.0, 10.0, 10.0)),
            Some(Rect::new(0.0, 0.0, 100.0, 100.0))
        ));
        assert!(row_visible(None, Some(Rect::new(0.0, 0.0, 1.0, 1.0))));
        // An empty clip (a scroll area outside the window) shows nothing.
        assert!(!row_visible(
            Some(Rect::new(0.0, 0.0, 10.0, 10.0)),
            Some(Rect::new(5.0, 5.0, 0.0, 0.0))
        ));
    }
}
