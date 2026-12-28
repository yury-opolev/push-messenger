//! Account settings read from the environment: the OpenID providers that may sign in, the
//! agent quota per owner, who may join, how many passwords are hashed at once, how long
//! browser sessions last and the header that carries the client address.

use axum::http::HeaderName;

use super::{ConfigError, flag, parsed, redacted};
use crate::browser_sessions::{BrowserSessions, MAX_LONGEST_HOURS};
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

/// `PUSH_AUTH_HASH_CONCURRENCY`: most password hashes at once, at least 1 (default 2).
pub(crate) fn hash_concurrency(
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<usize, ConfigError> {
    let count = parsed(&lookup, "PUSH_AUTH_HASH_CONCURRENCY", 2)?;
    if count == 0 {
        return Err(ConfigError::Invalid {
            name: "PUSH_AUTH_HASH_CONCURRENCY",
            value: "0".to_owned(),
            reason: "must be at least 1".to_owned(),
        });
    }
    Ok(count)
}

/// `PUSH_AUTH_BROWSER_SESSIONS`: whether a browser may keep its session in a cookie (default
/// `false`), and with it the two times in hours (default 720 and 8760).
pub(crate) fn browser_sessions(
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<BrowserSessions>, ConfigError> {
    const IDLE: &str = "PUSH_AUTH_BROWSER_SESSION_IDLE_HOURS";
    const LONGEST: &str = "PUSH_AUTH_BROWSER_SESSION_LONGEST_HOURS";
    if !flag(&lookup, "PUSH_AUTH_BROWSER_SESSIONS", false)? {
        return Ok(None);
    }
    let idle = parsed(&lookup, IDLE, 720)?;
    let longest = parsed(&lookup, LONGEST, 8760)?;
    BrowserSessions::new(idle, longest)
        .map(Some)
        .map_err(|reason| {
            let is_idle = BrowserSessions::new(idle, MAX_LONGEST_HOURS).is_err();
            let (name, hours) = if is_idle {
                (IDLE, idle)
            } else {
                (LONGEST, longest)
            };
            ConfigError::Invalid {
                name,
                value: hours.to_string(),
                reason,
            }
        })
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
    fn browser_sessions_are_off_until_asked_for_and_keep_their_limits() {
        const ON: (&str, &str) = ("PUSH_AUTH_BROWSER_SESSIONS", "true");
        const IDLE: &str = "PUSH_AUTH_BROWSER_SESSION_IDLE_HOURS";
        const LONGEST: &str = "PUSH_AUTH_BROWSER_SESSION_LONGEST_HOURS";
        let read = |set: &[(&str, &str)]| {
            browser_sessions(&|asked: &str| {
                let found = set.iter().find(|(name, _)| *name == asked);
                found.map(|(_, value)| (*value).to_owned())
            })
        };
        assert_eq!(read(&[]), Ok(None));
        let default = BrowserSessions::new(720, 8760).unwrap();
        assert_eq!(read(&[ON]), Ok(Some(default)));
        let short = BrowserSessions::new(2, 10).unwrap();
        assert_eq!(read(&[ON, (IDLE, "2"), (LONGEST, "10")]), Ok(Some(short)));
        for (bad, value) in [(IDLE, "0"), (IDLE, "a day"), (LONGEST, "719")] {
            let error = read(&[ON, (bad, value)]).unwrap_err().to_string();
            assert!(error.starts_with(bad), "{error}");
        }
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
