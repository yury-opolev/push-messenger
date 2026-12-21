//! The audit disclosure of [`super::AutoGateway`]. Audit is off until a test calls
//! [`AutoGateway::audit_on`]. Then every conversation is recorded for
//! [`AUDIT_RETENTION_DAYS`], and the user may opt out. Each invite code but
//! [`super::UNKNOWN_INVITE`] has a creator of its own.

use std::collections::HashMap;
use std::sync::Mutex;

use push_proto::v1::frame::Body;
use push_proto::v1::{
    self, AuditDisclosure, AuditReason, AuditSelf, ErrorCode, InvitePreview, InviteRedeemed,
    Response, request, response,
};
use uuid::Uuid;

use super::{AutoGateway, Log, UNKNOWN_INVITE, id_bytes};

/// How long the fake says that records are kept.
pub const AUDIT_RETENTION_DAYS: u32 = 365;

/// What the fake knows of audit.
#[derive(Default)]
pub(super) struct FakeAudit {
    on: bool,
    opted_out: bool,
    /// The creator of each invite code asked about.
    inviters: HashMap<String, Uuid>,
}

impl AutoGateway {
    /// Turns audit on for the connections that start from now on.
    pub fn audit_on(&self) {
        self.log.lock().unwrap().audit.on = true;
    }
}

/// The user's status, as `Ready` and `SetAuditOptOut` give it; none while audit is off.
pub(super) fn status(log: &Mutex<Log>) -> Option<AuditSelf> {
    let log = log.lock().unwrap();
    log.audit.on.then_some(AuditSelf {
        enabled: true,
        opt_out_available: true,
        opted_out: log.audit.opted_out,
    })
}

/// The notice of every conversation while audit is on: recorded, whether or not the user
/// opted out.
pub(super) fn notice(log: &Mutex<Log>) -> Option<AuditDisclosure> {
    let log = log.lock().unwrap();
    log.audit.on.then_some(AuditDisclosure {
        recorded: true,
        retention_days: AUDIT_RETENTION_DAYS,
        reason: AuditReason::MemberAudited.into(),
        self_opted_out: log.audit.opted_out,
    })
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
        request::Body::SetAuditOptOut(set) => set_opt_out(set.opted_out, log),
        request::Body::PreviewInvite(preview) => Ok(response::Body::InvitePreview(InvitePreview {
            user_id: id_bytes(inviter(&preview.code, log)?),
            audit: notice(log),
        })),
        request::Body::RedeemInvite(redeem) => redeem_invite(&redeem, log),
        _ => Err(refusal(ErrorCode::Rejected, "not an audit request")),
    }
}

fn set_opt_out(opted_out: Option<bool>, log: &Mutex<Log>) -> Result<response::Body, v1::Error> {
    {
        let mut log = log.lock().unwrap();
        if !log.audit.on {
            return Err(refusal(ErrorCode::NotAvailable, "audit is off"));
        }
        log.audit.opted_out = opted_out.unwrap_or(log.audit.opted_out);
    }
    Ok(response::Body::AuditOptOut(status(log).unwrap_or_default()))
}

fn redeem_invite(redeem: &v1::RedeemInvite, log: &Mutex<Log>) -> Result<response::Body, v1::Error> {
    let user_id = id_bytes(inviter(&redeem.code, log)?);
    let notice = notice(log);
    let confirmed = redeem.confirmed_recorded;
    if let (Some(confirmed), Some(current)) = (confirmed, notice)
        && confirmed != current.recorded
    {
        return Err(v1::Error {
            audit: notice,
            ..refusal(ErrorCode::AuditNoticeChanged, "the audit notice changed")
        });
    }
    Ok(response::Body::InviteRedeemed(InviteRedeemed {
        user_id,
        audit: notice,
    }))
}

/// The creator of the invite `code`, the same each time it is asked.
fn inviter(code: &str, log: &Mutex<Log>) -> Result<Uuid, v1::Error> {
    if code == UNKNOWN_INVITE {
        return Err(refusal(ErrorCode::InviteNotFound, "no such invite"));
    }
    let mut log = log.lock().unwrap();
    Ok(*log
        .audit
        .inviters
        .entry(code.to_owned())
        .or_insert_with(Uuid::now_v7))
}

fn refusal(code: ErrorCode, message: &str) -> v1::Error {
    v1::Error {
        code: code.into(),
        message: message.to_owned(),
        ..Default::default()
    }
}
