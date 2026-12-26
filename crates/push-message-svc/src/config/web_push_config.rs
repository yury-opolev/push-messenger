//! The settings of web push: whether calls and messages reach devices where the app is closed.

use super::{ConfigError, flag, problem, redacted};
use crate::web_push::endpoint::{PushService, Services};
use crate::web_push::proxy::ProxyAddress;
use crate::web_push::vapid::{InvalidVapid, Vapid};

const ENABLED: &str = "PUSH_WEB_PUSH_ENABLED";
const SUBJECT: &str = "PUSH_WEB_PUSH_SUBJECT";
const SERVICES: &str = "PUSH_WEB_PUSH_SERVICES";
const PRIVATE_KEY: &str = "PUSH_WEB_PUSH_PRIVATE_KEY";
const PROXY: &str = "PUSH_WEB_PUSH_PROXY";

/// Web push as configured. Without `PUSH_WEB_PUSH_ENABLED=true` there is none.
///
/// | Variable | Meaning | Default |
/// |---|---|---|
/// | `PUSH_WEB_PUSH_ENABLED` | `true` or `false`: ring on devices where the app is closed (docs/web-push.md); needs `PUSH_CALLS_ENABLED=1` | `false` |
/// | `PUSH_WEB_PUSH_SUBJECT` | an `https:` or `mailto:` address at which a push service can reach the people who run this server; the push services see it | required when enabled |
/// | `PUSH_WEB_PUSH_SERVICES` | the push services to use, separated by commas: `google`, `apple`, `microsoft`, `mozilla` | `google,apple,microsoft` |
/// | `PUSH_WEB_PUSH_PRIVATE_KEY` (or `_FILE`) | the P-256 key that signs the pushes: PKCS#8 as PEM, read at start-up only | required when enabled |
/// | `PUSH_WEB_PUSH_PROXY` | an egress proxy for every push, as `http://host:port`; no push goes another way then | none: straight to the push services |
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebPushConfig {
    /// The identity of this server for the push services.
    pub vapid: Vapid,
    /// The push services that are switched on.
    pub services: Services,
    /// The proxy that every push goes through.
    pub proxy: Option<ProxyAddress>,
}

impl WebPushConfig {
    /// Nothing when web push is off; the other settings are then not read.
    pub(super) fn from_lookup(
        lookup: &impl Fn(&str) -> Option<String>,
        has_calls: bool,
    ) -> Result<Option<Self>, ConfigError> {
        if !flag(lookup, ENABLED, false)? {
            return Ok(None);
        }
        if !has_calls {
            return Err(ConfigError::Invalid {
                name: ENABLED,
                value: "true".to_owned(),
                reason: "web push needs calls: set PUSH_CALLS_ENABLED=1".to_owned(),
            });
        }
        let subject = lookup(SUBJECT)
            .filter(|subject| !subject.is_empty())
            .ok_or(ConfigError::Missing(SUBJECT))?;
        let private_key =
            push_credentials::required_application_secret(lookup, PRIVATE_KEY).map_err(problem)?;
        Ok(Some(Self {
            vapid: Vapid::from_pem(&private_key, &subject)
                .map_err(|error| refused(error, subject))?,
            services: services(&lookup(SERVICES).unwrap_or_default())?,
            proxy: proxy(&lookup(PROXY).unwrap_or_default())?,
        }))
    }
}

/// The setting that `error` is about. The key is never shown.
fn refused(error: InvalidVapid, subject: String) -> ConfigError {
    match error {
        InvalidVapid::Key => redacted(PRIVATE_KEY, error.to_string()),
        InvalidVapid::Subject => ConfigError::Invalid {
            name: SUBJECT,
            value: subject,
            reason: error.to_string(),
        },
    }
}

/// The proxy at `address`, or none when it is empty. A refused address is not shown, because it
/// could hold a password.
fn proxy(address: &str) -> Result<Option<ProxyAddress>, ConfigError> {
    if address.is_empty() {
        return Ok(None);
    }
    ProxyAddress::parse(address)
        .map(Some)
        .map_err(|error| redacted(PROXY, error.to_string()))
}

/// The services named in `list`, or the default ones when it is empty.
fn services(list: &str) -> Result<Services, ConfigError> {
    if list.is_empty() {
        return Ok(Services::default());
    }
    list.split(',')
        .map(|name| PushService::named(name.trim()))
        .collect::<Option<Vec<_>>>()
        .map(Services::new)
        .ok_or_else(|| ConfigError::Invalid {
            name: SERVICES,
            value: list.to_owned(),
            reason: format!(
                "expected names separated by commas, out of {}",
                PushService::ALL.map(PushService::name).join(", ")
            ),
        })
}

#[cfg(test)]
mod tests;
