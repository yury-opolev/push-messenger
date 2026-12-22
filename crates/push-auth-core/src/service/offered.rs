//! What the service offers: its sign-ins by token, in the order of their routes.

use std::sync::Arc;

use super::Auth;
use crate::entra::EntraSignIn;
use crate::identity::Authenticator;

impl Auth {
    /// Every authenticator offered, in this order: Entra ID, `entra-app`, `agent-key`, the
    /// external one, then the OpenID providers.
    pub fn authenticators(&self) -> Vec<Arc<dyn Authenticator>> {
        let mut offered: Vec<Arc<dyn Authenticator>> = Vec::new();
        if let Some(entra) = &self.sign_in.entra {
            offered.push(Arc::new(entra.clone()));
        }
        if let Some(app) = &self.identity.entra_app {
            offered.push(Arc::new(app.clone()));
        }
        if let Some(key) = &self.identity.agent_key {
            offered.push(Arc::new(key.clone()));
        }
        if let Some(external) = &self.identity.external {
            offered.push(external.clone());
        }
        for provider in &self.oidc {
            offered.push(provider.clone());
        }
        offered
    }

    /// The authenticator of `provider`, if it is offered.
    pub fn authenticator(&self, provider: &str) -> Option<Arc<dyn Authenticator>> {
        self.authenticators()
            .into_iter()
            .find(|authenticator| authenticator.provider() == provider)
    }

    /// Whether `route` is the sign-in route of `entra-app`, of an OpenID provider or of the
    /// external authenticator, unless its provider id is `entra` (whose route keeps Entra
    /// ID's events).
    pub(crate) fn is_external_route(&self, route: &str) -> bool {
        (self.identity.entra_app.is_some() && route == "/v1/auth/entra-app")
            || self.identity.external.as_ref().is_some_and(|external| {
                external.provider() != crate::identity::ENTRA_PROVIDER
                    && route.strip_prefix("/v1/auth/") == Some(external.provider())
            })
            || self
                .oidc
                .iter()
                .any(|oidc| route.strip_prefix("/v1/auth/") == Some(oidc.provider()))
    }

    /// Whether an external token validator checks the tokens of `provider`: only the
    /// built-in `entra` and `entra-app` can use one, never an external authenticator.
    pub(crate) fn external_validation(&self, provider: &str) -> bool {
        match provider {
            crate::identity::ENTRA_PROVIDER => self
                .sign_in
                .entra
                .as_ref()
                .is_some_and(EntraSignIn::uses_validator),
            crate::identity::ENTRA_APP_PROVIDER => self
                .identity
                .entra_app
                .as_ref()
                .is_some_and(crate::entra::EntraAppSignIn::uses_validator),
            _ => false,
        }
    }
}
