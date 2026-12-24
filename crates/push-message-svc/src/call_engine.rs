//! The call engine and its web pushes, put together from the configuration.

use std::sync::{Arc, OnceLock};

use anyhow::Context;
use push_domain::{Messaging, SystemClock};
use push_store::PgStore;

use crate::calls::{CallPush, CallService, RedisCalls};
use crate::config::{Config, WebPushConfig};
use crate::metrics::Metrics;
use crate::notify::RedisNotifier;
use crate::push_rpc::WebPushSettings;
use crate::web_push::send::PushClient;

/// The call engine of the running service.
type CallEngine = CallService<PgStore, SystemClock, RedisNotifier>;

/// What the call engine works with.
pub(crate) struct CallParts<'a> {
    pub(crate) messaging: &'a Arc<Messaging<PgStore, SystemClock, RedisNotifier>>,
    pub(crate) store: &'a PgStore,
    pub(crate) notifier: &'a RedisNotifier,
    pub(crate) metrics: &'a Arc<Metrics>,
}

impl CallParts<'_> {
    /// The engine when calls are on. `redis` is then the place for the call store, which
    /// `/metrics` reads.
    pub(crate) fn start(
        self,
        config: &Config,
        redis: Option<&OnceLock<RedisCalls>>,
    ) -> anyhow::Result<Option<Arc<CallEngine>>> {
        let Some(redis) = redis else {
            return Ok(None);
        };
        let _ = redis.set(self.notifier.calls());
        self.engine(config).map(Arc::new).map(Some)
    }

    /// The engine, which also calls devices by web push when that is on.
    fn engine(self, config: &Config) -> anyhow::Result<CallEngine> {
        tracing::info!(
            ring_s = config.calls.ring.as_secs(),
            grace_s = config.calls.grace.as_secs(),
            "calls are enabled"
        );
        let engine = CallService::new(
            Arc::clone(self.messaging),
            self.notifier.calls(),
            self.notifier.clone(),
            config.calls.timing(),
            Arc::clone(self.metrics),
        );
        match &config.web_push {
            Some(web_push) => Ok(engine.with_push(self.push(web_push)?)),
            None => Ok(engine),
        }
    }

    fn push(&self, config: &WebPushConfig) -> anyhow::Result<CallPush<PgStore>> {
        let client = PushClient::new(config.vapid.clone()).context("the web push client")?;
        tracing::info!(services = ?config.services, "web push is on");
        Ok(CallPush::new(
            self.store.clone(),
            &self.notifier.calls(),
            client,
            config.services.clone(),
            Arc::clone(self.metrics),
        ))
    }
}

/// What the API for subscriptions needs; nothing while web push is off.
pub(crate) fn subscription_settings(config: Option<&WebPushConfig>) -> Option<WebPushSettings> {
    config.map(|web_push| WebPushSettings {
        public_key: web_push.vapid.public_key().to_owned(),
        services: web_push.services.clone(),
    })
}
