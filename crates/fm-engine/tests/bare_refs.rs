//! DECISIONS 21: a bare number is never taken for a ref. `13` may be a
//! mark, a row number or a pid, so every parameter that takes a ref refuses
//! it and touches nothing: an element ref says how marks map to refs (never
//! `m13`, another element), a window ref shows the form (`w4821`).

mod common;

use common::*;
use fm_proto::errors::ErrorCode;
use serde_json::json;

#[test]
fn a_bare_number_is_refused_wherever_a_ref_is_taken() {
    let h = H::new(&["textedit"]);
    let e = h.engine();
    let c = ctx("s1");
    // A read first, so m13 may well exist: the number is still not used.
    ok(&e, &c, "mac_read", json!({"app": "TextEdit"}));
    h.ax.clear_calls();
    for (tool, args) in [
        ("mac_press", json!({"ref": "13"})),
        ("mac_set_value", json!({"ref": "13", "value": "x"})),
        ("mac_type", json!({"text": "x", "ref": "13"})),
        ("mac_key", json!({"text": "Return", "ref": "13"})),
        ("mac_computer", json!({"action": "left_click", "ref": "13"})),
        ("mac_menu", json!({"ref": "13", "path": "Copy"})),
        ("mac_menu_list", json!({"ref": "13"})),
        ("mac_read", json!({"ref_id": "13"})),
        ("mac_get_text", json!({"ref": "13"})),
        ("mac_wait_for", json!({"ref_gone": "13", "timeout_s": 0.1})),
        (
            "mac_wait_for",
            json!({"ref": "13", "value_is": "x", "timeout_s": 0.1}),
        ),
    ] {
        let t = fails(&e, &c, tool, args, ErrorCode::InvalidArgs);
        // Most often a screenshot mark, whose number is not the ref's: no
        // m13 is offered, since that is another element.
        assert!(
            t.contains("\"13\" looks like a screenshot mark number, not an element ref"),
            "{tool}: {t}"
        );
        assert!(!t.contains("m13"), "{tool}: {t}");
    }
    let t = fails(
        &e,
        &c,
        "mac_window",
        json!({"window": "4821", "action": "raise"}),
        ErrorCode::InvalidArgs,
    );
    assert!(t.contains("for example w4821"), "{t}");
    let t = fails(
        &e,
        &c,
        "mac_read",
        json!({"window": "4821"}),
        ErrorCode::InvalidArgs,
    );
    assert!(t.contains("for example w4821"), "{t}");
    assert!(h.ax.performs().is_empty(), "{:?}", h.ax.performs());
    assert!(h.ax.sets().is_empty());
}
