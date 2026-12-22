//! Whether what a binary of one's own substitutes agrees with the configuration.

use std::time::Duration;

use super::Overrides;
use crate::entra::Providers;
use crate::identity::{
    AGENT_PROVIDERS, ENTRA_PROVIDER, MAX_SESSION_LIMIT, RESERVED_PROVIDER_IDS, is_provider_id,
};
use crate::oidc::OidcSettings;

/// Whether `overrides` agree with `providers` (spec D7): `external` exactly with an
/// authenticator, whose id is a provider id, no route of its own, not `entra` beside the
/// built-in Entra ID check, with a maximum session of 1 s to 720 h; an admission only with
/// a sign-in by token to ask it, and the authenticator's id that of no `configured`
/// OpenID provider. The error says what to change.
pub(super) fn check_overrides(
    providers: &Providers,
    configured: &[OidcSettings],
    overrides: &Overrides,
) -> Result<(), String> {
    match (&overrides.authenticator, providers.external) {
        (None, true) => {
            return Err(
                "PUSH_AUTH_PROVIDERS names external, but no authenticator was \
                        supplied: external needs a push-auth of one's own that passes \
                        Overrides.authenticator to serve_with"
                    .to_owned(),
            );
        }
        (Some(_), false) => {
            return Err(
                "an authenticator was supplied in Overrides, but PUSH_AUTH_PROVIDERS \
                        does not name external: add external to it, or supply none"
                    .to_owned(),
            );
        }
        (Some(authenticator), true) => {
            let id = authenticator.provider();
            if !is_provider_id(id) {
                return Err(format!(
                    "the provider id {id:?} of the authenticator in Overrides is not a \
                     provider id: 1 to 32 lower-case letters, digits or -, starting with a \
                     letter (PUSH_AUTH_PROVIDERS names external)"
                ));
            }
            if RESERVED_PROVIDER_IDS.contains(&id) {
                return Err(format!(
                    "the provider id {id:?} of the authenticator in Overrides is a route of \
                     push-auth (/v1/auth/{id}): choose another (PUSH_AUTH_PROVIDERS names \
                     external)"
                ));
            }
            if AGENT_PROVIDERS.contains(&id) {
                return Err(format!(
                    "{id} is a built-in provider: explicitly enable it in \
                     PUSH_AUTH_PROVIDERS, not an Overrides authenticator"
                ));
            }
            if providers.entra && id == ENTRA_PROVIDER {
                return Err("PUSH_AUTH_PROVIDERS names entra and external, but the \
                            authenticator in Overrides has the id entra too: drop entra \
                            from PUSH_AUTH_PROVIDERS or give it another id"
                    .to_owned());
            }
            let session = authenticator.max_session();
            if session < Duration::from_secs(1) || session > MAX_SESSION_LIMIT {
                return Err(format!(
                    "the maximum session of the authenticator {id:?} in Overrides must be \
                     1 s to 720 h (PUSH_AUTH_PROVIDERS names external)"
                ));
            }
        }
        (None, false) => {}
    }
    check_configured_ids(configured, overrides)?;
    check_admission(providers, configured, overrides)
}

/// Two sign-ins of one id would be one route twice, at which the router panics.
fn check_configured_ids(configured: &[OidcSettings], overrides: &Overrides) -> Result<(), String> {
    let Some(authenticator) = &overrides.authenticator else {
        return Ok(());
    };
    let id = authenticator.provider();
    if configured.iter().any(|provider| provider.id == id) {
        return Err(format!(
            "PUSH_OIDC_PROVIDERS names a provider with the id {id:?}, which the authenticator \
             in Overrides has too: give one of them another id"
        ));
    }
    Ok(())
}

/// An admission is asked by sign-ins by token only, so there must be one.
fn check_admission(
    providers: &Providers,
    configured: &[OidcSettings],
    overrides: &Overrides,
) -> Result<(), String> {
    let by_token = providers.entra
        || providers.entra_app
        || providers.agent_key
        || providers.external
        || !configured.is_empty();
    if overrides.admission.is_some() && !by_token {
        return Err(
            "an admission was supplied in Overrides, but PUSH_AUTH_PROVIDERS names \
                    no sign-in by token (entra, entra-app, agent-key or external) and \
                    PUSH_OIDC_PROVIDERS names no provider: no sign-in would ask it"
                .to_owned(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use std::sync::Arc;

    use super::*;
    use crate::identity::Authenticator;
    use crate::tests::RequireGroup;

    /// An authenticator of `provider` whose sessions last `session`.
    #[derive(Debug)]
    struct Fixed(&'static str, Duration);

    #[async_trait::async_trait]
    impl Authenticator for Fixed {
        fn provider(&self) -> &str {
            self.0
        }

        fn max_session(&self) -> Duration {
            self.1
        }

        async fn authenticate(
            &self,
            _token: &str,
        ) -> Result<crate::Principal, crate::AuthenticationError> {
            Err(crate::AuthenticationError::Rejected("fixed"))
        }
    }

    fn providers(names: &str) -> Providers {
        Providers::parse(Some(names)).unwrap()
    }

    fn with(provider: &'static str, session: Duration) -> Overrides {
        Overrides {
            authenticator: Some(Arc::new(Fixed(provider, session))),
            admission: None,
        }
    }

    #[test]
    fn overrides_and_providers_must_agree() {
        let hour = Duration::from_secs(3600);
        for (names, overrides) in [
            ("password", Overrides::default()),
            ("password,entra", Overrides::default()),
            ("external", with("acme", hour)),
            ("entra,external", with("acme-id", hour)),
            ("entra-app,external", with("acme-id", hour)),
            ("external", with("entra", Duration::from_secs(720 * 3600))),
            ("password,external", with("a", Duration::from_secs(1))),
            (
                "entra",
                Overrides {
                    authenticator: None,
                    admission: Some(RequireGroup::new("staff")),
                },
            ),
            (
                "entra-app",
                Overrides {
                    authenticator: None,
                    admission: Some(RequireGroup::new("agents")),
                },
            ),
            (
                "agent-key",
                Overrides {
                    authenticator: None,
                    admission: Some(RequireGroup::new("agents")),
                },
            ),
        ] {
            assert_eq!(
                check_overrides(&providers(names), &[], &overrides),
                Ok(()),
                "{names}"
            );
        }
        let refused = [
            ("external", Overrides::default(), "Overrides.authenticator"),
            (
                "password,entra",
                with("acme", hour),
                "does not name external",
            ),
            ("external", with("Acme", hour), "is not a provider id"),
            ("external", with("a b", hour), "is not a provider id"),
            (
                "external",
                with("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", hour),
                "is not a provider id",
            ),
            ("entra,external", with("entra", hour), "entra too"),
            ("external", with("entra-app", hour), "built-in provider"),
            ("external", with("agent-key", hour), "built-in provider"),
            (
                "agent-key,external",
                with("agent-key", hour),
                "built-in provider",
            ),
            (
                "entra-app,external",
                with("entra-app", hour),
                "built-in provider",
            ),
            ("external", with("acme", Duration::ZERO), "1 s to 720 h"),
            (
                "external",
                with("acme", Duration::from_secs(720 * 3600 + 1)),
                "1 s to 720 h",
            ),
            (
                "password",
                Overrides {
                    authenticator: None,
                    admission: Some(RequireGroup::new("staff")),
                },
                "no sign-in by token",
            ),
        ];
        for (names, overrides, expected) in refused {
            let message = check_overrides(&providers(names), &[], &overrides).unwrap_err();
            assert!(message.contains(expected), "{names}: {message}");
            if expected == "no sign-in by token" {
                assert!(
                    message.contains("agent-key") && message.contains("entra-app"),
                    "{message}"
                );
            }
            assert!(
                message.contains("PUSH_AUTH_PROVIDERS") || message.contains("Overrides"),
                "{message}"
            );
        }
        for route in ["signup", "verify", "login", "password", "refresh", "jwks"] {
            let message =
                check_overrides(&providers("external"), &[], &with(route, hour)).unwrap_err();
            assert!(
                message.contains("is a route of push-auth"),
                "{route}: {message}"
            );
        }
    }

    #[test]
    fn configured_providers_count_as_sign_ins_an_admission_is_asked_by() {
        let configured = OidcSettings::parse_list(
            r#"[{"id": "google", "issuer": "https://accounts.example.com",
                "jwks_url": "https://keys.example.com/certs", "client_ids": ["app"],
                "max_session_hours": 1}]"#,
        )
        .unwrap();
        let admission = Overrides {
            authenticator: None,
            admission: Some(RequireGroup::new("staff")),
        };
        assert_eq!(
            check_overrides(&providers("password"), &configured, &admission),
            Ok(())
        );
    }
}
