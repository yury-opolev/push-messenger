//! Opening the key store of a service that crypto-shreds.

use std::sync::Arc;

use anyhow::Context;
use push_blob::keys::KeyWrapper;
use push_credentials::TokenSource;
use push_store::{Connector, tokens_for};
use tokio_util::sync::CancellationToken;

use super::DataKeys;
use super::pg::PgDataKeys;
use crate::config::{HotTarget, ServiceConfig};
use push_audit::Erasure;

/// The data keys, when the settings say `erasure: cryptoShred`. The settings check has
/// ensured the hot store is PostgreSQL. A key store that cannot be reached is an error: the
/// drain could not seal records without it.
pub async fn open_keys(
    config: &ServiceConfig,
    wrapper: Arc<dyn KeyWrapper>,
    azure: Option<&Arc<dyn TokenSource>>,
    shutdown: &CancellationToken,
) -> anyhow::Result<Option<Arc<dyn DataKeys>>> {
    if config.audit.erasure != Erasure::CryptoShred {
        return Ok(None);
    }
    let Some(HotTarget::Postgres(target)) = config.hot.target.as_ref() else {
        anyhow::bail!("crypto-shredding needs the PostgreSQL hot store");
    };
    let tokens = tokens_for(target, azure, shutdown.clone())
        .await
        .context("PostgreSQL credentials of the key store")?;
    let connector = Connector::for_target(target, tokens.as_ref())?;
    Ok(Some(Arc::new(PgDataKeys::new(
        &connector,
        &config.hot.roles,
        wrapper,
    ))))
}

#[cfg(test)]
mod tests;
