//! The audit disclosure of [`super::AutoGateway`]: audit is on, every conversation is
//! recorded for [`AUDIT_RETENTION_DAYS`], and the user may opt out. Every invite but
//! [`super::UNKNOWN_INVITE`] was created by [`INVITER`].

use std::sync::Mutex;

use push_proto::v1::frame::Body;
use push_proto::v1::{
    self, AuditDisclosure, AuditReason, AuditSelf, ErrorCode, InvitePreview, InviteRedeemed,
    Response, request, response,
};
use uuid::Uuid;

use super::{Log, UNKNOWN_INVITE, id_bytes};

/// How long the fake says that records are kept.
pub const AUDIT_RETENTION_DAYS: u32 = 365;

/// The creator of every invite the fake knows.
pub const INVITER: Uuid = Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0000_0001);

/// The user's status, as `Ready` and `SetAuditOptOut` give it.
pub(super) fn status(log: &Mutex<Log>) -> AuditSelf {
    AuditSelf {
        enabled: true,
        opt_out_available: true,
        opted_out: log.lock().unwrap().audit_opted_out,
    }
}

/// The notice of every conversation: recorded, whether or not the user opted out.
pub(super) fn notice(log: &Mutex<Log>) -> AuditDisclosure {
    AuditDisclosure {
        recorded: true,
        retention_days: AUDIT_RETENTION_DAYS,
        reason: AuditReason::MemberAudited.into(),
        self_opted_out: log.lock().unwrap().audit_opted_out,
    }
}

/// The answer to `SetAuditOptOut`, `PreviewInvite` or `RedeemInvite`.
pub(super) fn answer(request_id: u64, body: request::Body, log: &Mutex<Log>) -> Body {
    match reply(body, log) {
        Ok(body) => Body::Response(Response {
            request_id,
            body: Some(body),
        }),
        Err(error) => Body::Error(v1::Error {
            request_id: Some(request_id),
            ..error
        }),
    }
}

fn reply(body: request::Body, log: &Mutex<Log>) -> Result<response::Body, v1::Error> {
    match body {
        request::Body::SetAuditOptOut(set) => {
            if let Some(opted_out) = set.opted_out {
                log.lock().unwrap().audit_opted_out = opted_out;
            }
            Ok(response::Body::AuditOptOut(status(log)))
        }
        request::Body::PreviewInvite(preview) => {
            known(&preview.code)?;
            Ok(response::Body::InvitePreview(InvitePreview {
                user_id: id_bytes(INVITER),
                audit: Some(notice(log)),
            }))
        }
        request::Body::RedeemInvite(redeem) => redeem_invite(&redeem, log),
        _ => Err(refusal(ErrorCode::Rejected, "not an audit request")),
    }
}

fn redeem_invite(redeem: &v1::RedeemInvite, log: &Mutex<Log>) -> Result<response::Body, v1::Error> {
    known(&redeem.code)?;
    let notice = notice(log);
    if redeem
        .confirmed_recorded
        .is_some_and(|confirmed| confirmed != notice.recorded)
    {
        return Err(v1::Error {
            audit: Some(notice),
            ..refusal(ErrorCode::AuditNoticeChanged, "the audit notice changed")
        });
    }
    Ok(response::Body::InviteRedeemed(InviteRedeemed {
        user_id: id_bytes(INVITER),
        audit: Some(notice),
    }))
}

fn known(code: &str) -> Result<(), v1::Error> {
    match code {
        UNKNOWN_INVITE => Err(refusal(ErrorCode::InviteNotFound, "no such invite")),
        _ => Ok(()),
    }
}

fn refusal(code: ErrorCode, message: &str) -> v1::Error {
    v1::Error {
        code: code.into(),
        message: message.to_owned(),
        ..Default::default()
    }
}
