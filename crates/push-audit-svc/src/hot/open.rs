//! Opens the hot store that the settings name, and the keeper that tends it.

use std::sync::Arc;

use push_credentials::TokenSource;
use push_store::{Connector, tokens_for};
use tokio_util::sync::CancellationToken;

use super::Hot;
use super::keeper::Keeper;
use super::tables::AzureTables;
use crate::archive::Stores;
use crate::config::{HotConfig, HotTarget, TablesTarget};
use crate::service::Settings;

/// Builds the hot store, and the keeper that tends it. `None` when the hot store is off, or
/// when its credentials cannot be had: the hot store is only a cache, so the drain must not
/// depend on it. A database that is down opens later, on first use.
pub(crate) async fn open_keeper(
    config: &HotConfig,
    azure: Option<&Arc<dyn TokenSource>>,
    stores: &Stores,
    settings: Settings,
    shutdown: &CancellationToken,
) -> Option<Keeper> {
    let opened = match config.target.as_ref()? {
        HotTarget::Postgres(target) => postgres(config, target, azure, shutdown).await,
        HotTarget::Tables(target) => tables(target, stores),
    };
    match opened {
        Ok(hot) => Some(Keeper::new(
            hot,
            config.limits,
            settings.hot_interval,
            settings.shard,
        )),
        Err(error) => {
            tracing::warn!(
                hot_behind = true,
                error = format!("{error:#}"),
                "the hot store is off"
            );
            None
        }
    }
}

async fn postgres(
    config: &HotConfig,
    target: &push_store::DatabaseTarget,
    azure: Option<&Arc<dyn TokenSource>>,
    shutdown: &CancellationToken,
) -> anyhow::Result<Hot> {
    let tokens = tokens_for(target, azure, shutdown.clone()).await?;
    let connector = Connector::for_target(target, tokens.as_ref())?;
    Ok(Hot::postgres(&connector, &config.roles))
}

fn tables(target: &TablesTarget, stores: &Stores) -> anyhow::Result<Hot> {
    let store = AzureTables::new(target.endpoint.clone(), target.credential.clone())?;
    Ok(Hot::tables(Arc::new(store), stores.clone()))
}

#[cfg(test)]
mod tests;
