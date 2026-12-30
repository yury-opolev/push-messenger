use std::sync::Arc;

use push_domain::{Clock, ComputerId, Messaging, Notifier, Store, UserId};
use push_proto::internal::v1::AccountAgent;
use tonic::Status;
use uuid::Uuid;

use crate::convert::{domain_error, parse_id};

/// The worker's account API, with an opaque identity for this serving instance.
pub struct AccountsApi<S, C, N> {
    pub(super) messaging: Arc<Messaging<S, C, N>>,
    pub(super) boot_id: Uuid,
}

impl<S, C, N> AccountsApi<S, C, N> {
    pub fn new(messaging: Arc<Messaging<S, C, N>>) -> Self {
        Self {
            messaging,
            boot_id: Uuid::now_v7(),
        }
    }
}

impl<S: Store, C: Clock, N: Notifier> AccountsApi<S, C, N> {
    /// Enrolls the agent, as one of a session when the request names a computer.
    pub(super) async fn enroll(&self, request: AccountAgent) -> Result<(), Status> {
        let agent = parse_id(&request.user_id, "user_id", UserId)?;
        let owner = parse_id(&request.owner_user_id, "owner_user_id", UserId)?;
        if request.computer_id.is_empty() {
            return self
                .messaging
                .enroll_agent(owner, agent)
                .await
                .map_err(domain_error);
        }
        let computer = parse_id(&request.computer_id, "computer_id", ComputerId)?;
        self.messaging
            .enroll_session_agent(owner, agent, computer)
            .await
            .map_err(domain_error)
    }
}
