//! mac_read quality (M2): table and outline rows, paging, diff, and refs
//! kept through recreation (DESIGN 6.3, 7). FakeAx only.

mod common;

use common::*;
use fm_ax_api::snapshot::SnapNode;
use fm_proto::errors::ErrorCode;
use serde_json::json;

/// Every `row N` line of a read, as (N, ref).
fn rows(text: &str) -> Vec<(usize, String)> {
    text.lines()
        .filter_map(|l| {
            let t = l.trim_start();
            let rest = t.strip_prefix("row ")?;
            let (n, rest) = rest.split_once(' ')?;
            let n: usize = n.parse().ok()?;
            let r = rest.strip_prefix('[')?.split(']').next()?.to_string();
            Some((n, r))
        })
        .collect()
}

#[test]
fn a_table_renders_a_header_and_one_line_rows() {
    let h = H::new(&["table_list"]);
    let e = h.engine();
    let t = ok(&e, &ctx("s1"), "mac_read", json!({"window": "w6500"}));
    golden("table_invoices", &t, 450);
    assert!(t.contains(r#"columns: "Name" | "Date" | "Amount""#), "{t}");
    let line = t.lines().find(|l| l.contains("row 3 [")).unwrap();
    assert!(
        line.trim_start()
            .ends_with(r#"selected: "Invoice 1003" | "3 Mar" | "$84.00""#),
        "{line}"
    );
    // Cells have no line of their own.
    assert!(!t.contains("cell"), "{t}");
    // Rows below the window are counted, with the next call.
    let table = ref_of(&t, "table \"Invoices\"");
    assert!(
        t.contains(&format!(
            "... 1 more row: mac_read ref_id={table} offset=11"
        )),
        "{t}"
    );
}

#[test]
fn an_outline_shows_levels_and_expanded_or_collapsed() {
    let h = H::new(&["table_list"]);
    let e = h.engine();
    let t = ok(&e, &ctx("s1"), "mac_read", json!({"window": "w6501"}));
    golden("outline_projects", &t, 400);
    let line = |needle: &str| t.lines().find(|l| l.contains(needle)).unwrap().to_string();
    let work = line("\"Work\"");
    let familiar = line("\"Familiar\"");
    let notes = line("\"notes.txt\"");
    let indent = |l: &str| l.len() - l.trim_start().len();
    assert!(work.contains(" expanded:"), "{work}");
    assert!(familiar.contains(" collapsed:"), "{familiar}");
    assert!(notes.contains(" selected:"), "{notes}");
    assert!(
        !notes.contains("collapsed") && !notes.contains("expanded"),
        "{notes}"
    );
    assert_eq!(indent(&familiar), indent(&work) + 1);
    assert_eq!(indent(&notes), indent(&work) + 2);
    // A list's items are rows too.
    assert!(t.contains(r#": "Letter.rtf" | "Today""#), "{t}");
}

#[test]
fn a_row_keeps_its_ref_and_its_cells_are_reachable_through_ref_id() {
    let h = H::new(&["table_list"]);
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(&e, &c, "mac_read", json!({"window": "w6500"}));
    let row = ref_of(&t, "\"Invoice 1002\"");
    let sub = ok(&e, &c, "mac_read", json!({"ref_id": row}));
    assert!(sub.contains("cell \"Invoice 1002\" ["), "{sub}");
    assert!(sub.contains("cell \"$47.00\" ["), "{sub}");
    let again = ok(&e, &c, "mac_read", json!({"window": "w6500"}));
    assert_eq!(ref_of(&again, "\"Invoice 1002\""), row);
}

#[test]
fn a_500_row_table_pages_by_offset_and_limit_with_stable_refs() {
    let h = H::new(&["table_list"]);
    grow_invoices(&h, 500);
    let e = h.engine();
    let c = ctx("s1");
    let w = ok(&e, &c, "mac_read", json!({"window": "w6500"}));
    let table = ref_of(&w, "table \"Invoices\"");
    // The whole window: the visible rows, then the exact next call.
    assert_eq!(rows(&w).len(), 11, "{w}");
    assert!(
        w.contains(&format!(
            "... 489 more rows: mac_read ref_id={table} offset=11"
        )),
        "{w}"
    );
    // The table on its own, every row: 50 rows and the next page.
    let first = ok(
        &e,
        &c,
        "mac_read",
        json!({"ref_id": table, "visible_only": false}),
    );
    let r1 = rows(&first);
    assert_eq!(r1.len(), 50, "{first}");
    assert_eq!(r1[0].0, 1);
    assert_eq!(r1[49].0, 50);
    assert!(
        first.contains(&format!(
            "... 450 more rows: mac_read ref_id={table} offset=50"
        )),
        "{first}"
    );
    // The next page: rows 51 to 100, offscreen ones read in full.
    let page = ok(
        &e,
        &c,
        "mac_read",
        json!({"ref_id": table, "offset": 50, "limit": 50}),
    );
    let p1 = rows(&page);
    assert_eq!(p1.len(), 50, "{page}");
    assert_eq!(p1[0].0, 51);
    assert_eq!(p1[49].0, 100);
    assert!(page.contains(r#""Invoice 1051""#), "{page}");
    assert!(page.contains(r#""Invoice 1100""#), "{page}");
    assert!(!page.contains(r#""Invoice 1101""#), "{page}");
    assert!(
        page.contains(&format!(
            "... 450 more rows: mac_read ref_id={table} offset=100 (offset=0 for the 50 before these)"
        )),
        "{page}"
    );
    assert!(page.contains("Rows 51 to 100 of 500."), "{page}");
    let again = ok(
        &e,
        &c,
        "mac_read",
        json!({"ref_id": table, "offset": 50, "limit": 50}),
    );
    assert_eq!(rows(&again), p1);
    // The pages do not share refs.
    assert!(r1.iter().all(|(_, r)| !p1.iter().any(|(_, q)| q == r)));
}

#[test]
fn a_page_cut_at_max_chars_names_the_last_row_printed_and_the_next_offset() {
    let h = H::new(&["table_list"]);
    grow_invoices(&h, 500);
    let e = h.engine();
    let c = ctx("s1");
    let w = ok(&e, &c, "mac_read", json!({"window": "w6500"}));
    let table = ref_of(&w, "table \"Invoices\"");
    let p = ok(
        &e,
        &c,
        "mac_read",
        json!({"ref_id": table, "offset": 100, "limit": 100, "max_chars": 300}),
    );
    let printed = rows(&p);
    let last_whole = printed.last().map(|r| r.0).unwrap_or(100);
    assert!(last_whole > 100 && last_whole < 200, "{p}");
    assert!(
        p.contains(
            "[Cut at max_chars 300: raise max_chars, ask for a smaller limit, or use mac_find.]"
        ),
        "{p}"
    );
    assert!(!p.contains("read one part with"), "{p}");
    assert!(!p.contains("Rows 101 to 200 of 500."), "{p}");
    // The footer names the last whole row and the offset after it, so no
    // row is skipped by paging on.
    // Whole row lines end with the amount's closing quote; the cut one
    // does not.
    let last = p
        .lines()
        .filter(|l| l.trim_start().starts_with("row ") && l.ends_with("00\""))
        .count()
        + 100;
    assert_eq!(last + 1, last_whole, "{p}");
    assert!(
        p.contains(&format!(
            "Rows 101 to {last} of 500 shown (cut at max_chars 300); the next rows: mac_read ref_id={table} offset={last}."
        )),
        "{p}"
    );
    // The shown count counts only what was printed.
    assert!(!p.contains("101 of "), "{p}");
    // Paging on from there starts with the next row.
    let next = ok(
        &e,
        &c,
        "mac_read",
        json!({"ref_id": table, "offset": last, "limit": 5}),
    );
    assert_eq!(rows(&next)[0].0, last + 1, "{next}");
}

#[test]
fn offset_or_limit_without_ref_id_is_invalid_args_with_an_example() {
    let h = H::new(&["table_list"]);
    let e = h.engine();
    let c = ctx("s1");
    for args in [
        json!({"window": "w6500", "offset": 50}),
        json!({"window": "w6500", "limit": 10}),
    ] {
        let t = fails(&e, &c, "mac_read", args, ErrorCode::InvalidArgs);
        assert!(t.contains("need ref_id"), "{t}");
        assert!(
            t.contains(r#"Example: {"ref_id":"m40","offset":50,"limit":50}"#),
            "{t}"
        );
    }
}

#[test]
fn a_long_plain_container_names_the_next_page_too() {
    let h = H::new(&["table_list"]);
    h.ax.with_tree(|t| {
        let mut g = SnapNode::new(140000, "AXGroup")
            .attr("AXDescription", json!("Tags"))
            .attr("AXFrame", json!([900, 560, 580, 100]));
        for k in 0..60u64 {
            g = g.child(
                SnapNode::new(140001 + k, "AXButton")
                    .attr("AXTitle", json!(format!("Tag {k}")))
                    .attr("AXFrame", json!([900, 560, 20, 20]))
                    .action("AXPress"),
            );
        }
        t.add_child(120000, g).unwrap();
    });
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(&e, &c, "mac_read", json!({"window": "w6501"}));
    let tags = ref_of(&t, "group \"Tags\"");
    assert!(
        t.contains(&format!(
            "... 10 more in this group: mac_read ref_id={tags} offset=50"
        )),
        "{t}"
    );
    let p = ok(&e, &c, "mac_read", json!({"ref_id": tags, "offset": 50}));
    assert!(p.contains("button \"Tag 50\""), "{p}");
    assert!(p.contains("button \"Tag 59\""), "{p}");
    assert!(!p.contains("button \"Tag 49\""), "{p}");
}

#[test]
fn diff_with_no_earlier_read_returns_the_full_tree_with_a_note() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(
        &e,
        &c,
        "mac_read",
        json!({"app": "Familiar Fixture", "diff": true}),
    );
    assert!(
        t.starts_with("No earlier read of this window in this session to compare with, so this is the full tree."),
        "{t}"
    );
    assert!(t.contains("button \"OK\""), "{t}");
}

#[test]
fn diff_after_one_value_changes_returns_only_that_change() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let c = ctx("s1");
    let full = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let mirror = ref_of(&full, "text field \"Mirror\"");
    let id = h.ax.with_tree(|t| t.find_by_text("fixed").unwrap());
    h.ax.with_tree(|t| t.set(id, "AXValue", json!("changed")));
    let d = ok(
        &e,
        &c,
        "mac_read",
        json!({"app": "Familiar Fixture", "diff": true}),
    );
    let lines: Vec<&str> = d.lines().collect();
    assert_eq!(
        lines,
        vec![
            "Changes in window \"Form\" (w7001) since your last read: 1 line.",
            &format!("~ text field \"Mirror\" [{mirror}] value=\"changed\""),
        ],
        "{d}"
    );
    // Nothing changed since: says so.
    let d = ok(
        &e,
        &c,
        "mac_read",
        json!({"app": "Familiar Fixture", "diff": true}),
    );
    assert_eq!(
        d,
        "No changes in window \"Form\" (w7001) since your last read."
    );
}

#[test]
fn diff_after_a_sheet_opens_lists_the_sheet() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let c = ctx("s1");
    ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    h.ax.with_tree(|t| {
        let sheet = SnapNode::new(1900, "AXSheet")
            .attr("AXDescription", json!("Discard changes?"))
            .attr("AXFrame", json!([150, 130, 400, 160]))
            .child(
                SnapNode::new(1901, "AXButton")
                    .attr("AXTitle", json!("Discard"))
                    .attr("AXFrame", json!([300, 250, 90, 24]))
                    .action("AXPress"),
            )
            .child(
                SnapNode::new(1902, "AXButton")
                    .attr("AXTitle", json!("Keep"))
                    .attr("AXFrame", json!([400, 250, 90, 24]))
                    .action("AXPress"),
            );
        t.add_child(1002, sheet).unwrap();
    });
    let d = ok(
        &e,
        &c,
        "mac_read",
        json!({"app": "Familiar Fixture", "diff": true}),
    );
    assert!(d.contains("+ sheet \"Discard changes?\" [m"), "{d}");
    assert!(d.contains("+  button \"Discard\" [m"), "{d}");
    assert!(d.contains("+  button \"Keep\" [m"), "{d}");
    assert!(
        d.contains("Sheet open: actions outside the sheet are blocked."),
        "{d}"
    );
    assert!(
        !d.lines()
            .any(|l| l.starts_with("~ ") || l.starts_with("- ")),
        "{d}"
    );
    // The sheet's refs work.
    let keep = ref_of(&d, "button \"Keep\"");
    ok(&e, &c, "mac_read", json!({"ref_id": keep}));
}

#[test]
fn diff_lists_removed_lines_and_title_changes() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let c = ctx("s1");
    let full = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let help = ref_of(&full, "button \"Help\"");
    let id = h.ax.with_tree(|t| t.find_by_text("Help").unwrap());
    h.ax.with_tree(|t| {
        t.remove(id);
        t.set(1002, "AXTitle", json!("Form (edited)"));
    });
    let d = ok(
        &e,
        &c,
        "mac_read",
        json!({"app": "Familiar Fixture", "diff": true}),
    );
    assert!(d.contains("window title now \"Form (edited)\""), "{d}");
    assert!(d.contains(&format!("- button \"Help\" [{help}]")), "{d}");
}

#[test]
fn every_row_and_cell_recreated_keeps_its_ref() {
    let h = H::new(&["table_list"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"window": "w6500"}));
    let b = ok(&e, &c, "mac_read", json!({"window": "w6501"}));
    let row = ref_of(&a, "\"Invoice 1002\"");
    let cells_before = ok(&e, &c, "mac_read", json!({"ref_id": row}));
    // The app rebuilds every row, cell and text of all three lists.
    h.ax.with_tree(|t| {
        for p in [100010u64, 120001, 130001] {
            for k in t.children(p) {
                if t.role(k) != Some("AXColumn") {
                    t.recreate(k).unwrap();
                }
            }
        }
    });
    let a2 = ok(&e, &c, "mac_read", json!({"window": "w6500"}));
    let b2 = ok(&e, &c, "mac_read", json!({"window": "w6501"}));
    assert_eq!(rows(&a2), rows(&a));
    assert_eq!(rows(&b2), rows(&b));
    let cells_after = ok(&e, &c, "mac_read", json!({"ref_id": row}));
    assert_eq!(cells_after, cells_before);
}

#[test]
fn rows_whose_paths_shift_keep_refs_by_row_index_and_cell_texts() {
    let h = H::new(&["table_list"]);
    let e = h.engine();
    let c = ctx("s1");
    let a = ok(&e, &c, "mac_read", json!({"window": "w6500"}));
    // The header group before the table goes, so every row's path moves,
    // and the app rebuilds the rows.
    h.ax.with_tree(|t| {
        t.remove(100005);
        for k in t.children(100010) {
            if t.role(k) == Some("AXRow") {
                t.recreate(k).unwrap();
            }
        }
    });
    let a2 = ok(&e, &c, "mac_read", json!({"window": "w6500"}));
    assert_eq!(rows(&a2), rows(&a));
}

#[test]
fn a_recreated_row_with_duplicate_texts_is_ambiguous_with_three_fresh_refs() {
    let h = H::new(&["table_list"]);
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(&e, &c, "mac_read", json!({"window": "w6501"}));
    let draft = ref_of(&t, "\"Draft\"");
    h.ax.with_tree(|t| {
        for k in t.children(130001) {
            t.recreate(k).unwrap();
        }
    });
    let err = fails(
        &e,
        &c,
        "mac_press",
        json!({"ref": draft}),
        ErrorCode::AmbiguousRef,
    );
    let cands: Vec<&str> = err.lines().filter(|l| l.starts_with("[m")).collect();
    assert_eq!(cands.len(), 3, "{err}");
    for l in &cands {
        assert!(l.contains("\"Draft | Monday\" at ("), "{l}");
        assert!(!l.starts_with(&format!("[{draft}]")), "{l}");
    }
    assert!(h.ax.performs().is_empty());
    assert!(h.ax.sets().is_empty());
}

#[test]
fn a_row_found_again_by_its_name_carries_the_note() {
    let h = H::new(&["table_list"]);
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(&e, &c, "mac_read", json!({"window": "w6501"}));
    let photos = ref_of(&t, "\"Photos\"");
    // Three items before it go and it is rebuilt: same text, new place.
    h.ax.with_tree(|t| {
        t.remove(130100);
        t.remove(130110);
        t.remove(130120);
        t.recreate(130160).unwrap();
    });
    let r = ok(&e, &c, "mac_read", json!({"ref_id": photos}));
    assert!(
        r.starts_with(&format!(
            "{photos} was found again by its name after the window changed."
        )),
        "{r}"
    );
}

#[test]
fn reading_two_rows_on_their_own_gives_their_cells_different_refs() {
    let h = H::new(&["table_list"]);
    let e = h.engine();
    let c = ctx("s1");
    let t = ok(&e, &c, "mac_read", json!({"window": "w6500"}));
    let row2 = ref_of(&t, "\"Invoice 1002\"");
    let row3 = ref_of(&t, "\"Invoice 1003\"");
    let a = ok(&e, &c, "mac_read", json!({"ref_id": row2}));
    let cell2 = ref_of(&a, "cell \"Invoice 1002\"");
    let b = ok(&e, &c, "mac_read", json!({"ref_id": row3}));
    let cell3 = ref_of(&b, "cell \"Invoice 1003\"");
    // Cells share their column identifier: row 3's cells must not take
    // over row 2's refs.
    assert_ne!(cell2, cell3);
    assert_eq!(ok(&e, &c, "mac_read", json!({"ref_id": row2})), a);
    assert_eq!(ok(&e, &c, "mac_read", json!({"ref_id": row3})), b);
    let x = ok(&e, &c, "mac_read", json!({"ref_id": cell2}));
    assert!(
        x.contains("Invoice 1002") && !x.contains("Invoice 1003"),
        "{x}"
    );
    // A whole-window read in between leaves them alone too.
    ok(&e, &c, "mac_read", json!({"window": "w6500"}));
    assert_eq!(ok(&e, &c, "mac_read", json!({"ref_id": row2})), a);
}

/// Gives the invoices table AXRows and AXVisibleRows, as AppKit tables do.
fn list_rows(h: &H, visible: usize) {
    h.ax.with_tree(|t| {
        let rows: Vec<u64> = t
            .children(100010)
            .into_iter()
            .filter(|k| t.role(*k) == Some("AXRow"))
            .collect();
        let els = |ids: &[u64]| json!(ids.iter().map(|i| json!({"el": i})).collect::<Vec<_>>());
        t.set(100010, "AXRows", els(&rows));
        t.set(100010, "AXVisibleRows", els(&rows[..visible]));
    });
}

#[test]
fn a_table_longer_than_the_walk_cap_says_its_counts_are_lower_bounds() {
    let h = H::new(&["table_list"]);
    grow_invoices(&h, 900);
    let mut cfg = H::config();
    cfg.max_raw = 400;
    let e = h.engine_with(cfg);
    let c = ctx("s1");
    let w = ok(&e, &c, "mac_read", json!({"window": "w6500"}));
    let table = ref_of(&w, "table \"Invoices\"");
    let more = w
        .lines()
        .find(|l| l.contains("more rows"))
        .unwrap_or_else(|| panic!("{w}"));
    assert!(
        more.trim_start().starts_with("... at least ")
            && more.ends_with(&format!("more rows: mac_read ref_id={table} offset=11")),
        "{w}"
    );
    let p = ok(
        &e,
        &c,
        "mac_read",
        json!({"ref_id": table, "offset": 600, "limit": 5}),
    );
    assert!(
        p.contains("No rows at offset 600: reading stopped after"),
        "{p}"
    );
    assert!(p.contains("use mac_find to reach rows further down"), "{p}");
    assert!(!p.contains("(there are"), "{p}");
    assert!(
        p.contains(&format!(
            "... 396 more rows before these: mac_read ref_id={table} offset=346"
        )),
        "{p}"
    );
    // The read was already one part: the note does not send it back there.
    assert!(p.contains("read a smaller part with ref_id"), "{p}");
}

#[test]
fn a_table_that_lists_its_rows_pages_past_the_walk_cap() {
    let h = H::new(&["table_list"]);
    grow_invoices(&h, 900);
    list_rows(&h, 11);
    let mut cfg = H::config();
    cfg.max_raw = 400;
    let e = h.engine_with(cfg);
    let c = ctx("s1");
    let w = ok(&e, &c, "mac_read", json!({"window": "w6500"}));
    let table = ref_of(&w, "table \"Invoices\"");
    assert_eq!(rows(&w).len(), 11, "{w}");
    assert!(
        w.contains(&format!(
            "... 889 more rows: mac_read ref_id={table} offset=11"
        )),
        "{w}"
    );
    assert!(!w.contains("Stopped reading"), "{w}");
    let p = ok(
        &e,
        &c,
        "mac_read",
        json!({"ref_id": table, "offset": 600, "limit": 5}),
    );
    let r: Vec<usize> = rows(&p).into_iter().map(|(n, _)| n).collect();
    assert_eq!(r, vec![601, 602, 603, 604, 605], "{p}");
    assert!(p.contains(r#""Invoice 1601""#), "{p}");
    assert!(p.contains("Rows 601 to 605 of 900."), "{p}");
    assert!(
        p.contains(&format!(
            "... 895 more rows: mac_read ref_id={table} offset=605 (offset=550 for the 600 before these)"
        )),
        "{p}"
    );
    assert!(!p.contains("Stopped reading"), "{p}");
    let last = ok(&e, &c, "mac_read", json!({"ref_id": table, "offset": 899}));
    assert!(last.contains("Rows 900 to 900 of 900."), "{last}");
    let past = ok(&e, &c, "mac_read", json!({"ref_id": table, "offset": 950}));
    assert!(
        past.contains("No rows at offset 950 (there are 900)."),
        "{past}"
    );
    // The same rows keep their refs whichever way they were read.
    let again = ok(&e, &c, "mac_read", json!({"window": "w6500"}));
    assert_eq!(rows(&again), rows(&w));
}

#[test]
fn rows_scrolled_out_of_the_scroll_area_are_not_listed() {
    let h = H::new(&["table_list"]);
    // The scroll area shows y 182 to 292: row 1 sits above it (behind the
    // header) and rows 7 on below it, all still inside the window.
    h.ax.with_tree(|t| t.set(100004, "AXFrame", json!([100, 182, 700, 110])));
    let e = h.engine();
    let c = ctx("s1");
    let w = ok(&e, &c, "mac_read", json!({"window": "w6500"}));
    let table = ref_of(&w, "table \"Invoices\"");
    let r: Vec<usize> = rows(&w).into_iter().map(|(n, _)| n).collect();
    assert_eq!(r, vec![2, 3, 4, 5, 6], "{w}");
    assert!(
        w.contains(&format!(
            "... 7 more rows: mac_read ref_id={table} offset=6 (offset=0 for the 1 before these)"
        )),
        "{w}"
    );
}

#[test]
fn a_list_in_a_web_page_keeps_its_links_and_nested_lists() {
    let h = H::new(&["table_list"]);
    let item = |id: u64, name: &str, y: i64| {
        SnapNode::new(id, "AXGroup")
            .attr("AXFrame", json!([910, y, 200, 20]))
            .child(
                SnapNode::new(id + 1, "AXLink")
                    .attr("AXFrame", json!([910, y, 100, 20]))
                    .action("AXPress")
                    .child(
                        SnapNode::new(id + 2, "AXStaticText")
                            .attr("AXValue", json!(name))
                            .attr("AXFrame", json!([910, y, 100, 20])),
                    ),
            )
    };
    h.ax.with_tree(|t| {
        // WebKit and Chromium give <ul> the AXContentList subrole; the
        // nested one has none, and is caught by being in the web area.
        let nested = SnapNode::new(140300, "AXList")
            .attr("AXFrame", json!([920, 620, 200, 40]))
            .child(item(140310, "Docs A", 620))
            .child(item(140320, "Docs B", 640));
        let docs = item(140200, "Docs", 600).child(nested);
        let web = SnapNode::new(140000, "AXWebArea")
            .attr("AXDescription", json!("Site"))
            .attr("AXFrame", json!([900, 560, 580, 130]))
            .child(
                SnapNode::new(140010, "AXList")
                    .attr("AXSubrole", json!("AXContentList"))
                    .attr("AXFrame", json!([900, 580, 580, 100]))
                    .child(item(140100, "Pricing", 580))
                    .child(docs),
            );
        t.add_child(120000, web).unwrap();
    });
    let e = h.engine();
    let c = ctx("s1");
    for filter in ["auto", "interactive"] {
        let t = ok(
            &e,
            &c,
            "mac_read",
            json!({"window": "w6501", "filter": filter}),
        );
        let web: Vec<&str> = t.lines().skip_while(|l| !l.contains("web area")).collect();
        let web = web.join("\n");
        for name in ["Pricing", "Docs", "Docs A", "Docs B"] {
            let r = ref_of(&web, &format!("link \"{name}\""));
            assert!(r.starts_with('m'), "{web}");
        }
        assert!(!web.contains("row "), "{filter}: {web}");
        assert!(!web.contains("Docs A Docs B"), "{filter}: {web}");
    }
}

#[test]
fn focus_inside_a_shown_row_is_not_listed_again() {
    // A view-based table can report its cells' text as focused (the live
    // fixture's recreating table does); the row line already stands for
    // its cells, so rule 6 does not add them at the end.
    let h = H::new(&["table_list"]);
    h.ax.with_tree(|t| {
        t.set(110021, "AXFocused", json!(true));
        t.set(110022, "AXFocused", json!(true));
    });
    let e = h.engine();
    let t = ok(&e, &ctx("s1"), "mac_read", json!({"window": "w6500"}));
    assert!(!t.contains("listed because it has focus"), "{t}");
    assert!(t.contains(r#""Invoice 1003""#), "{t}");
}
