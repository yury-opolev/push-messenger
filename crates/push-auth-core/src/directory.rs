//! Whose profiles a caller may see (spec §5.5). Only message-svc knows who shares a
//! contact or a conversation, so auth-svc asks its internal `Directory` API, presenting
//! auth-svc's own internal token. Each service keeps its own database.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_credentials::ReloadableSecret;
use push_proto::internal::v1::directory_client::DirectoryClient;
use push_proto::internal::v1::{VisibleUsersRequest, WrittenSinceRequest, written_since_request};
use push_proto::{id, id_bytes};
use tonic::codegen::InterceptedService;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::service::Interceptor;
use tonic::transport::{Channel, Endpoint};
use tonic::{Request, Status};
use uuid::Uuid;

use crate::error::AuthError;

/// How long connecting to message-svc may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// How long one call may take; a profile request waits for it.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// Answers whose profiles a user may see.
#[async_trait]
pub trait Directory: Send + Sync + std::fmt::Debug {
    /// The users among `candidates` whose profiles `caller` may see. `Unavailable` when
    /// there is no answer: no profile is shown without one.
    async fn visible_users(
        &self,
        caller: Uuid,
        candidates: &[Uuid],
    ) -> Result<Vec<Uuid>, AuthError>;

    /// The users among `peers` (at most 100) whose direct chat with `user` got a message after
    /// the time beside them. None without message-svc.
    async fn written_since(
        &self,
        user: Uuid,
        peers: &[(Uuid, DateTime<Utc>)],
    ) -> Result<Vec<Uuid>, AuthError> {
        let _ = (user, peers);
        Ok(Vec::new())
    }
}

/// A channel to message-svc's internal API for auth-svc (`Directory`, `Templates`) that
/// presents auth-svc's internal token on every call.
pub(crate) type MessageSvc = InterceptedService<Channel, Bearer>;

/// A channel to message-svc at `url` (`http://host:50053`) presenting `token`, auth-svc's
/// internal token for its APIs. It connects on first use and reconnects by itself, so
/// auth-svc starts without waiting for message-svc. Clones share the connection.
pub(crate) fn message_svc(url: &str, token: &str) -> Result<MessageSvc, String> {
    message_svc_with_bearer(url, ReloadableSecret::fixed(bearer(token)?))
}

/// `authorization` metadata presenting `token`, never indexed by HTTP/2 or shown in header
/// dumps.
pub(crate) fn bearer(token: &str) -> Result<MetadataValue<Ascii>, String> {
    let mut bearer: MetadataValue<Ascii> = format!("Bearer {token}")
        .parse()
        .map_err(|_| "the Directory token cannot be sent as metadata".to_owned())?;
    bearer.set_sensitive(true);
    Ok(bearer)
}

/// Like [`message_svc`], presenting the current value of `bearer` (see [`bearer`]) on
/// every call, so a reloaded token is used at once.
pub(crate) fn message_svc_with_bearer(
    url: &str,
    bearer: ReloadableSecret<MetadataValue<Ascii>>,
) -> Result<MessageSvc, String> {
    let channel = Endpoint::from_shared(url.to_owned())
        .map_err(|_| "not a valid message-svc URL".to_owned())?
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(CALL_TIMEOUT)
        .connect_lazy();
    Ok(InterceptedService::new(channel, Bearer(bearer)))
}

/// message-svc's `Directory` API over gRPC.
#[derive(Debug, Clone)]
pub struct GrpcDirectory {
    client: DirectoryClient<MessageSvc>,
}

impl GrpcDirectory {
    /// A client for message-svc's Directory API at `url` (`http://host:50053`) that presents `token`,
    /// auth-svc's internal token for this API. It connects on first use and reconnects by
    /// itself, so auth-svc starts without waiting for message-svc.
    pub fn new(url: &str, token: &str) -> Result<Self, String> {
        Ok(Self::over(message_svc(url, token)?))
    }

    /// A client over an existing channel to message-svc.
    pub(crate) fn over(channel: MessageSvc) -> Self {
        Self {
            client: DirectoryClient::new(channel),
        }
    }
}

#[async_trait]
impl Directory for GrpcDirectory {
    async fn visible_users(
        &self,
        caller: Uuid,
        candidates: &[Uuid],
    ) -> Result<Vec<Uuid>, AuthError> {
        let request = VisibleUsersRequest {
            user_id: id_bytes(caller),
            user_ids: candidates.iter().map(|user| id_bytes(*user)).collect(),
        };
        let response = self
            .client
            .clone()
            .visible_users(request)
            .await
            .map_err(|status| unavailable(status.code()))?;
        response
            .into_inner()
            .user_ids
            .iter()
            .map(|user| id(user).map_err(|_| unavailable(tonic::Code::Internal)))
            .collect()
    }

    async fn written_since(
        &self,
        user: Uuid,
        peers: &[(Uuid, DateTime<Utc>)],
    ) -> Result<Vec<Uuid>, AuthError> {
        let peers = peers
            .iter()
            .map(|(peer, since)| written_since_request::Peer {
                user_id: id_bytes(*peer),
                since: since.timestamp_micros(),
            });
        let request = WrittenSinceRequest {
            user_id: id_bytes(user),
            peers: peers.collect(),
        };
        let answer = self.client.clone().written_since(request).await;
        let written = answer.map_err(|status| unavailable(status.code()))?;
        let written = written.into_inner().user_ids;
        written
            .iter()
            .map(|user| id(user).map_err(|_| unavailable(tonic::Code::Internal)))
            .collect()
    }
}

fn unavailable(code: tonic::Code) -> AuthError {
    tracing::warn!(?code, "message-svc's Directory API did not answer");
    AuthError::Unavailable
}

/// Without message-svc: every answer is `Unavailable`, so no profile is shown. For an
/// auth-svc started without `PUSH_MESSAGE_SVC_URL`.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoDirectory;

#[async_trait]
impl Directory for NoDirectory {
    async fn visible_users(
        &self,
        _caller: Uuid,
        _candidates: &[Uuid],
    ) -> Result<Vec<Uuid>, AuthError> {
        Err(AuthError::Unavailable)
    }
}

/// Adds auth-svc's internal token, as `authorization: Bearer <token>`, to every call: its
/// value at the time of the call.
#[derive(Clone)]
pub(crate) struct Bearer(ReloadableSecret<MetadataValue<Ascii>>);

impl std::fmt::Debug for Bearer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Bearer(<redacted>)")
    }
}

impl Interceptor for Bearer {
    fn call(&mut self, mut request: Request<()>) -> Result<Request<()>, Status> {
        let bearer = MetadataValue::clone(&self.0.current());
        request.metadata_mut().insert("authorization", bearer);
        Ok(request)
    }
}

#[cfg(test)]
mod tests {
    use push_proto::internal::v1::VisibleUsersResponse;
    use push_proto::internal::v1::directory_server::{self, DirectoryServer};
    use tokio::net::TcpListener;
    use tokio_stream::wrappers::TcpListenerStream;
    use tonic::Response;

    use push_proto::internal::v1::WrittenSinceResponse;

    use super::*;

    const TOKEN: &str = "directory-token-for-the-auth-tests";

    /// A message-svc that lets everyone see the first candidate, and checks the token.
    struct FirstOnly;

    #[tonic::async_trait]
    impl directory_server::Directory for FirstOnly {
        async fn visible_users(
            &self,
            request: Request<VisibleUsersRequest>,
        ) -> Result<Response<VisibleUsersResponse>, Status> {
            let presented = request.metadata().get("authorization").cloned();
            if presented.as_ref().and_then(|value| value.to_str().ok())
                != Some(format!("Bearer {TOKEN}").as_str())
            {
                return Err(Status::unauthenticated("wrong token"));
            }
            let request = request.into_inner();
            Ok(Response::new(VisibleUsersResponse {
                user_ids: request.user_ids.into_iter().take(1).collect(),
            }))
        }

        /// The first peer got a message, if its time went through as it was.
        async fn written_since(
            &self,
            request: Request<WrittenSinceRequest>,
        ) -> Result<Response<WrittenSinceResponse>, Status> {
            let peers = request.into_inner().peers;
            let first = peers.into_iter().filter(|peer| peer.since == 7).take(1);
            Ok(Response::new(WrittenSinceResponse {
                user_ids: first.map(|peer| peer.user_id).collect(),
            }))
        }
    }

    async fn message_svc() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(DirectoryServer::new(FirstOnly))
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        url
    }

    #[tokio::test]
    async fn the_directory_is_asked_with_the_token_and_refusals_are_unavailable() {
        let url = message_svc().await;
        let (caller, first, second) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let directory = GrpcDirectory::new(&url, TOKEN).unwrap();
        assert_eq!(
            directory.visible_users(caller, &[first, second]).await,
            Ok(vec![first])
        );
        let since = DateTime::from_timestamp_micros(7).unwrap();
        assert_eq!(
            directory
                .written_since(caller, &[(first, since), (second, since)])
                .await,
            Ok(vec![first])
        );
        let wrong = GrpcDirectory::new(&url, "another-token-of-the-right-length").unwrap();
        assert_eq!(
            wrong.visible_users(caller, &[first]).await,
            Err(AuthError::Unavailable)
        );
        let unreachable = GrpcDirectory::new("http://127.0.0.1:1", TOKEN).unwrap();
        assert_eq!(
            unreachable.visible_users(caller, &[first]).await,
            Err(AuthError::Unavailable)
        );
        assert!(!format!("{directory:?}").contains(TOKEN));
        assert_eq!(
            NoDirectory.visible_users(caller, &[first]).await,
            Err(AuthError::Unavailable)
        );
    }
}
