//! The audit as written (fm-core's redaction and AuditLog) reads back
//! through fm_proto::audit_view with every typed-text marker recognized, so
//! the Activity window and `familiar-mac audit` never show typed text.

use std::path::PathBuf;

use fm_core::audit::AuditLog;
use fm_core::redact::{PASSWORD_OMITTED, TypedText, redact_args_as};
use fm_proto::audit::{AuditRecord, Decision, Mode};
use fm_proto::audit_view::{
    Filter, PASSWORD_MARKER, TimeStyle, Typed, read_session, session_text, typed_of,
};
use fm_proto::ids::SessionId;
use serde_json::json;

fn scratch(name: &str) -> PathBuf {
    let base = std::env::var_os("FM_TEST_SCRATCH")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("fcv");
    let d = base.join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn markers_written_by_redaction_are_recognized() {
    assert_eq!(PASSWORD_OMITTED, PASSWORD_MARKER);
    let args = json!({"ref": "m4", "text": "hunter2!"});
    assert_eq!(
        typed_of(&redact_args_as(&args, TypedText::Password)),
        Typed::Password
    );
    assert_eq!(
        typed_of(&redact_args_as(&args, TypedText::LengthOnly)),
        Typed::LengthOnly { chars: Some(8) }
    );
    let long = json!({"value": "y".repeat(2500)});
    match typed_of(&redact_args_as(&long, TypedText::Keep)) {
        Typed::Kept { chars, .. } => assert_eq!(chars, 2500),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_written_session_reads_back_without_typed_text() {
    let root = scratch("written");
    let log = AuditLog::new(root.clone());
    let id = SessionId::new("s1234").unwrap();
    for (typed, text) in [
        (TypedText::Keep, "Dear Ann"),
        (TypedText::Password, "hunter2!"),
        (TypedText::LengthOnly, "maybe-secret"),
    ] {
        let rec = AuditRecord {
            t: fm_proto::audit::now_rfc3339(),
            seq: 0,
            tool: "mac_type".into(),
            args: redact_args_as(&json!({"text": text, "app": "TextEdit"}), typed),
            target: None,
            route: Some("ax-set-value".into()),
            decision: Decision::Auto,
            mode: Mode::Background,
            result: "ok".into(),
            verdict: None,
            changes: vec![format!("value now \"{text}\"")],
            ms: 3,
            summary: Some(format!("Types {text}")),
            activation: None,
            screenshot: None,
        };
        log.append(&id, rec).unwrap();
    }
    let l = read_session(&root, "s1234").unwrap();
    assert_eq!(l.records.len(), 3);
    let text = session_text(&l, &Filter::default(), TimeStyle::Utc);
    for secret in ["Dear Ann", "hunter2", "maybe-secret"] {
        assert!(!text.contains(secret), "{secret} shown:\n{text}");
    }
    assert!(text.contains("typed 8 chars"), "{text}");
    assert!(
        text.contains("password field (input not recorded)"),
        "{text}"
    );
    assert!(
        text.contains("typed 12 chars (only the length was recorded)"),
        "{text}"
    );
}

/// Kept text the engine quotes differently from how it is stored (a
/// newline, more than 80 characters, more than 2,000) or that is a number
/// still never reads back, in the summary, the change lines or Copy as text.
#[test]
fn kept_text_reads_back_masked_in_every_form() {
    let root = scratch("forms");
    let log = AuditLog::new(root.clone());
    let id = SessionId::new("s5678").unwrap();
    let over_80: String = (0..15).map(|i| format!("line{i:02} ")).collect();
    let over_2000 = "m".repeat(1500) + &"n".repeat(1500);
    let texts = [
        json!("Dear Ann,\nmy SSN is 078-05-1120"),
        json!(over_80),
        json!(over_2000),
        json!(4321),
    ];
    for v in &texts {
        let s = match v {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        // What the engine writes: whitespace merged, cut at 80 characters.
        let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
        let cut: String = one.chars().take(80).collect();
        let rec = AuditRecord {
            t: fm_proto::audit::now_rfc3339(),
            seq: 0,
            tool: "mac_set_value".into(),
            args: redact_args_as(&json!({"value": v, "ref": "m4"}), TypedText::Keep),
            target: None,
            route: Some("ax-set-value".into()),
            decision: Decision::Auto,
            mode: Mode::Background,
            result: "ok".into(),
            verdict: None,
            changes: vec![format!("value now \"{cut}...({} chars)\"", one.len())],
            ms: 3,
            summary: Some(fm_core::redact::redact_text(&format!("Types {s}"))),
            activation: None,
            screenshot: None,
        };
        log.append(&id, rec).unwrap();
    }
    let l = read_session(&root, "s5678").unwrap();
    assert_eq!(l.records.len(), 4);
    let text = session_text(&l, &Filter::default(), TimeStyle::Utc);
    for secret in [
        "Ann",
        "078-05-1120",
        "line00",
        "line14",
        "mmmmmmmmmmmm",
        "nnnnnnnnnnnn",
        "4321",
    ] {
        assert!(!text.contains(secret), "{secret} shown:\n{text}");
    }
    assert_eq!(
        text.matches("value now \"(typed text)\"").count(),
        4,
        "{text}"
    );
}
