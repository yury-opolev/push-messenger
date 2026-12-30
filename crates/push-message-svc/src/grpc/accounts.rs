use std::sync::Arc;

use push_domain::{Clock, ComputerId, Messaging, Notifier, Store, UserId};
use push_proto::internal::v1::{AccountAgent, AccountUser, AccountsResponse, ArchivedSession};
use tonic::{Response, Status};
use uuid::Uuid;

use crate::convert::{domain_error, from_micros, parse_id};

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
    pub(super) async fn enroll(
        &self,
        request: AccountAgent,
    ) -> Result<Response<AccountsResponse>, Status> {
        let agent = parse_id(&request.user_id, "user_id", UserId)?;
        let owner = parse_id(&request.owner_user_id, "owner_user_id", UserId)?;
        let enrolled = if request.computer_id.is_empty() {
            self.messaging.enroll_agent(owner, agent).await
        } else {
            let computer = parse_id(&request.computer_id, "computer_id", ComputerId)?;
            self.messaging
                .enroll_session_agent(owner, agent, computer)
                .await
        };
        enrolled.map_err(domain_error)?;
        Ok(Response::new(AccountsResponse {}))
    }

    /// Tells the devices of a person that the computers or the sessions changed.
    pub(super) async fn tell_owner(
        &self,
        owner: &AccountUser,
    ) -> Result<Response<AccountsResponse>, Status> {
        let owner = parse_id(&owner.user_id, "user_id", UserId)?;
        self.messaging.computers_changed(owner).await;
        Ok(Response::new(AccountsResponse {}))
    }

    /// Takes the owner's chat with the agent of a session out of the owner's list, or puts it
    /// back.
    pub(super) async fn archive(
        &self,
        session: &ArchivedSession,
    ) -> Result<Response<AccountsResponse>, Status> {
        let agent = parse_id(&session.user_id, "user_id", UserId)?;
        let owner = parse_id(&session.owner_user_id, "owner_user_id", UserId)?;
        let since = session.archived_at.map(from_micros).transpose()?;
        self.messaging
            .session_archived((owner, agent), since)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(AccountsResponse {}))
    }
}
