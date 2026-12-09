//! The secrets auth-svc reloads from their files while it runs (`PUSH_SECRET_RELOAD`):
//! every long-lived user holds a [`ReloadableSecret`] and reads the value when it uses it.
//! A new value is checked with the start-up rules of `config` and `turn`; nothing logs one.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use push_credentials::{ConfigProblem, Rejected, ReloadableSecret, SecretReloader};
use tonic::metadata::{Ascii, MetadataValue};

use crate::admin::AdminTokens;
#[cfg(test)]
use crate::config::RELOADABLE;
use crate::config::{Config, bearer_token, differs, link_secret, signing_seed};
use crate::directory::bearer;
use crate::links::LinkSigner;
use crate::tokens::AccessTokens;
use crate::turn::{Secret, Source, shared_secret};

/// The current values of auth-svc's secrets.
#[derive(Debug, Clone)]
pub(crate) struct Secrets {
    pub(crate) tokens: ReloadableSecret<AccessTokens>,
    pub(crate) links: ReloadableSecret<LinkSigner>,
    /// With an admin API.
    pub(crate) admin: Option<ReloadableSecret<AdminTokens>>,
    /// The `authorization` metadata of calls to message-svc, with its URL.
    pub(crate) directory: Option<ReloadableSecret<MetadataValue<Ascii>>>,
    /// The TURN REST shared secret, in `internal` and `generic` modes.
    pub(crate) turn: Option<ReloadableSecret<Secret>>,
}

impl Secrets {
    /// The secrets of `config`, registered with `reloader`: they follow their files when
    /// reload is on, and are fixed otherwise.
    pub(crate) fn watch(config: &Config, reloader: &SecretReloader) -> Result<Self, ConfigProblem> {
        let signing = STANDARD.encode(&config.signing_key);
        let signing_secondary = config
            .signing_key_secondary
            .as_ref()
            .map(|key| STANDARD.encode(key));
        let audience = config.token_audience.clone();
        let tokens = reloader.watch(
            ("PUSH_AUTH_SIGNING_KEY", &signing),
            signing_secondary
                .as_deref()
                .map(|value| ("PUSH_AUTH_SIGNING_KEY_SECONDARY", value)),
            move |primary, secondary| {
                let (primary, secondary) = pair(primary, secondary, signing_seed)?;
                AccessTokens::from_seeds(&primary, secondary.as_deref(), audience.clone())
                    .map_err(|_| Rejected::Primary)
            },
        )?;
        let link = STANDARD.encode(&config.link_key);
        let link_secondary = config
            .link_key_secondary
            .as_ref()
            .map(|key| STANDARD.encode(key));
        let links = reloader.watch(
            ("PUSH_AUTH_LINK_KEY", &link),
            link_secondary
                .as_deref()
                .map(|value| ("PUSH_AUTH_LINK_KEY_SECONDARY", value)),
            |primary, secondary| {
                let (primary, secondary) = pair(primary, secondary, link_secret)?;
                LinkSigner::with_secondary(primary, secondary).map_err(|_| Rejected::Primary)
            },
        )?;
        let admin = match &config.admin_token {
            Some(token) => Some(
                reloader.watch(
                    ("PUSH_AUTH_ADMIN_TOKEN", token),
                    config
                        .admin_token_secondary
                        .as_deref()
                        .map(|value| ("PUSH_AUTH_ADMIN_TOKEN_SECONDARY", value)),
                    |primary, secondary| {
                        let (primary, secondary) = pair(primary, secondary, checked_token)?;
                        Ok(AdminTokens::new(&primary, secondary.as_deref()))
                    },
                )?,
            ),
            None => None,
        };
        let directory = match (&config.message_svc_url, &config.directory_token) {
            (Some(_), Some(token)) => {
                Some(
                    reloader.watch(("PUSH_DIRECTORY_TOKEN", token), None, |primary, _| {
                        let token = checked_token(primary).map_err(|_| Rejected::Primary)?;
                        bearer(&token).map_err(|_| Rejected::Primary)
                    })?,
                )
            }
            _ => None,
        };
        let turn = match config.turn.as_ref().map(|settings| &settings.source) {
            Some(Source::Rest { secret, .. }) => Some(reloader.watch(
                ("PUSH_TURN_SHARED_SECRET", secret.expose()),
                None,
                |primary, _| shared_secret(primary).map_err(|_| Rejected::Primary),
            )?),
            _ => None,
        };
        Ok(Self {
            tokens,
            links,
            admin,
            directory,
            turn,
        })
    }
}

/// A primary and its optional standby, each checked by `check`; the standby must differ.
fn pair<T: PartialEq>(
    primary: &str,
    secondary: Option<&str>,
    check: impl Fn(&str) -> Result<T, String>,
) -> Result<(T, Option<T>), Rejected> {
    let primary = check(primary).map_err(|_| Rejected::Primary)?;
    let secondary = secondary
        .map(&check)
        .transpose()
        .map_err(|_| Rejected::Secondary)?;
    if let Some(secondary) = &secondary {
        differs(Some(&primary), secondary).map_err(|_| Rejected::Secondary)?;
    }
    Ok((primary, secondary))
}

/// An admin or directory token that follows the rules.
fn checked_token(value: &str) -> Result<String, String> {
    bearer_token(value).map(|()| value.to_owned())
}

#[cfg(test)]
mod tests;
