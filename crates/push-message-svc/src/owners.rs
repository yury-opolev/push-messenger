//! The `AgentOwners` API (spec 2026-11-06 agent connections and the owner view; spec
//! 2026-11-09 proactive agents): an agent's owner, through auth-svc, reads and sets the
//! agent's policies, acts on its relationships and decides its waiting actions. Also the
//! sweeper of contact requests and actions.

use std::sync::Arc;
use std::time::Duration;

use push_domain::{
    AgentPolicy, AgentSettings, AttachmentId, Clock, ConversationId, ConversationKind,
    MAX_HISTORY_PAGE, MessageId, Messaging, Notifier, OutgoingPolicyChange, OwnerAction, Store,
    UserId,
};
use push_proto::id_bytes;
use push_proto::internal::v1::{
    self as internal, AgentConversations, AgentHistoryRequest, AgentOwnersDone, AgentPeerRequest,
    AgentPolicyReply, AgentRef, AgentSettingsReply, AgentStops, CallHistoryPage,
    OutgoingActionReply, OutgoingActions, ResolveAction, ResolveOutgoingRequest, ResolveRequest,
    SetAgentPolicyRequest, SetInboundRequest, SetOutgoingRequest, WaitingRequest, WaitingRequests,
    agent_owners_server,
};
use push_proto::v1::{self, Contact, ContactList, HistoryPage};
use tokio_util::sync::CancellationToken;
use tonic::{Request, Response, Status};

use crate::attachments::{AttachmentSettings, delivers};
use crate::calls::history::{cursor, entry};
use crate::convert::{
    Viewer, agent_settings, contact_state, domain_error, inbound_policy_from_wire, invalid, micros,
    outgoing_action, outgoing_policy_from_wire, parse_id,
};
use crate::sizes::{HISTORY_BUDGET, newest_within};

/// Serves `AgentOwners` over the messaging service.
pub struct AgentOwnersApi<S, C, N> {
    messaging: Arc<Messaging<S, C, N>>,
    attachments: Option<AttachmentSettings>,
}

impl<S, C, N> AgentOwnersApi<S, C, N> {
    pub fn new(messaging: Arc<Messaging<S, C, N>>) -> Self {
        Self {
            messaging,
            attachments: None,
        }
    }

    pub fn with_attachments(mut self, settings: AttachmentSettings) -> Self {
        self.attachments = Some(settings);
        self
    }
}

impl<S: Store, C: Clock, N: Notifier> AgentOwnersApi<S, C, N> {
    /// The settings of `agent`, and whether its contact requests are paused.
    async fn settings_reply(
        &self,
        agent: UserId,
        settings: &AgentSettings,
    ) -> Result<Response<AgentSettingsReply>, Status> {
        let paused = self.messaging.contact_requests_paused_until(agent).await;
        Ok(Response::new(AgentSettingsReply {
            settings: Some(agent_settings(settings)),
            contact_requests_paused_until: paused.map_err(domain_error)?.map(micros),
        }))
    }
}

/// The owner and the agent of a request.
fn agent_ref(agent: Option<&AgentRef>) -> Result<(UserId, UserId), Status> {
    let agent = agent.ok_or_else(|| invalid("agent is required"))?;
    Ok((
        parse_id(&agent.owner_user_id, "owner_user_id", UserId)?,
        parse_id(&agent.agent_user_id, "agent_user_id", UserId)?,
    ))
}

pub(crate) fn policy_to_wire(policy: AgentPolicy) -> internal::AgentPolicy {
    match policy {
        AgentPolicy::Ask => internal::AgentPolicy::Ask,
        AgentPolicy::AutoOwn => internal::AgentPolicy::AutoOwn,
        AgentPolicy::AutoOwnerContacts => internal::AgentPolicy::AutoOwnerContacts,
        AgentPolicy::AutoAny => internal::AgentPolicy::AutoAny,
        AgentPolicy::RefuseAll => internal::AgentPolicy::RefuseAll,
    }
}

fn policy_from_wire(policy: internal::AgentPolicy) -> Result<AgentPolicy, Status> {
    Ok(match policy {
        internal::AgentPolicy::Ask => AgentPolicy::Ask,
        internal::AgentPolicy::AutoOwn => AgentPolicy::AutoOwn,
        internal::AgentPolicy::AutoOwnerContacts => AgentPolicy::AutoOwnerContacts,
        internal::AgentPolicy::AutoAny => AgentPolicy::AutoAny,
        internal::AgentPolicy::RefuseAll => AgentPolicy::RefuseAll,
        internal::AgentPolicy::Unspecified => return Err(invalid("policy is required")),
    })
}

fn reply(policy: AgentPolicy) -> Response<AgentPolicyReply> {
    Response::new(AgentPolicyReply {
        policy: policy_to_wire(policy).into(),
    })
}

#[tonic::async_trait]
impl<S, C, N> agent_owners_server::AgentOwners for AgentOwnersApi<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    async fn get_policy(
        &self,
        request: Request<AgentRef>,
    ) -> Result<Response<AgentPolicyReply>, Status> {
        let (owner, agent) = agent_ref(Some(request.get_ref()))?;
        let policy = self
            .messaging
            .agent_policy(owner, agent)
            .await
            .map_err(domain_error)?;
        Ok(reply(policy))
    }

    async fn set_policy(
        &self,
        request: Request<SetAgentPolicyRequest>,
    ) -> Result<Response<AgentPolicyReply>, Status> {
        let request = request.into_inner();
        let (owner, agent) = agent_ref(request.agent.as_ref())?;
        let policy = policy_from_wire(request.policy())?;
        let policy = self
            .messaging
            .set_agent_policy(owner, agent, policy)
            .await
            .map_err(domain_error)?;
        Ok(reply(policy))
    }

    async fn list_waiting(
        &self,
        request: Request<AgentRef>,
    ) -> Result<Response<WaitingRequests>, Status> {
        let (owner, agent) = agent_ref(Some(request.get_ref()))?;
        let waiting = self
            .messaging
            .waiting_requests(owner, agent)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(WaitingRequests {
            requests: waiting
                .into_iter()
                .map(|(user, at)| WaitingRequest {
                    user_id: id_bytes(user.0),
                    requested_at: micros(at),
                })
                .collect(),
        }))
    }

    async fn resolve(
        &self,
        request: Request<ResolveRequest>,
    ) -> Result<Response<AgentOwnersDone>, Status> {
        let request = request.into_inner();
        let (owner, agent) = agent_ref(request.agent.as_ref())?;
        let user = parse_id(&request.user_id, "user_id", UserId)?;
        let action = match request.action() {
            ResolveAction::Approve => OwnerAction::Approve,
            ResolveAction::Decline => OwnerAction::Decline,
            ResolveAction::Block => OwnerAction::Block,
            ResolveAction::Unspecified => return Err(invalid("action is required")),
        };
        self.messaging
            .resolve_request(owner, agent, user, action)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(AgentOwnersDone {}))
    }

    async fn list_contacts(
        &self,
        request: Request<AgentRef>,
    ) -> Result<Response<ContactList>, Status> {
        let (owner, agent) = agent_ref(Some(request.get_ref()))?;
        let contacts = self
            .messaging
            .agent_contacts(owner, agent)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(ContactList {
            contacts: contacts
                .into_iter()
                .map(|contact| Contact {
                    user_id: id_bytes(contact.user_id.0),
                    state: contact_state(Some(contact.state)).into(),
                    audit: None,
                })
                .collect(),
        }))
    }

    async fn remove_contact(
        &self,
        request: Request<AgentPeerRequest>,
    ) -> Result<Response<AgentOwnersDone>, Status> {
        let request = request.into_inner();
        let (owner, agent) = agent_ref(request.agent.as_ref())?;
        let user = parse_id(&request.user_id, "user_id", UserId)?;
        self.messaging
            .remove_agent_contact(owner, agent, user)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(AgentOwnersDone {}))
    }

    async fn stop_peer(
        &self,
        request: Request<AgentPeerRequest>,
    ) -> Result<Response<AgentOwnersDone>, Status> {
        let request = request.into_inner();
        let (owner, agent) = agent_ref(request.agent.as_ref())?;
        let peer = parse_id(&request.user_id, "user_id", UserId)?;
        self.messaging
            .stop_agent_peer(owner, agent, peer)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(AgentOwnersDone {}))
    }

    async fn allow_peer(
        &self,
        request: Request<AgentPeerRequest>,
    ) -> Result<Response<AgentOwnersDone>, Status> {
        let request = request.into_inner();
        let (owner, agent) = agent_ref(request.agent.as_ref())?;
        let peer = parse_id(&request.user_id, "user_id", UserId)?;
        self.messaging
            .allow_agent_peer(owner, agent, peer)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(AgentOwnersDone {}))
    }

    async fn list_stops(&self, request: Request<AgentRef>) -> Result<Response<AgentStops>, Status> {
        let (owner, agent) = agent_ref(Some(request.get_ref()))?;
        let peers = self
            .messaging
            .agent_stops(owner, agent)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(AgentStops {
            user_ids: peers.into_iter().map(|peer| id_bytes(peer.0)).collect(),
        }))
    }

    async fn conversations(
        &self,
        request: Request<AgentRef>,
    ) -> Result<Response<AgentConversations>, Status> {
        let (owner, agent) = agent_ref(Some(request.get_ref()))?;
        let conversations = self
            .messaging
            .owner_conversations(owner, agent)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(AgentConversations {
            conversations: conversations
                .into_iter()
                .map(|conversation| internal::AgentConversation {
                    conversation_id: id_bytes(conversation.conversation_id.0),
                    kind: match conversation.kind {
                        ConversationKind::Direct => v1::ConversationKind::Direct,
                        ConversationKind::Group => v1::ConversationKind::Group,
                    }
                    .into(),
                    title: conversation.title,
                    peer_user_id: conversation.peer.map(|peer| id_bytes(peer.0)),
                    peer_owner_user_id: conversation.peer_owner.map(|owner| id_bytes(owner.0)),
                    member_count: conversation.member_count,
                    last_activity_at: micros(conversation.last_activity_at),
                    message_count: conversation.message_count,
                    hidden: conversation.hidden,
                    peer_deleted: conversation.peer_deleted,
                    started_by_agent: conversation.started_by_agent,
                    blocked: conversation.blocked,
                })
                .collect(),
        }))
    }

    async fn history(
        &self,
        request: Request<AgentHistoryRequest>,
    ) -> Result<Response<HistoryPage>, Status> {
        let request = request.into_inner();
        let (owner, agent) = agent_ref(request.agent.as_ref())?;
        let conversation = parse_id(&request.conversation_id, "conversation_id", ConversationId)?;
        let limit = match request.limit {
            0 => MAX_HISTORY_PAGE,
            limit => limit,
        };
        let page = self
            .messaging
            .owner_history(owner, agent, conversation, request.before_seq, limit)
            .await
            .map_err(domain_error)?;
        let (entries, cut) = newest_within(
            delivers(&self.messaging, self.attachments.as_ref(), page.entries).await?,
            HISTORY_BUDGET,
        );
        Ok(Response::new(HistoryPage {
            entries,
            has_more: page.has_more || cut,
            reaction_rev: Some(page.reaction_rev),
        }))
    }

    async fn attachment_link(
        &self,
        request: Request<internal::AgentAttachmentLinkRequest>,
    ) -> Result<Response<v1::AttachmentLinkReply>, Status> {
        let request = request.into_inner();
        let (owner, agent) = agent_ref(request.agent.as_ref())?;
        let conversation = parse_id(&request.conversation_id, "conversation_id", ConversationId)?;
        let message = parse_id(&request.message_id, "message_id", MessageId)?;
        let attachment = parse_id(&request.attachment_id, "attachment_id", AttachmentId)?;
        let target = self
            .messaging
            .owner_attachment_link_target(owner, agent, conversation, message, attachment)
            .await
            .map_err(domain_error)?;
        let settings = self
            .attachments
            .as_ref()
            .ok_or_else(crate::attachments::not_available)?;
        Ok(Response::new(settings.owner_link(
            target.id,
            agent,
            owner,
            self.messaging.now(),
        )))
    }

    async fn call_history(
        &self,
        request: Request<internal::AgentCallHistoryRequest>,
    ) -> Result<Response<CallHistoryPage>, Status> {
        let request = request.into_inner();
        let (owner, agent) = agent_ref(request.agent.as_ref())?;
        let before = request.before.as_ref().map(cursor).transpose()?;
        let rows = self
            .messaging
            .owner_call_history(owner, agent, before, request.limit)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(CallHistoryPage {
            calls: rows.iter().map(entry).collect(),
        }))
    }

    async fn get_settings(
        &self,
        request: Request<AgentRef>,
    ) -> Result<Response<AgentSettingsReply>, Status> {
        let (owner, agent) = agent_ref(Some(request.get_ref()))?;
        let settings = self
            .messaging
            .agent_settings(owner, agent)
            .await
            .map_err(domain_error)?;
        self.settings_reply(agent, &settings).await
    }

    async fn set_outgoing(
        &self,
        request: Request<SetOutgoingRequest>,
    ) -> Result<Response<AgentSettingsReply>, Status> {
        let request = request.into_inner();
        let (owner, agent) = agent_ref(request.agent.as_ref())?;
        let policy = |code: Option<i32>, field| {
            code.map(|code| outgoing_policy_from_wire(code, field))
                .transpose()
        };
        let change = OutgoingPolicyChange {
            requests: policy(request.requests, "requests")?,
            chats: policy(request.chats, "chats")?,
            groups: policy(request.groups, "groups")?,
            calls: policy(request.calls, "calls")?,
        };
        let settings = self
            .messaging
            .set_outgoing_policy(owner, agent, change)
            .await
            .map_err(domain_error)?;
        self.settings_reply(agent, &settings).await
    }

    async fn set_inbound(
        &self,
        request: Request<SetInboundRequest>,
    ) -> Result<Response<AgentSettingsReply>, Status> {
        let request = request.into_inner();
        let (owner, agent) = agent_ref(request.agent.as_ref())?;
        let inbound = inbound_policy_from_wire(request.policy)?;
        let settings = self
            .messaging
            .set_inbound_policy(owner, agent, inbound)
            .await
            .map_err(domain_error)?;
        self.settings_reply(agent, &settings).await
    }

    async fn set_files(
        &self,
        request: Request<SetInboundRequest>,
    ) -> Result<Response<AgentSettingsReply>, Status> {
        let request = request.into_inner();
        let (owner, agent) = agent_ref(request.agent.as_ref())?;
        let files = inbound_policy_from_wire(request.policy)?;
        let settings = self
            .messaging
            .set_files_policy(owner, agent, files)
            .await
            .map_err(domain_error)?;
        self.settings_reply(agent, &settings).await
    }

    async fn list_outgoing(
        &self,
        request: Request<AgentRef>,
    ) -> Result<Response<OutgoingActions>, Status> {
        let (owner, agent) = agent_ref(Some(request.get_ref()))?;
        let actions = self
            .messaging
            .waiting_outgoing(owner, agent)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(OutgoingActions {
            actions: actions
                .iter()
                .map(|action| outgoing_action(action, Viewer::Owner))
                .collect(),
        }))
    }

    async fn resolve_outgoing(
        &self,
        request: Request<ResolveOutgoingRequest>,
    ) -> Result<Response<OutgoingActionReply>, Status> {
        let request = request.into_inner();
        let (owner, agent) = agent_ref(request.agent.as_ref())?;
        let action_id = parse_id(&request.action_id, "action_id", std::convert::identity)?;
        let action = if request.approve {
            self.messaging
                .approve_outgoing(owner, agent, action_id)
                .await
        } else {
            self.messaging
                .decline_outgoing(owner, agent, action_id)
                .await
        }
        .map_err(domain_error)?;
        Ok(Response::new(OutgoingActionReply {
            action: Some(outgoing_action(&action, Viewer::Owner)),
        }))
    }
}

/// Sweeps contact requests and agents' actions every `every` until `shutdown`. Every replica may
/// run it: a sweep is idempotent.
pub async fn run_request_sweeper<S, C, N>(
    messaging: Arc<Messaging<S, C, N>>,
    every: Duration,
    shutdown: CancellationToken,
) where
    S: Store,
    C: Clock,
    N: Notifier,
{
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(every) => {}
        }
        match messaging.sweep_requests().await {
            Ok(0) => {}
            Ok(removed) => tracing::info!(removed, "contact requests nobody can answer removed"),
            Err(error) => tracing::warn!(%error, "sweeping contact requests failed"),
        }
    }
}

#[cfg(test)]
mod tests;
