//! The settings of the admin listener (docs/audit-trail.md, "Admin access").
//!
//! | Variable | Meaning |
//! |---|---|
//! | `PUSH_AUDIT_ADMIN_ADDR` | The listener's address. Default `0.0.0.0:8090`. Never in an Ingress. |
//! | `PUSH_AUDIT_ADMIN_TOKEN` | The operator token, or `_FILE`. 32 to 256 visible ASCII characters. |
//! | `PUSH_AUDIT_ADMIN_TOKEN_SECONDARY` | The token of a rollover, or `_FILE`. |
//! | `PUSH_AUDIT_ADMIN_TOKEN_DISABLED` | `true` refuses the token and makes Entra mandatory. |
//! | `PUSH_AUDIT_ADMIN_ENTRA_*` | Entra ID sign-in, as the `PUSH_ENTRA_*` variables of auth-svc. |
//!
//! The listener is off unless a token or Entra is set. Entra checks the app role
//! `Audit.Admin` unless `PUSH_AUDIT_ADMIN_ENTRA_REQUIRED_ROLE` names another.

use std::net::SocketAddr;

use push_auth_core::entra::EntraSettings;
use push_credentials::{TokenDigests, application_secret};

use super::{StartupError, problem};

pub const ADDR_VARIABLE: &str = "PUSH_AUDIT_ADMIN_ADDR";
pub const TOKEN_VARIABLE: &str = "PUSH_AUDIT_ADMIN_TOKEN";
pub const SECONDARY_VARIABLE: &str = "PUSH_AUDIT_ADMIN_TOKEN_SECONDARY";
pub const DISABLED_VARIABLE: &str = "PUSH_AUDIT_ADMIN_TOKEN_DISABLED";
const ENTRA_PREFIX: &str = "PUSH_AUDIT_ADMIN_ENTRA_";
const ROLE_VARIABLE: &str = "PUSH_AUDIT_ADMIN_ENTRA_REQUIRED_ROLE";
const DEFAULT_ADDRESS: &str = "0.0.0.0:8090";
const DEFAULT_ROLE: &str = "Audit.Admin";

/// How the admin listener is reached and who may use it.
pub struct AdminConfig {
    pub addr: SocketAddr,
    pub tokens: Option<TokenDigests>,
    pub entra: Option<EntraSettings>,
    /// The operator token is refused, and Entra is the only way in.
    pub token_disabled: bool,
}

impl std::fmt::Debug for AdminConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AdminConfig")
            .field("addr", &self.addr)
            .field("token", &self.tokens.is_some())
            .field("entra", &self.entra.is_some())
            .field("token_disabled", &self.token_disabled)
            .finish()
    }
}

impl AdminConfig {
    /// Reads the settings. `None` when neither a token nor Entra is set: the listener is
    /// not bound.
    pub fn from_lookup(
        lookup: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Option<AdminConfig>, StartupError> {
        let tokens = tokens(lookup)?;
        let entra = entra(lookup)?;
        let token_disabled = disabled(lookup)?;
        if token_disabled && entra.is_none() {
            return Err(invalid(
                DISABLED_VARIABLE,
                "refusing the token needs Entra: set PUSH_AUDIT_ADMIN_ENTRA_*",
            ));
        }
        if tokens.is_none() && entra.is_none() {
            return Ok(None);
        }
        Ok(Some(AdminConfig {
            addr: address(lookup)?,
            tokens,
            entra,
            token_disabled,
        }))
    }
}

fn invalid(name: &'static str, reason: &str) -> StartupError {
    StartupError::Invalid {
        name,
        reason: reason.to_string(),
    }
}

fn address(lookup: &dyn Fn(&str) -> Option<String>) -> Result<SocketAddr, StartupError> {
    let text = lookup(ADDR_VARIABLE)
        .filter(|text| !text.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_ADDRESS.to_string());
    text.trim().parse().map_err(|_| {
        invalid(
            ADDR_VARIABLE,
            "must be an address and a port, such as 0.0.0.0:8090",
        )
    })
}

fn disabled(lookup: &dyn Fn(&str) -> Option<String>) -> Result<bool, StartupError> {
    match lookup(DISABLED_VARIABLE).as_deref().map(str::trim) {
        None | Some("") | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(_) => Err(invalid(DISABLED_VARIABLE, "must be true or false")),
    }
}

fn tokens(lookup: &dyn Fn(&str) -> Option<String>) -> Result<Option<TokenDigests>, StartupError> {
    let primary = application_secret(lookup, TOKEN_VARIABLE).map_err(problem)?;
    let secondary = application_secret(lookup, SECONDARY_VARIABLE).map_err(problem)?;
    let Some(primary) = primary else {
        if secondary.is_some() {
            return Err(invalid(SECONDARY_VARIABLE, "needs PUSH_AUDIT_ADMIN_TOKEN"));
        }
        return Ok(None);
    };
    visible(TOKEN_VARIABLE, &primary)?;
    if let Some(secondary) = &secondary {
        visible(SECONDARY_VARIABLE, secondary)?;
    }
    Ok(Some(TokenDigests::new(&primary, secondary.as_deref())))
}

/// A token of 32 to 256 visible ASCII characters.
fn visible(name: &'static str, token: &str) -> Result<(), StartupError> {
    let fits =
        (32..=256).contains(&token.len()) && token.bytes().all(|byte| byte.is_ascii_graphic());
    if fits {
        Ok(())
    } else {
        Err(invalid(name, "must be 32 to 256 visible ASCII characters"))
    }
}

/// Entra settings from `PUSH_AUDIT_ADMIN_ENTRA_*`, read as auth-svc reads `PUSH_ENTRA_*`.
fn entra(lookup: &dyn Fn(&str) -> Option<String>) -> Result<Option<EntraSettings>, StartupError> {
    let on = ["ALLOWED_TENANTS", "CLIENT_ID"]
        .iter()
        .any(|name| lookup(&format!("{ENTRA_PREFIX}{name}")).is_some());
    if !on {
        return Ok(None);
    }
    if lookup(ROLE_VARIABLE).is_some_and(|role| role.trim().is_empty()) {
        return Err(invalid(
            ROLE_VARIABLE,
            "must name an app role, not be empty",
        ));
    }
    let mapped = |name: &str| {
        let rest = name.strip_prefix("PUSH_ENTRA_")?;
        let own = lookup(&format!("{ENTRA_PREFIX}{rest}"));
        own.or_else(|| (rest == "REQUIRED_ROLE").then(|| DEFAULT_ROLE.to_string()))
    };
    let settings = EntraSettings::from_lookup(&mapped)
        .map_err(|error| invalid("PUSH_AUDIT_ADMIN_ENTRA_*", &error.to_string()))?;
    Ok(Some(settings))
}

#[cfg(test)]
mod tests;
