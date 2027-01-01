//! The web push subscription of a signed-in device: message-svc keeps it, and auth-svc serves
//! it over HTTP ([`crate::push_routes`]). auth-svc calls message-svc's internal
//! `PushSubscriptions` API with the same internal token and channel as `Directory`.
//!
//! The address and the keys are secrets of the device. No `Debug` output, no error and no log
//! line holds them.

use std::fmt;

use async_trait::async_trait;
use push_proto::internal::v1 as internal;
use push_proto::internal::v1::push_subscriptions_client::PushSubscriptionsClient;
use push_proto::{error_from_status, id_bytes};
use serde::{Deserialize, Serialize};
use tonic::{Code, Status};

use crate::devices::Caller;
use crate::directory::{MessageSvc, message_svc};
use crate::error::AuthError;
use crate::rules::Invalid;

/// What a device wants to be told about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushSwitches {
    pub calls: bool,
    pub missed_calls: bool,
    /// Missing in a request means off.
    #[serde(default)]
    pub messages: bool,
    /// The person's own sessions: a question, an end of work and any message. `None` in a request
    /// keeps what is stored.
    pub session_questions: Option<bool>,
    pub session_finished: Option<bool>,
    pub session_messages: Option<bool>,
}

/// What a device needs to know to subscribe, and whether it has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushState {
    /// The server's public key, in base64url.
    pub public_key: String,
    /// `None` while the device is not subscribed.
    pub switches: Option<PushSwitches>,
    /// This message-svc keeps the choices about sessions.
    pub has_session_switches: bool,
}

/// What a browser gave when it subscribed.
#[derive(Clone, PartialEq, Eq)]
pub struct NewPushSubscription {
    pub endpoint: String,
    pub p256dh: Vec<u8>,
    pub auth: Vec<u8>,
    pub switches: PushSwitches,
}

impl fmt::Debug for NewPushSubscription {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NewPushSubscription")
            .field("switches", &self.switches)
            .finish_non_exhaustive()
    }
}

/// message-svc's push subscriptions. The device is always the caller's own, from the access
/// token. `NotFound` while web push is off.
#[async_trait]
pub trait PushSubscriptions: Send + Sync + fmt::Debug {
    async fn get(&self, caller: Caller) -> Result<PushState, AuthError>;
    /// Subscribes the device or renews its subscription; the key of the caller hashes in its
    /// notifications.
    async fn put(
        &self,
        caller: Caller,
        subscription: NewPushSubscription,
    ) -> Result<Vec<u8>, AuthError>;
    /// Removes the subscription. Repeatable.
    async fn delete(&self, caller: Caller) -> Result<(), AuthError>;
}

/// Without message-svc there is no web push.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPushSubscriptions;

#[async_trait]
impl PushSubscriptions for NoPushSubscriptions {
    async fn get(&self, _: Caller) -> Result<PushState, AuthError> {
        Err(AuthError::NotFound)
    }

    async fn put(&self, _: Caller, _: NewPushSubscription) -> Result<Vec<u8>, AuthError> {
        Err(AuthError::NotFound)
    }

    async fn delete(&self, _: Caller) -> Result<(), AuthError> {
        Err(AuthError::NotFound)
    }
}

/// message-svc's `PushSubscriptions` API over gRPC.
#[derive(Debug, Clone)]
pub struct GrpcPushSubscriptions {
    client: PushSubscriptionsClient<MessageSvc>,
}

impl GrpcPushSubscriptions {
    /// A client for message-svc's internal API at `url` presenting `token`, auth-svc's
    /// internal token (the Directory's). It connects on first use.
    pub fn new(url: &str, token: &str) -> Result<Self, String> {
        Ok(Self::over(message_svc(url, token)?))
    }

    /// A client over an existing channel to message-svc.
    pub(crate) fn over(channel: MessageSvc) -> Self {
        Self {
            client: PushSubscriptionsClient::new(channel),
        }
    }
}

fn device_of(caller: Caller) -> internal::PushDevice {
    internal::PushDevice {
        user_id: id_bytes(caller.user_id),
        device_id: id_bytes(caller.device_id),
    }
}

#[async_trait]
impl PushSubscriptions for GrpcPushSubscriptions {
    async fn get(&self, caller: Caller) -> Result<PushState, AuthError> {
        let answer = self.client.clone().get(device_of(caller)).await;
        let state = answer
            .map_err(|status| refused("Get", &status))?
            .into_inner();
        Ok(PushState {
            public_key: state.public_key,
            switches: state.switches.map(|switches| PushSwitches {
                calls: switches.calls,
                missed_calls: switches.missed_calls,
                messages: switches.messages,
                session_questions: switches.session_questions,
                session_finished: switches.session_finished,
                session_messages: switches.session_messages,
            }),
            has_session_switches: state.has_session_switches,
        })
    }

    async fn put(
        &self,
        caller: Caller,
        subscription: NewPushSubscription,
    ) -> Result<Vec<u8>, AuthError> {
        let PushSwitches {
            calls,
            missed_calls,
            messages,
            session_questions,
            session_finished,
            session_messages,
        } = subscription.switches;
        let request = internal::PutPushSubscriptionRequest {
            device: Some(device_of(caller)),
            endpoint: subscription.endpoint,
            p256dh: subscription.p256dh,
            auth: subscription.auth,
            switches: Some(internal::PushSwitches {
                calls,
                missed_calls,
                messages,
                session_questions,
                session_finished,
                session_messages,
            }),
        };
        let answer = self.client.clone().put(request).await;
        let reply = answer.map_err(|status| refused("Put", &status))?;
        Ok(reply.into_inner().who_key)
    }

    async fn delete(&self, caller: Caller) -> Result<(), AuthError> {
        let answer = self.client.clone().delete(device_of(caller)).await;
        answer.map_err(|status| refused("Delete", &status))?;
        Ok(())
    }
}

/// What a wrong field of a subscription must be.
const FIELDS: [Invalid; 3] = [
    Invalid {
        field: "endpoint",
        reason: "expected the https address of a push service that this server uses",
    },
    P256DH,
    AUTH,
];

pub(crate) const P256DH: Invalid = Invalid {
    field: "p256dh",
    reason: "expected a P-256 public key: 65 bytes in base64url",
};

pub(crate) const AUTH: Invalid = Invalid {
    field: "auth",
    reason: "expected 16 bytes in base64url",
};

/// The error for a refusal of message-svc's. `UNIMPLEMENTED` is a message-svc with web push off
/// or without the service. The log gets the code only, and the client words of our own.
fn refused(rpc: &'static str, status: &Status) -> AuthError {
    let message = error_from_status(status).message;
    let wrong_field = FIELDS
        .into_iter()
        .find(|invalid| message.starts_with(&format!("{}: ", invalid.field)));
    match (status.code(), wrong_field) {
        (Code::Unimplemented, _) => AuthError::NotFound,
        (Code::PermissionDenied, _) => AuthError::Unauthorized,
        (Code::InvalidArgument, Some(invalid)) => AuthError::Invalid(invalid),
        (code, _) => {
            tracing::warn!(
                ?code,
                rpc,
                "message-svc's PushSubscriptions API did not answer"
            );
            AuthError::Unavailable
        }
    }
}

#[cfg(test)]
mod tests;
