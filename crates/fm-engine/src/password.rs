//! The password field setting (M4, DESIGN 11.2 "Password fields"): with
//! "allow typing (never reading)" on, `mac_set_value` may put text into a
//! password field. One accessibility write of the whole value, no keys
//! (secure input in the field's app would refuse them, and keys can land
//! elsewhere), never a read back: the result is Unverifiable, and the audit
//! records the text by length only (`password_input`). Off, the field
//! answers `refused_field` as before. Reading a password field stays
//! impossible under every setting (11.4).

use fm_ax_api::names::attr;
use fm_ax_api::{AxBackend, AxValue, Clock, Platform};
use fm_proto::audit::AuditTarget;
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::AuditFacts;
use fm_proto::results::Verdict;
use fm_proto::tools::{ScalarValue, SetMode, SetValueArgs};

use crate::act::ElInfo;
use crate::resolve::Resolved;
use crate::{Done, Engine, Fail, Res, ax_error};

/// The audit route of a password write.
pub(crate) const PASSWORD_ROUTE: &str = "ax-set-value-password";

fn refused(msg: String, audit_t: AuditTarget) -> Fail {
    Fail::new(
        ToolError::new(ErrorCode::RefusedField, msg),
        AuditFacts {
            target: Some(audit_t),
            route: Some(PASSWORD_ROUTE.into()),
            password_input: true,
            ..AuditFacts::default()
        },
    )
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    /// `mac_set_value` on a password field while the setting allows typing.
    pub(crate) fn set_password(
        &self,
        res: &Resolved<B::El>,
        info: &ElInfo<B::El>,
        a: &SetValueArgs,
        audit_t: AuditTarget,
    ) -> Res<Done> {
        let t = &res.target;
        let ScalarValue::Text(text) = &a.value else {
            return Err(refused(
                format!("{} is a password field; it takes text only.", res.label()),
                audit_t,
            ));
        };
        if a.mode.unwrap_or_default() != SetMode::Replace {
            return Err(refused(
                format!(
                    "{} is a password field: only mode replace works there, since inserting or appending would need its text read, and password fields are never read.",
                    res.label()
                ),
                audit_t,
            ));
        }
        if !info.set_value {
            return Err(refused(
                format!(
                    "{} is a password field that does not take text through accessibility, and keys are never sent to a password field.",
                    res.label()
                ),
                audit_t,
            ));
        }
        let el = res.el.clone();
        let value = text.clone();
        let wrote = self.ax(&t.app.key, &t.app.name, move |b, _| {
            b.set_attr(&el, attr::AXValue, AxValue::Str(value))
        })?;
        if let Err(e) = wrote {
            let mut f = refused(String::new(), audit_t);
            f.err = ax_error(e, &t.app.name);
            return Err(f);
        }
        let n = text.chars().count();
        let verdict = Verdict::Unverifiable {
            why: "password fields are never read, so the text was not read back".into(),
        };
        let mut text_out = format!(
            "Set {} to {n} character{} in {} by AX set value (password typing is allowed in settings).",
            res.label(),
            if n == 1 { "" } else { "s" },
            t.where_()
        );
        if a.submit == Some(true) {
            text_out.push_str("\nNot submitted: press the default button instead.");
        }
        text_out.push('\n');
        text_out.push_str(&verdict.render());
        Ok(Done {
            text: text_out,
            audit: AuditFacts {
                target: Some(audit_t),
                route: Some(PASSWORD_ROUTE.into()),
                verdict: Some(verdict.code()),
                password_input: true,
                ..AuditFacts::default()
            },
        })
    }
}
