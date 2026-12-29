//! The audit disclosure of [`super::AutoGateway`]. Audit is off until a test calls
//! [`AutoGateway::audit_on`]. Then every conversation is recorded for
//! [`AUDIT_RETENTION_DAYS`], and the user may opt out. Each invite code but
//! [`super::UNKNOWN_INVITE`] has a creator of its own.

use std::collections::HashMap;
use std::sync::Mutex;

use push_proto::v1::frame::Body;
use push_proto::v1::{
    self, AuditDisclosure, AuditReason, AuditSelf, Capability, ErrorCode, InvitePreview,
    InviteRedeemed, RecordAgentActions, Response, request, response,
};
use uuid::Uuid;

use super::{AutoGateway, Log, UNKNOWN_INVITE, id_bytes, now_us};

/// How long the fake says that records are kept.
pub const AUDIT_RETENTION_DAYS: u32 = 365;

/// What the fake knows of audit.
#[derive(Default)]
pub(super) struct FakeAudit {
    on: bool,
    opted_out: bool,
    /// The creator of each invite code asked about.
    inviters: HashMap<String, Uuid>,
    agent: FakeAgentActions,
}

/// What the fake does with agent actions.
#[derive(Default)]
struct FakeAgentActions {
    /// Offered to a client that advertises them; whether the server keeps arguments.
    offered: Option<bool>,
    refusal: Option<ErrorCode>,
    batches: Vec<RecordAgentActions>,
}

impl AutoGateway {
    /// Turns audit on for the connections that start from now on.
    pub fn audit_on(&self) {
        self.log.lock().unwrap().audit.on = true;
    }

    /// Turns audit on and offers agent actions, with their arguments or without, to the
    /// clients that advertise them and connect from now on.
    pub fn agent_actions_on(&self, arguments: bool) {
        let mut log = self.log.lock().unwrap();
        log.audit.on = true;
        log.audit.agent.offered = Some(arguments);
    }

    /// Answers the batches of agent actions from now on with `refusal`, or accepts them again.
    pub fn agent_actions_refuse(&self, refusal: Option<ErrorCode>) {
        self.log.lock().unwrap().audit.agent.refusal = refusal;
    }

    /// The batches of agent actions that were accepted, oldest first.
    pub fn agent_batches(&self) -> Vec<RecordAgentActions> {
        self.log.lock().unwrap().audit.agent.batches.clone()
    }
}

/// The user's status, as `Ready` and `SetAuditOptOut` give it; none while audit is off.
pub(super) fn status(log: &Mutex<Log>) -> Option<AuditSelf> {
    let log = log.lock().unwrap();
    log.audit.on.then_some(AuditSelf {
        enabled: true,
        opt_out_available: true,
        opted_out: log.audit.opted_out,
        agent_arguments: log.audit.agent.offered == Some(true),
    })
}

/// What Ready lists: `attachments, when offered, and agent actions to a client that
/// advertised them while the fake offers them.
pub(super) fn ready_capabilities(
    attachments: Option<i32>,
    identify: &v1::Identify,
    log: &Mutex<Log>,
) -> Vec<i32> {
    let actions = i32::from(Capability::AgentActions);
    let offered = log.lock().unwrap().audit.agent.offered.is_some();
    let wanted = identify.capabilities.contains(&actions) && offered;
    attachments
        .into_iter()
        .chain(wanted.then_some(actions))
        .collect()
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
            ..*error
        }),
    }
}

fn reply(body: request::Body, log: &Mutex<Log>) -> Result<response::Body, Box<v1::Error>> {
    match body {
        request::Body::SetAuditOptOut(set) => set_opt_out(set.opted_out, log),
        request::Body::PreviewInvite(preview) => Ok(response::Body::InvitePreview(InvitePreview {
            user_id: id_bytes(inviter(&preview.code, log)?),
            audit: notice(log),
        })),
        request::Body::RedeemInvite(redeem) => redeem_invite(&redeem, log),
        request::Body::RecordAgentActions(batch) => record_agent_actions(batch, log),
        request::Body::CreateInvite(create) => Ok(response::Body::Invite(v1::Invite {
            code: "ABCDEFGHJK".to_owned(),
            expires_at: now_us() + i64::from(create.expires_in_s) * 1_000_000,
            max_uses: create.max_uses,
            uses: 0,
        })),
        _ => Err(refusal(ErrorCode::Rejected, "not an audit request")),
    }
}

fn record_agent_actions(
    batch: RecordAgentActions,
    log: &Mutex<Log>,
) -> Result<response::Body, Box<v1::Error>> {
    let mut log = log.lock().unwrap();
    if let Some(code) = log.audit.agent.refusal {
        return Err(refusal(code, "refused by the test"));
    }
    if log.audit.agent.offered.is_none() {
        return Err(refusal(ErrorCode::NotAvailable, "agent actions are off"));
    }
    log.audit.agent.batches.push(batch);
    Ok(response::Body::Done(v1::Done {}))
}

fn set_opt_out(
    opted_out: Option<bool>,
    log: &Mutex<Log>,
) -> Result<response::Body, Box<v1::Error>> {
    {
        let mut log = log.lock().unwrap();
        if !log.audit.on {
            return Err(refusal(ErrorCode::NotAvailable, "audit is off"));
        }
        log.audit.opted_out = opted_out.unwrap_or(log.audit.opted_out);
    }
    Ok(response::Body::AuditOptOut(status(log).unwrap_or_default()))
}

fn redeem_invite(
    redeem: &v1::RedeemInvite,
    log: &Mutex<Log>,
) -> Result<response::Body, Box<v1::Error>> {
    let user_id = id_bytes(inviter(&redeem.code, log)?);
    let notice = notice(log);
    let confirmed = redeem.confirmed_recorded;
    if let (Some(confirmed), Some(current)) = (confirmed, notice)
        && confirmed != current.recorded
    {
        return Err(Box::new(v1::Error {
            audit: notice,
            ..*refusal(ErrorCode::AuditNoticeChanged, "the audit notice changed")
        }));
    }
    Ok(response::Body::InviteRedeemed(InviteRedeemed {
        user_id,
        audit: notice,
    }))
}

/// The creator of the invite `code`, the same each time it is asked.
fn inviter(code: &str, log: &Mutex<Log>) -> Result<Uuid, Box<v1::Error>> {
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

fn refusal(code: ErrorCode, message: &str) -> Box<v1::Error> {
    Box::new(v1::Error {
        code: code.into(),
        message: message.to_owned(),
        ..Default::default()
    })
}
