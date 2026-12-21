//! Audit disclosure (docs/audit-trail.md): a conversation's notice, the user's own status
//! and an invite's notice.

use push_sdk::{AuditDisclosure, AuditReason, AuditSelf, ConversationId, InviteNotice};
use serde_json::{Value, json};

/// `{recorded, retentionDays, reason, selfOptedOut}`: `reason` is `unspecified`,
/// `memberAudited`, `allOptedOut`, `noAgent` or `auditOff`.
pub fn audit_disclosure(audit: &AuditDisclosure) -> Value {
    let reason = match audit.reason {
        AuditReason::Unspecified => "unspecified",
        AuditReason::MemberAudited => "memberAudited",
        AuditReason::AllOptedOut => "allOptedOut",
        AuditReason::NoAgent => "noAgent",
        AuditReason::AuditOff => "auditOff",
    };
    json!({
        "recorded": audit.recorded,
        "retentionDays": audit.retention_days,
        "reason": reason,
        "selfOptedOut": audit.self_opted_out,
    })
}

/// A notice, or `null` while audit is off.
pub fn optional_audit(audit: Option<&AuditDisclosure>) -> Value {
    audit.map_or(Value::Null, audit_disclosure)
}

/// `{enabled, optOutAvailable, optedOut}`.
pub fn audit_self(status: &AuditSelf) -> Value {
    json!({
        "enabled": status.enabled,
        "optOutAvailable": status.opt_out_available,
        "optedOut": status.opted_out,
    })
}

/// `{userId, audit}`: an invite's creator and the notice of the direct conversation with
/// them, `null` while audit is off.
pub fn invite_notice(notice: &InviteNotice) -> Value {
    json!({
        "userId": notice.user_id.to_string(),
        "audit": optional_audit(notice.audit.as_ref()),
    })
}

/// A status, or `null` while audit is off.
pub fn optional_audit_self(status: Option<&AuditSelf>) -> Value {
    status.map_or(Value::Null, audit_self)
}

/// The `auditStatusChanged` event: `{type, status}`, `status` `null` while audit is off.
pub fn audit_status_changed(status: Option<&AuditSelf>) -> Value {
    json!({
        "type": "auditStatusChanged",
        "status": optional_audit_self(status),
    })
}

/// The `auditChanged` event: `{type, conversationId, audit}`.
pub fn audit_changed(conversation_id: &ConversationId, audit: &AuditDisclosure) -> Value {
    json!({
        "type": "auditChanged",
        "conversationId": conversation_id.to_string(),
        "audit": audit_disclosure(audit),
    })
}

#[cfg(test)]
mod tests {
    use push_sdk::UserId;

    use super::*;

    #[test]
    fn notices_and_status_are_camel_case() {
        let reasons = [
            (AuditReason::Unspecified, "unspecified"),
            (AuditReason::MemberAudited, "memberAudited"),
            (AuditReason::AllOptedOut, "allOptedOut"),
            (AuditReason::NoAgent, "noAgent"),
            (AuditReason::AuditOff, "auditOff"),
        ];
        for (reason, name) in reasons {
            let notice = AuditDisclosure {
                recorded: true,
                retention_days: 730,
                reason,
                self_opted_out: true,
            };
            assert_eq!(
                audit_disclosure(&notice),
                json!({"recorded": true, "retentionDays": 730, "reason": name, "selfOptedOut": true})
            );
        }
        let status = AuditSelf {
            enabled: true,
            opt_out_available: false,
            opted_out: true,
        };
        assert_eq!(
            audit_self(&status),
            json!({"enabled": true, "optOutAvailable": false, "optedOut": true})
        );
        let changed = super::super::event(&push_sdk::Event::AuditStatusChanged(Some(status)));
        assert_eq!(changed["status"], audit_self(&status));
        let off = super::super::event(&push_sdk::Event::AuditStatusChanged(None));
        assert_eq!(off, json!({"type": "auditStatusChanged", "status": null}));
        let user_id = UserId::new();
        let notice = InviteNotice {
            user_id,
            audit: None,
        };
        assert_eq!(
            invite_notice(&notice),
            json!({"userId": user_id.to_string(), "audit": null})
        );
    }

    #[test]
    fn the_notice_rides_on_contacts_and_its_own_event() {
        let notice = AuditDisclosure {
            recorded: false,
            retention_days: 30,
            reason: AuditReason::AllOptedOut,
            self_opted_out: true,
        };
        let contact = push_sdk::Contact {
            audit: Some(notice),
            ..push_sdk::Contact::new(UserId::new(), push_sdk::ContactState::RequestedIn)
        };
        assert_eq!(
            super::super::contact(&contact)["audit"]["reason"],
            "allOptedOut"
        );
        let conversation_id = ConversationId::new();
        let changed = super::super::event(&push_sdk::Event::AuditChanged {
            conversation_id,
            audit: notice,
        });
        assert_eq!(
            changed,
            json!({
                "type": "auditChanged",
                "conversationId": conversation_id.to_string(),
                "audit": audit_disclosure(&notice),
            })
        );
    }
}
