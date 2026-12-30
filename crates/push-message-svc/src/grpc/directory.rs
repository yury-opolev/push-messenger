//! The `Directory` service: what auth-svc asks about the people that a user knows.

use std::sync::Arc;

use push_domain::{Clock, Messaging, Notifier, Store, UserId};
use push_proto::id_bytes;
use push_proto::internal::v1::{
    VisibleUsersRequest, VisibleUsersResponse, WrittenSinceRequest, WrittenSinceResponse,
    directory_server,
};
use tonic::{Request, Response, Status};

use crate::convert::{domain_error, from_micros, invalid, parse_id};

/// The `Directory` service: whose profiles a user may see, for auth-svc's
/// `GET /v1/users?ids=…` (see [`Messaging::visible_users`]).
pub struct DirectoryApi<S, C, N> {
    messaging: Arc<Messaging<S, C, N>>,
}

impl<S, C, N> DirectoryApi<S, C, N> {
    pub fn new(messaging: Arc<Messaging<S, C, N>>) -> Self {
        Self { messaging }
    }
}

/// Most user ids one `VisibleUsers` call may ask about.
pub const MAX_VISIBLE_USERS: usize = 100;

#[tonic::async_trait]
impl<S, C, N> directory_server::Directory for DirectoryApi<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    async fn visible_users(
        &self,
        request: Request<VisibleUsersRequest>,
    ) -> Result<Response<VisibleUsersResponse>, Status> {
        let request = request.into_inner();
        let user = parse_id(&request.user_id, "user_id", UserId)?;
        if request.user_ids.len() > MAX_VISIBLE_USERS {
            return Err(invalid(format!(
                "user_ids: at most {MAX_VISIBLE_USERS} ids"
            )));
        }
        let candidates = request
            .user_ids
            .iter()
            .map(|id| parse_id(id, "user_ids", UserId))
            .collect::<Result<Vec<_>, _>>()?;
        let visible = self
            .messaging
            .visible_users(user, &candidates)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(VisibleUsersResponse {
            user_ids: visible.iter().map(|user| id_bytes(user.0)).collect(),
        }))
    }

    async fn written_since(
        &self,
        request: Request<WrittenSinceRequest>,
    ) -> Result<Response<WrittenSinceResponse>, Status> {
        written_since(&self.messaging, &request.into_inner()).await
    }
}

/// `Directory.WrittenSince`: which direct chats of a user got a message lately.
async fn written_since<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    request: &WrittenSinceRequest,
) -> Result<Response<WrittenSinceResponse>, Status> {
    let user = parse_id(&request.user_id, "user_id", UserId)?;
    if request.peers.len() > MAX_VISIBLE_USERS {
        return Err(invalid(format!("peers: at most {MAX_VISIBLE_USERS}")));
    }
    let peers = request.peers.iter().map(|peer| {
        let user = parse_id(&peer.user_id, "peers", UserId)?;
        Ok((user, from_micros(peer.since)?))
    });
    let peers = peers.collect::<Result<Vec<_>, Status>>()?;
    let written = messaging.written_since(user, &peers).await;
    let written = written.map_err(domain_error)?;
    Ok(Response::new(WrittenSinceResponse {
        user_ids: written.iter().map(|user| id_bytes(user.0)).collect(),
    }))
}
