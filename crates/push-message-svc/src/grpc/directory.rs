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

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use push_domain::{ComputerId, InMemoryStore, RecordingNotifier, SystemClock};
    use push_proto::internal::v1::directory_server::Directory as _;
    use push_proto::internal::v1::written_since_request::Peer;
    use tonic::Code;

    use super::*;

    #[tokio::test]
    async fn it_names_the_chats_that_got_a_message_since() {
        let messaging = Arc::new(Messaging::new(
            InMemoryStore::default(),
            SystemClock,
            Arc::new(RecordingNotifier::default()),
        ));
        let (owner, session) = (UserId::new(), UserId::new());
        messaging
            .enroll_session_agent(owner, session, ComputerId::new())
            .await
            .unwrap();
        messaging.open_direct(owner, session).await.unwrap();
        let api = DirectoryApi::new(messaging);
        let now = Utc::now().timestamp_micros();
        let hour = 3_600_000_000;
        let ask = async |peers: Vec<(UserId, i64)>| {
            let peers = peers.into_iter().map(|(user, since)| Peer {
                user_id: id_bytes(user.0),
                since,
            });
            let request = WrittenSinceRequest {
                user_id: id_bytes(owner.0),
                peers: peers.collect(),
            };
            let answer = api.written_since(Request::new(request)).await;
            answer.map(|answer| answer.into_inner().user_ids)
        };
        // The chat itself is new, which counts as well as a message.
        let stranger = UserId::new();
        let written = ask(vec![(session, now - hour), (stranger, now - hour)]).await;
        assert_eq!(written.unwrap(), [id_bytes(session.0)]);
        let written = ask(vec![(session, now + hour)]).await;
        assert!(written.unwrap().is_empty());

        let too_many = vec![(session, now); MAX_VISIBLE_USERS + 1];
        let refused = ask(too_many).await.unwrap_err();
        assert_eq!(refused.code(), Code::InvalidArgument);
        let refused = ask(vec![(session, i64::MAX)]).await.unwrap_err();
        assert_eq!(refused.code(), Code::InvalidArgument);
    }
}
