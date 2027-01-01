//! Audit disclosure on the wire (docs/audit-trail.md): the status in `Ready`, the
//! disclosure of conversations and pending contacts, the opt-out request and the flags
//! notification. While audit is off, every field stays unset, so frames are as before.

use push_domain::audit::{AuditDisclosure, AuditReason, AuditSelf};
use push_domain::{
    Clock, ContactState, ConversationId, Event, Messaging, Notifier, Redeem, Store, UserId,
};
use push_proto::internal::v1::IdentifyResponse;
use push_proto::internal::v1::notification::Kind;
use push_proto::v1::{
    self, Capability, Contact, ContactList, ConversationList, DirectOpened, ErrorCode,
    InvitePreview, InviteRedeemed, ListConversations, RedeemInvite, SetAuditOptOut, request,
    response,
};
use push_proto::{error_status, id_bytes};
use tonic::{Code, Status};

use crate::agent_actions;
use crate::convert::{contact_state, domain_error, from_micros, invalid, parse_id};
use crate::grpc::MessagingApi;
use crate::notify::message;
use crate::requests::summary;

/// A conversation's disclosure as the protocol carries it.
pub(crate) fn wire(disclosure: &AuditDisclosure) -> v1::AuditDisclosure {
    let reason = match disclosure.reason {
        AuditReason::MemberAudited => v1::AuditReason::MemberAudited,
        AuditReason::AllOptedOut => v1::AuditReason::AllOptedOut,
        AuditReason::NoAgent => v1::AuditReason::NoAgent,
        AuditReason::AuditOff => v1::AuditReason::AuditOff,
    };
    v1::AuditDisclosure {
        recorded: disclosure.recorded,
        retention_days: disclosure.retention_days,
        reason: reason.into(),
        self_opted_out: disclosure.self_opted_out,
    }
}

fn wire_self(status: AuditSelf) -> v1::AuditSelf {
    v1::AuditSelf {
        enabled: true,
        opt_out_available: status.opt_out_available,
        opted_out: status.opted_out,
        agent_arguments: status.agent_arguments,
    }
}

/// The answer to `Identify` for `user`: the features served, the file limits, and the
/// user's audit status while audit is on.
pub(crate) async fn identified<S: Store, C: Clock, N: Notifier>(
    api: &MessagingApi<S, C, N>,
    user: UserId,
) -> Result<IdentifyResponse, Status> {
    let messaging = &api.messaging;
    let mut capabilities = vec![
        Capability::Reactions.into(),
        Capability::ReactionsSeen.into(),
        Capability::ContactRefusals.into(),
        Capability::Computers.into(),
    ];
    if api.calls.is_some() {
        capabilities.push(Capability::Calls.into());
        capabilities.push(Capability::VideoCalls.into());
    }
    if messaging.attachments_enabled() {
        capabilities.push(Capability::Attachments.into());
    }
    let files = api
        .attachments
        .as_ref()
        .map(|settings| &settings.files)
        .filter(|files| files.enabled && messaging.attachments_enabled());
    let (max_file_bytes, quota_remaining) = match files {
        Some(files) => {
            capabilities.push(Capability::FileAttachments.into());
            let used = messaging
                .attachment_store()
                .storage_used(user)
                .await
                .map_err(domain_error)?;
            (files.max_bytes, files.quota_remaining(used))
        }
        None => (0, None),
    };
    let audit = messaging.audit_self(user).await.map_err(domain_error)?;
    if audit.is_some() {
        capabilities.push(Capability::AuditDisclosure.into());
    }
    if audit.is_some_and(|status| status.agent_actions) {
        capabilities.push(Capability::AgentActions.into());
    }
    let is_session = messaging
        .is_session_agent(user)
        .await
        .map_err(domain_error)?;
    if is_session {
        capabilities.push(Capability::WorkFinished.into());
    }
    Ok(IdentifyResponse {
        capabilities,
        audit: audit.map(wire_self),
        attachment_max_file_bytes: max_file_bytes,
        attachment_quota_remaining: quota_remaining,
        one_device: is_session,
    })
}

/// `ListConversations`: the summaries, each with its disclosure while audit is on.
pub(crate) async fn conversations<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    user: UserId,
    list: ListConversations,
) -> Result<response::Body, Status> {
    let since = list.changed_since.map(from_micros).transpose()?;
    let summaries = messaging
        .list_conversations_with(user, since, list.include_hidden)
        .await
        .map_err(domain_error)?;
    let ids: Vec<_> = summaries.iter().map(|one| one.conversation_id).collect();
    let disclosed = messaging
        .audit_disclosures(user, &ids)
        .await
        .map_err(domain_error)?;
    let conversations = summaries
        .into_iter()
        .map(|one| {
            let audit = disclosed.get(&one.conversation_id).map(wire);
            v1::ConversationSummary {
                audit,
                ..summary(one)
            }
        })
        .collect();
    Ok(response::Body::Conversations(ConversationList {
        conversations,
    }))
}

/// `OpenDirect`: the conversation, with the notice to show before the first message.
pub(crate) async fn open_direct<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    user: UserId,
    peer_user_id: &[u8],
) -> Result<response::Body, Status> {
    let peer = parse_id(peer_user_id, "peer_user_id", UserId)?;
    let opened = messaging
        .open_direct(user, peer)
        .await
        .map_err(domain_error)?;
    let disclosed = messaging
        .audit_disclosures(user, &[opened])
        .await
        .map_err(domain_error)?;
    Ok(response::Body::DirectOpened(DirectOpened {
        conversation_id: id_bytes(opened.0),
        audit: disclosed.get(&opened).map(wire),
    }))
}

/// `ContactRequest`: the caller's view of the relationship, with the notice when the
/// request made them contacts.
pub(crate) async fn contact_request<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    user: UserId,
    user_id: Vec<u8>,
) -> Result<response::Body, Status> {
    let peer = parse_id(&user_id, "user_id", UserId)?;
    let state = messaging
        .contact_request(user, peer)
        .await
        .map_err(domain_error)?;
    let audit = match state {
        ContactState::Accepted => pair(messaging, user, peer).await?,
        _ => None,
    };
    Ok(response::Body::Contact(Contact {
        user_id,
        state: contact_state(Some(state)).into(),
        audit,
    }))
}

/// `ListContacts`: each request the caller may accept carries its notice.
pub(crate) async fn list_contacts<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    user: UserId,
) -> Result<response::Body, Status> {
    let contacts = messaging.list_contacts(user).await.map_err(domain_error)?;
    let waiting: Vec<UserId> = contacts
        .iter()
        .filter(|contact| contact.state == ContactState::RequestedIn)
        .map(|contact| contact.user_id)
        .collect();
    let disclosed = messaging
        .audit_pair_disclosures(user, &waiting)
        .await
        .map_err(domain_error)?;
    let contacts = contacts
        .into_iter()
        .map(|contact| Contact {
            user_id: id_bytes(contact.user_id.0),
            state: contact_state(Some(contact.state)).into(),
            audit: disclosed.get(&contact.user_id).map(wire),
        })
        .collect();
    Ok(response::Body::Contacts(ContactList { contacts }))
}

/// `RedeemInvite`: the invite's creator, now a contact, with the notice as of the redeem.
/// A redeem that confirmed a notice that changed since is `AUDIT_NOTICE_CHANGED` with the
/// current notice, and changes nothing.
pub(crate) async fn redeem_invite<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    user: UserId,
    redeem: RedeemInvite,
) -> Result<response::Body, Status> {
    let redeemed = messaging
        .redeem_invite_seen(user, &redeem.code, redeem.confirmed_recorded)
        .await
        .map_err(domain_error)?;
    let creator = match redeemed {
        Redeem::Contact(creator) => creator,
        Redeem::NoticeChanged(now) => return Err(notice_changed(&now)),
    };
    Ok(response::Body::InviteRedeemed(InviteRedeemed {
        user_id: id_bytes(creator.0),
        audit: pair(messaging, user, creator).await?,
    }))
}

/// `PreviewInvite`: the invite's creator, with the notice to show before redeeming.
pub(crate) async fn preview_invite<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    user: UserId,
    code: &str,
) -> Result<response::Body, Status> {
    let creator = messaging
        .preview_invite(user, code)
        .await
        .map_err(domain_error)?;
    Ok(response::Body::InvitePreview(InvitePreview {
        user_id: id_bytes(creator.0),
        audit: pair(messaging, user, creator).await?,
    }))
}

/// The refusal of a redeem whose confirmed notice changed: it carries the current notice.
/// The same frame would be refused again, so it is not retryable; the client redeems again
/// once the user confirmed the new notice.
fn notice_changed(now: &AuditDisclosure) -> Status {
    let error = v1::Error {
        code: ErrorCode::AuditNoticeChanged.into(),
        message: "the audit notice changed since it was confirmed".to_owned(),
        retryable: false,
        audit: Some(wire(now)),
        ..v1::Error::default()
    };
    error_status(Code::FailedPrecondition, error)
}

/// The requests about audit: the opt-out, the preview of an invite's notice, and an agent's
/// action records.
pub(crate) async fn audit_request<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    user: UserId,
    body: request::Body,
) -> Result<response::Body, Status> {
    match body {
        request::Body::SetAuditOptOut(set) => opt_out(messaging, user, set).await,
        request::Body::PreviewInvite(preview) => {
            preview_invite(messaging, user, &preview.code).await
        }
        request::Body::RecordAgentActions(record) => {
            agent_actions::record(messaging, user, record).await
        }
        _ => Err(invalid("not an audit request")),
    }
}

/// `SetAuditOptOut`: the caller's status after the change.
pub(crate) async fn opt_out<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    user: UserId,
    request: SetAuditOptOut,
) -> Result<response::Body, Status> {
    let status = messaging
        .set_audit_opt_out(user, request.opted_out)
        .await
        .map_err(domain_error)?;
    Ok(response::Body::AuditOptOut(wire_self(status)))
}

/// The disclosure of a direct conversation of `user` with `peer`, while audit is on.
async fn pair<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    user: UserId,
    peer: UserId,
) -> Result<Option<v1::AuditDisclosure>, Status> {
    let disclosed = messaging
        .audit_pair_disclosures(user, &[peer])
        .await
        .map_err(domain_error)?;
    Ok(disclosed.get(&peer).map(wire))
}

/// The notifications of an event that carries an audit disclosure; none for any other.
pub(crate) fn notifications(event: &Event) -> Vec<(String, Vec<u8>)> {
    let Event::AuditFlags {
        user,
        conversation,
        hidden,
        peer_deleted,
        audit,
    } = event
    else {
        return Vec::new();
    };
    let shown = (*hidden, *peer_deleted);
    vec![flags(*user, *conversation, shown, Some(wire(audit)))]
}

/// The notification of `user`'s flags of `conversation`: `(hidden, peer_deleted)`, and the
/// audit disclosure when it changed.
pub(crate) fn flags(
    user: UserId,
    conversation: ConversationId,
    (hidden, peer_deleted): (bool, bool),
    audit: Option<v1::AuditDisclosure>,
) -> (String, Vec<u8>) {
    let flags = v1::ConversationFlags {
        conversation_id: id_bytes(conversation.0),
        hidden,
        peer_deleted,
        audit,
    };
    message(user.0, Kind::ConversationFlags(flags))
}

#[cfg(test)]
mod files_tests;
#[cfg(test)]
mod tests;
