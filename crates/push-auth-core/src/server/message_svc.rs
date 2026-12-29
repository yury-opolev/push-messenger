//! The APIs that auth-svc asks message-svc.

use std::sync::Arc;

use axum::Router;

use crate::admin::{AdminApi, admin_router};
use crate::calls::{CallLog, GrpcCalls, NoCalls};
use crate::config::Config;
use crate::contact_pauses::{ContactPauses, GrpcContactPauses, NoContactPauses};
use crate::directory::{
    Directory, GrpcDirectory, MessageSvc, NoDirectory, message_svc_with_bearer,
};
use crate::owners::{AgentOwnerApi, GrpcAgentOwners, NoAgentOwners};
use crate::push_subscriptions::{GrpcPushSubscriptions, NoPushSubscriptions, PushSubscriptions};
use crate::secrets::Secrets;
use crate::templates::{GrpcTemplates, NoTemplates, TemplateRegistry};

/// The admin routes, with what they ask message-svc.
pub(super) fn admin_routes(
    admin: AdminApi,
    templates: Arc<dyn TemplateRegistry>,
    pauses: Arc<dyn ContactPauses>,
) -> Router {
    admin_router(admin.with_templates(templates).with_contact_pauses(pauses))
}

pub(super) struct MessageSvcApis {
    pub directory: Arc<dyn Directory>,
    pub templates: Arc<dyn TemplateRegistry>,
    pub call_history: Arc<dyn CallLog>,
    pub agent_owners: Arc<dyn AgentOwnerApi>,
    pub push_subscriptions: Arc<dyn PushSubscriptions>,
    pub contact_pauses: Arc<dyn ContactPauses>,
}

impl MessageSvcApis {
    pub fn new(config: &Config, secrets: &Secrets) -> Result<Self, String> {
        if let (Some(url), Some(bearer)) = (&config.message_svc_url, &secrets.directory) {
            return Ok(Self::over(&message_svc_with_bearer(url, bearer.clone())?));
        }
        tracing::warn!(
            "PUSH_MESSAGE_SVC_URL is not set: GET /v1/users, the template routes and \
             the call history answer 503, since only message-svc knows whose profiles \
             a user may see and keeps the templates and calls; web push is off"
        );
        Ok(Self::none())
    }

    /// One channel for every API: they are served on the same listener.
    fn over(channel: &MessageSvc) -> Self {
        Self {
            directory: Arc::new(GrpcDirectory::over(channel.clone())),
            templates: Arc::new(GrpcTemplates::over(channel.clone())),
            call_history: Arc::new(GrpcCalls::over(channel.clone())),
            agent_owners: Arc::new(GrpcAgentOwners::over(channel.clone())),
            push_subscriptions: Arc::new(GrpcPushSubscriptions::over(channel.clone())),
            contact_pauses: Arc::new(GrpcContactPauses::over(channel.clone())),
        }
    }

    fn none() -> Self {
        Self {
            directory: Arc::new(NoDirectory),
            templates: Arc::new(NoTemplates),
            call_history: Arc::new(NoCalls),
            agent_owners: Arc::new(NoAgentOwners),
            push_subscriptions: Arc::new(NoPushSubscriptions),
            contact_pauses: Arc::new(NoContactPauses),
        }
    }
}

#[cfg(test)]
mod tests {
    use push_credentials::SecretReloader;
    use uuid::Uuid;

    use super::*;
    use crate::devices::Caller;
    use crate::error::AuthError;

    /// The answer about web push of an auth-svc with `more` in its environment.
    async fn answer(more: &[(&str, &str)]) -> AuthError {
        let key = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";
        let mut variables = vec![
            ("PUSH_DATABASE_URL", "postgres://db/auth"),
            ("PUSH_REDIS_URL", "redis://redis:6379"),
            ("PUSH_AUTH_PUBLIC_URL", "https://api.example.com"),
            (
                "PUSH_AUTH_TOKEN_AUDIENCE",
                "wss://api.example.com/v1/socket",
            ),
            ("PUSH_AUTH_SIGNING_KEY", key),
            (
                "PUSH_AUTH_LINK_KEY",
                "CAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAg=",
            ),
        ];
        variables.extend_from_slice(more);
        let value = |name: &str| {
            let found = variables.iter().find(|(key, _)| *key == name);
            found.map(|(_, value)| (*value).to_owned())
        };
        let config = Config::from_lookup(value).unwrap();
        let secrets = Secrets::watch(&config, &SecretReloader::new(None)).unwrap();
        let apis = MessageSvcApis::new(&config, &secrets).unwrap();
        let caller = Caller {
            user_id: Uuid::from_u128(1),
            device_id: Uuid::from_u128(2),
        };
        apis.push_subscriptions.get(caller).await.unwrap_err()
    }

    #[tokio::test]
    async fn without_message_svc_there_is_no_web_push() {
        assert_eq!(answer(&[]).await, AuthError::NotFound);
    }

    #[tokio::test]
    async fn a_message_svc_that_is_down_is_worth_another_try() {
        let down = [
            ("PUSH_MESSAGE_SVC_URL", "http://127.0.0.1:1"),
            (
                "PUSH_DIRECTORY_TOKEN",
                "directory-token-of-the-server-tests-0123",
            ),
        ];
        assert_eq!(answer(&down).await, AuthError::Unavailable);
    }
}
