//! The password field setting (M4, DESIGN 11.2): off, a password field
//! answers `refused_field`; with "allow typing (never reading)" on,
//! `mac_set_value` writes it once through accessibility and never reads it
//! back, and keys still never go to it.

mod common;

use std::sync::Arc;

use common::*;
use fm_ax_api::AxValue;
use fm_ax_api::fake::FakeOp;
use fm_proto::errors::ErrorCode;
use fm_proto::handler::Refusals;
use fm_proto::policy::{RefusalReason, RefusedRules, TargetIdentity};
use fm_proto::results::VerdictCode;
use serde_json::json;

struct Typing;

impl Refusals for Typing {
    fn check(&self, t: &TargetIdentity) -> Option<RefusalReason> {
        RefusedRules::defaults().check(t)
    }
    fn password_typing_allowed(&self) -> bool {
        true
    }
}

fn engine(
    h: &H,
) -> fm_engine::Engine<
    fm_ax_api::fake::FakeAx,
    fm_ax_api::fake::FakePlatform,
    fm_ax_api::fake::FakeClock,
> {
    fm_engine::Engine::with_config(
        h.ax.clone(),
        h.platform.clone(),
        h.clock.clone(),
        Arc::new(Typing),
        H::config(),
    )
}

#[test]
fn off_by_default_a_password_field_is_refused() {
    let h = H::new(&["fixture_form"]);
    let e = h.engine();
    let c = ctx("s1");
    let f = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let pw = ref_of(&f, "password field");
    fails(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": pw, "value": "secret"}),
        ErrorCode::RefusedField,
    );
}

#[test]
fn allowed_typing_writes_once_and_never_reads_back() {
    let h = H::new(&["fixture_form"]);
    let e = engine(&h);
    let c = ctx("s1");
    let f = ok(&e, &c, "mac_read", json!({"app": "Familiar Fixture"}));
    let pw = ref_of(&f, "password field");
    let id: u64 = 1012;
    let before = h.ax.calls().len();
    let r = call(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": pw, "value": "s3cret!", "action_summary": "Fills the password"}),
    );
    let t = &r.output.text;
    assert!(!r.output.is_error, "{t}");
    assert!(t.contains("to 7 characters"), "{t}");
    assert!(
        t.contains("Unverifiable: password fields are never read"),
        "{t}"
    );
    assert!(!t.contains("s3cret"), "{t}");
    assert_eq!(r.audit.verdict, Some(VerdictCode::Unverifiable));
    assert!(r.audit.password_input, "the audit keeps lengths only");
    let calls: Vec<_> = h.ax.calls()[before..].to_vec();
    let sets: Vec<_> = calls
        .iter()
        .filter(|c| c.op == FakeOp::Set && c.el == id)
        .collect();
    assert_eq!(sets.len(), 1, "one write");
    assert_eq!(sets[0].value, Some(AxValue::Str("s3cret!".into())));
    let set_at = calls.iter().position(|c| c.op == FakeOp::Set).unwrap();
    assert!(
        !calls[set_at..].iter().any(|c| c.el == id
            && matches!(c.op, FakeOp::Attr | FakeOp::Attrs)
            && c.name.as_deref().is_some_and(|n| n.contains("AXValue"))),
        "nothing reads the field after the write: {calls:?}"
    );
    // Appending would need the text read: refused.
    fails(
        &e,
        &c,
        "mac_set_value",
        json!({"ref": pw, "value": "x", "mode": "append"}),
        ErrorCode::RefusedField,
    );
    // Keys never go to a password field.
    let ty = call(&e, &c, "mac_type", json!({"ref": pw, "text": "abc"}));
    assert!(
        ty.output.text.starts_with("Error [refused_field]"),
        "{}",
        ty.output.text
    );
}
