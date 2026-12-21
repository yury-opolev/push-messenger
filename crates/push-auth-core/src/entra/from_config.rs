//! Reading Entra ID's settings from the environment, as part of
//! [`crate::Config::from_lookup`].

use crate::config::ConfigError;
use crate::entra::{EntraAppSettings, EntraSettings, Providers, Tenants};

/// The settings of `entra` and of `entra-app`, each only if `providers` needs them.
pub(crate) fn entra_settings(
    lookup: &dyn Fn(&str) -> Option<String>,
    providers: &Providers,
) -> Result<(Option<EntraSettings>, Option<EntraAppSettings>), ConfigError> {
    let entra = token_settings(lookup, providers)?;
    let entra_app = app_settings(lookup, providers, entra.as_ref())?;
    Ok((entra, entra_app))
}

/// The `PUSH_ENTRA_*` variables are read only with a provider of Entra ID.
fn token_settings(
    lookup: &dyn Fn(&str) -> Option<String>,
    providers: &Providers,
) -> Result<Option<EntraSettings>, ConfigError> {
    if !providers.entra && !providers.entra_app {
        return Ok(None);
    }
    let settings = EntraSettings::from_lookup(&|name| {
        if !providers.entra {
            match name {
                "PUSH_ENTRA_REQUIRED_SCOPE" => return Some("*".to_owned()),
                "PUSH_ENTRA_REQUIRED_ROLE"
                | "PUSH_ENTRA_ALLOWED_CLIENT_APPS"
                | "PUSH_ENTRA_MAX_SESSION_HOURS" => return None,
                _ => {}
            }
        }
        lookup(name)
    })?;
    Ok(Some(settings))
}

/// The `entra-app` policy, which needs an explicit list of tenants.
fn app_settings(
    lookup: &dyn Fn(&str) -> Option<String>,
    providers: &Providers,
    entra: Option<&EntraSettings>,
) -> Result<Option<EntraAppSettings>, ConfigError> {
    if !providers.entra_app {
        return Ok(None);
    }
    if !matches!(
        entra.map(|settings| &settings.tenants),
        Some(Tenants::Ids(_))
    ) {
        return Err(ConfigError::Invalid {
            name: "PUSH_ENTRA_ALLOWED_TENANTS",
            value: lookup("PUSH_ENTRA_ALLOWED_TENANTS").unwrap_or_default(),
            reason: "entra-app requires an explicit list of tenant GUIDs".to_owned(),
        });
    }
    EntraAppSettings::from_lookup(lookup).map(Some)
}
