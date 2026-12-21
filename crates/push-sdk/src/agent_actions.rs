//! Agent action records (docs/audit-trail.md): what an agent's bridge sends so the audit
//! trail holds its turns, tool calls, MCP calls and permission prompts.
//!
//! The messages are the protocol's own, re-exported here. A batch has no outbox: the
//! bridge keeps its events and sends the same batch again until it is answered.

use std::sync::Mutex;

use push_proto::v1::{self, Capability, request};
pub use push_proto::v1::{
    AgentAction, AgentLoopPaused, AgentMcpCall, AgentMcpStatus, AgentOutcome, AgentPermission,
    AgentPermissionDecision, AgentProvenance, AgentToolCall, AgentTurn, AgentTurnPhase,
    ClientVersions, agent_action,
};
use uuid::Uuid;

use crate::SdkError;

/// What the server accepts of agent actions on the serving connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentActionsOffer {
    /// The server keeps tool arguments (`content: full`). Send arguments only then.
    pub arguments: bool,
}

/// Actions sent together. The server records a batch once: a batch sent again with the same
/// `batch_id` is answered and records nothing.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordBatch {
    pub batch_id: Uuid,
    /// At most 100.
    pub actions: Vec<AgentAction>,
    /// The software of the bridge. Send it with the first batch of each connection, even
    /// with no actions, so the server knows the agent reports.
    pub versions: Option<ClientVersions>,
    /// Actions dropped since the last batch because the bridge's buffer was full.
    pub dropped: u32,
}

impl RecordBatch {
    /// The request, unless it would not fit in a frame: that is invalid, and the caller
    /// splits the batch.
    pub(crate) fn into_request(self) -> Result<request::Body, SdkError> {
        let batch = v1::RecordAgentActions {
            batch_id: self.batch_id.as_bytes().to_vec(),
            actions: self.actions,
            versions: self.versions,
            dropped: self.dropped,
        };
        if !batch.fits_in_frame() {
            return Err(SdkError::Invalid(
                "the batch is bigger than a frame: split it".to_owned(),
            ));
        }
        Ok(request::Body::RecordAgentActions(batch))
    }
}

/// What the serving connection offers, shared between the connection and the client.
#[derive(Default)]
pub(crate) struct OfferSlot(Mutex<Option<AgentActionsOffer>>);

impl OfferSlot {
    pub fn get(&self) -> Option<AgentActionsOffer> {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn set(&self, offer: Option<AgentActionsOffer>) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = offer;
    }
}

/// The offer in `ready`: only for a client that advertised agent actions.
pub(crate) fn offered(advertised: bool, ready: &v1::Ready) -> Option<AgentActionsOffer> {
    let served = ready
        .capabilities
        .contains(&Capability::AgentActions.into());
    (advertised && served).then(|| AgentActionsOffer {
        arguments: ready.audit.is_some_and(|audit| audit.agent_arguments),
    })
}

/// The error of a batch while the connection does not offer agent actions.
pub(crate) fn not_available() -> SdkError {
    SdkError::Server {
        code: "not_available".to_owned(),
        message: "agent actions are not available on this connection".to_owned(),
        retryable: false,
        retry_after_s: None,
        action_id: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(capabilities: &[Capability], arguments: bool) -> v1::Ready {
        v1::Ready {
            capabilities: capabilities.iter().map(|one| (*one).into()).collect(),
            audit: Some(v1::AuditSelf {
                enabled: true,
                agent_arguments: arguments,
                ..v1::AuditSelf::default()
            }),
            ..v1::Ready::default()
        }
    }

    #[test]
    fn the_offer_needs_the_server_and_the_client_and_names_the_arguments() {
        let serving = ready(&[Capability::AgentActions], true);
        let metadata = ready(&[Capability::AgentActions], false);
        let old_server = ready(&[Capability::AuditDisclosure], true);

        assert_eq!(
            offered(true, &serving),
            Some(AgentActionsOffer { arguments: true })
        );
        assert_eq!(
            offered(true, &metadata),
            Some(AgentActionsOffer { arguments: false })
        );
        assert_eq!(offered(false, &serving), None);
        assert_eq!(offered(true, &old_server), None);
    }

    #[test]
    fn a_batch_is_the_request_with_its_id_versions_and_count() {
        let batch = RecordBatch {
            batch_id: Uuid::now_v7(),
            actions: vec![AgentAction::default()],
            versions: Some(ClientVersions::default()),
            dropped: 4,
        };

        let request::Body::RecordAgentActions(sent) = batch.clone().into_request().unwrap() else {
            panic!("a record request");
        };

        assert_eq!(sent.batch_id, batch.batch_id.as_bytes());
        assert_eq!((sent.actions.len(), sent.dropped), (1, 4));
        assert!(sent.versions.is_some());
    }
}
