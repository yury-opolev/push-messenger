//! Where the hot store in Azure Table Storage is, and how push-audit signs in to it.
//!
//! | Variable | Meaning |
//! |---|---|
//! | `PUSH_AUDIT_HOT_TABLES_KEY_FILE` | A file with the account's key in base64. Needed with `auth: key`. |
//! | `PUSH_AUDIT_HOT_TABLES_ENDPOINT` | The service's URL. Default `https://<account>.table.core.windows.net`. |
//!
//! With `auth: workloadIdentity` the pod's `AZURE_CLIENT_ID`, `AZURE_TENANT_ID` and
//! `AZURE_FEDERATED_TOKEN_FILE` give the token. The key is read once, at start, and never shown.

use push_audit::{HotTables, TablesAuth};
use url::Url;

use super::StartupError;
use crate::hot::tables::TablesCredential;

pub const KEY_FILE: &str = "PUSH_AUDIT_HOT_TABLES_KEY_FILE";
pub const ENDPOINT: &str = "PUSH_AUDIT_HOT_TABLES_ENDPOINT";
const ACCOUNT: &str = "audit.hot.tables.account";
const AUTH: &str = "audit.hot.tables.auth";

/// An account of the table service, and the proof that push-audit gives it.
#[derive(Clone, Debug)]
pub struct TablesTarget {
    pub account: String,
    pub endpoint: Url,
    pub credential: TablesCredential,
}

impl TablesTarget {
    /// Reads the account, the endpoint and the credential.
    pub fn from_lookup(
        lookup: &dyn Fn(&str) -> Option<String>,
        tables: &HotTables,
    ) -> Result<TablesTarget, StartupError> {
        let account = account(tables.account.as_deref())?;
        let credential = match tables.auth {
            TablesAuth::Key => key(lookup, &account)?,
            TablesAuth::WorkloadIdentity => workload(lookup, &account)?,
        };
        Ok(TablesTarget {
            endpoint: endpoint(lookup, &account)?,
            account,
            credential,
        })
    }
}

fn account(name: Option<&str>) -> Result<String, StartupError> {
    let name = name.map(str::trim).unwrap_or_default();
    let valid = (3..=24).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    if valid {
        return Ok(name.to_string());
    }
    Err(StartupError::Invalid {
        name: ACCOUNT,
        reason: "expected 3 to 24 lowercase letters and digits".into(),
    })
}

fn key(
    lookup: &dyn Fn(&str) -> Option<String>,
    account: &str,
) -> Result<TablesCredential, StartupError> {
    let path = lookup(KEY_FILE)
        .filter(|path| !path.trim().is_empty())
        .ok_or(StartupError::Missing(KEY_FILE))?;
    let invalid = |reason: &str| StartupError::Invalid {
        name: KEY_FILE,
        reason: reason.into(),
    };
    let text = std::fs::read_to_string(path).map_err(|_| invalid("the file cannot be read"))?;
    TablesCredential::shared_key(account, &text).map_err(|_| invalid("expected the key in base64"))
}

fn workload(
    lookup: &dyn Fn(&str) -> Option<String>,
    account: &str,
) -> Result<TablesCredential, StartupError> {
    push_blob::identity::azure_identity_credentials(account, &|name: &str| lookup(name))
        .map(TablesCredential::Entra)
        .map_err(|_| StartupError::Invalid {
            name: AUTH,
            reason: "workload identity needs AZURE_CLIENT_ID, AZURE_TENANT_ID and \
                     AZURE_FEDERATED_TOKEN_FILE"
                .into(),
        })
}

/// The endpoint is https, or http on this machine for a test double. It holds no secret.
fn endpoint(lookup: &dyn Fn(&str) -> Option<String>, account: &str) -> Result<Url, StartupError> {
    let invalid = |reason: &str| StartupError::Invalid {
        name: ENDPOINT,
        reason: reason.into(),
    };
    let Some(text) = lookup(ENDPOINT).filter(|text| !text.trim().is_empty()) else {
        return Url::parse(&format!("https://{account}.table.core.windows.net"))
            .map_err(|_| invalid("no endpoint can be made from the account"));
    };
    let url = Url::parse(text.trim()).map_err(|_| invalid("expected a URL"))?;
    if is_safe_endpoint(&url) {
        return Ok(url);
    }
    Err(invalid(
        "expected https, or http on this machine, without a user name, query or fragment",
    ))
}

fn is_safe_endpoint(url: &Url) -> bool {
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && is_loopback(url));
    let plain = url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    scheme_ok && plain
}

fn is_loopback(url: &Url) -> bool {
    url.host().is_some_and(|host| match host {
        url::Host::Domain(name) => name == "localhost",
        url::Host::Ipv4(address) => address.is_loopback(),
        url::Host::Ipv6(address) => address.is_loopback(),
    })
}
