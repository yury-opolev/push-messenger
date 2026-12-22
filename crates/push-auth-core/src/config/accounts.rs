//! Account settings read from the environment: the OpenID providers that may sign in, the
//! agent quota per owner, who may join and the header that carries the client address.

use axum::http::HeaderName;

use super::{ConfigError, redacted};
use crate::entra::Providers;
use crate::join_policy::JoinPolicy;
use crate::oidc::OidcSettings;

/// `PUSH_OIDC_PROVIDERS`: the OpenID providers that may sign in; unset or empty is none. The
/// error never shows the value.
pub(crate) fn oidc_providers(
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<OidcSettings>, ConfigError> {
    let Some(value) = lookup("PUSH_OIDC_PROVIDERS").filter(|value| !value.is_empty()) else {
        return Ok(Vec::new());
    };
    OidcSettings::parse_list(&value).map_err(|reason| redacted("PUSH_OIDC_PROVIDERS", reason))
}

/// `PUSH_AGENTS_PER_USER`: active and unexpired pending agents per human owner, 0 to 100
/// (default 2).
pub(crate) fn agents_per_user(lookup: &dyn Fn(&str) -> Option<String>) -> Result<u32, ConfigError> {
    let value = lookup("PUSH_AGENTS_PER_USER").unwrap_or_else(|| "2".to_owned());
    value
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|count| *count <= 100)
        .ok_or_else(|| ConfigError::Invalid {
            name: "PUSH_AGENTS_PER_USER",
            value,
            reason: "use a whole number from 0 to 100".to_owned(),
        })
}

/// `PUSH_AUTH_JOIN_POLICY`: `open` or `invite` (default `open`). `invite` needs a provider
/// that can carry an invitation, so it is refused with the password provider.
pub(crate) fn join_policy(
    lookup: &dyn Fn(&str) -> Option<String>,
    providers: &Providers,
) -> Result<JoinPolicy, ConfigError> {
    let value = lookup("PUSH_AUTH_JOIN_POLICY");
    let invalid = |reason: String| ConfigError::Invalid {
        name: "PUSH_AUTH_JOIN_POLICY",
        value: value.clone().unwrap_or_default(),
        reason,
    };
    let policy = JoinPolicy::parse(value.as_deref()).map_err(invalid)?;
    if policy == JoinPolicy::Invite && providers.password {
        return Err(invalid(
            "invite cannot be used with the password provider".to_owned(),
        ));
    }
    Ok(policy)
}

/// `PUSH_AUTH_CLIENT_IP_HEADER`: the header the ingress sets with the client address; unset
/// or empty means the peer address.
pub(crate) fn client_ip_header(
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<HeaderName>, ConfigError> {
    let Some(value) = lookup("PUSH_AUTH_CLIENT_IP_HEADER").filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    HeaderName::try_from(value.as_str())
        .map(Some)
        .map_err(|_| ConfigError::Invalid {
            name: "PUSH_AUTH_CLIENT_IP_HEADER",
            value,
            reason: "not a valid header name".to_owned(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entra::Providers;

    fn from(name: &'static str, value: &'static str) -> impl Fn(&str) -> Option<String> {
        move |asked| (asked == name).then(|| value.to_owned())
    }

    #[test]
    fn agents_per_user_defaults_to_two_and_refuses_101_and_minus_one() {
        assert_eq!(agents_per_user(&|_: &str| None), Ok(2));
        assert_eq!(agents_per_user(&from("PUSH_AGENTS_PER_USER", "0")), Ok(0));
        assert_eq!(
            agents_per_user(&from("PUSH_AGENTS_PER_USER", "100")),
            Ok(100)
        );
        for bad in ["101", "-1"] {
            assert!(matches!(
                agents_per_user(&from("PUSH_AGENTS_PER_USER", bad)),
                Err(ConfigError::Invalid {
                    name: "PUSH_AGENTS_PER_USER",
                    ..
                })
            ));
        }
    }

    #[test]
    fn join_policy_with_password_is_refused() {
        let invite = from("PUSH_AUTH_JOIN_POLICY", "invite");
        let password = Providers::parse(Some("password")).unwrap();
        let Err(ConfigError::Invalid { name, reason, .. }) = join_policy(&invite, &password) else {
            panic!("the password provider and invite must be refused");
        };
        assert_eq!(name, "PUSH_AUTH_JOIN_POLICY");
        assert!(reason.contains("password"), "{reason}");
        let entra = Providers::parse(Some("entra")).unwrap();
        assert_eq!(join_policy(&invite, &entra), Ok(JoinPolicy::Invite));
        assert_eq!(
            join_policy(&|_: &str| None, &password),
            Ok(JoinPolicy::Open)
        );
        assert!(matches!(
            join_policy(&from("PUSH_AUTH_JOIN_POLICY", "closed"), &entra),
            Err(ConfigError::Invalid {
                name: "PUSH_AUTH_JOIN_POLICY",
                ..
            })
        ));
    }

    #[test]
    fn client_ip_header_is_unset_by_default_and_refuses_a_bad_name() {
        assert_eq!(client_ip_header(&|_: &str| None), Ok(None));
        assert_eq!(
            client_ip_header(&from("PUSH_AUTH_CLIENT_IP_HEADER", "")),
            Ok(None)
        );
        assert_eq!(
            client_ip_header(&from("PUSH_AUTH_CLIENT_IP_HEADER", "X-Real-IP")),
            Ok(Some(HeaderName::from_static("x-real-ip")))
        );
        assert!(matches!(
            client_ip_header(&from("PUSH_AUTH_CLIENT_IP_HEADER", "x y")),
            Err(ConfigError::Invalid {
                name: "PUSH_AUTH_CLIENT_IP_HEADER",
                ..
            })
        ));
    }
}
