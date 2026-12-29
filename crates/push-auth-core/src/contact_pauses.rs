//! The pauses of contact requests (docs/contact-requests.md). message-svc keeps them; an
//! operator ends one through the admin API.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_proto::id_bytes;
use push_proto::internal::v1::EndContactPauseRequest;
use push_proto::internal::v1::contact_pauses_client::ContactPausesClient;
use uuid::Uuid;

use crate::directory::MessageSvc;
use crate::error::AuthError;

/// Ends pauses of contact requests.
#[async_trait]
pub trait ContactPauses: Send + Sync + std::fmt::Debug {
    /// Ends the pause of `user`. Returns when it would have ended; `None` when there was none.
    async fn end(&self, user: Uuid) -> Result<Option<DateTime<Utc>>, AuthError>;
}

/// message-svc's `ContactPauses` API over gRPC.
#[derive(Debug, Clone)]
pub struct GrpcContactPauses {
    client: ContactPausesClient<MessageSvc>,
}

impl GrpcContactPauses {
    /// A client over an existing channel to message-svc.
    pub(crate) fn over(channel: MessageSvc) -> Self {
        Self {
            client: ContactPausesClient::new(channel),
        }
    }
}

#[async_trait]
impl ContactPauses for GrpcContactPauses {
    async fn end(&self, user: Uuid) -> Result<Option<DateTime<Utc>>, AuthError> {
        let request = EndContactPauseRequest {
            user_id: id_bytes(user),
        };
        let reply = self.client.clone().end(request).await.map_err(|status| {
            tracing::warn!(code = ?status.code(), "message-svc did not end a contact pause");
            AuthError::Unavailable
        })?;
        Ok(reply
            .into_inner()
            .paused_until
            .and_then(DateTime::from_timestamp_micros))
    }
}

/// Without message-svc: every answer is `Unavailable`.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoContactPauses;

#[async_trait]
impl ContactPauses for NoContactPauses {
    async fn end(&self, _user: Uuid) -> Result<Option<DateTime<Utc>>, AuthError> {
        Err(AuthError::Unavailable)
    }
}
