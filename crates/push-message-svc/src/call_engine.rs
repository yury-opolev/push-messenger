//! The call engine and the web pushes, put together from the configuration.

use std::sync::{Arc, OnceLock};

use anyhow::Context;
use push_domain::{Messaging, SystemClock};
use push_store::PgStore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::attachment_settings::AttachmentSettings;
use crate::calls::{CallPush, CallService, RedisCalls};
use crate::config::{Config, WebPushConfig};
use crate::message_push::MessagePush;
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
        let has_proxy = config.proxy.is_some();
        tracing::info!(services = ?config.services, has_proxy, "web push is on");
        Ok(CallPush::new(
            self.store.clone(),
            &self.notifier.calls(),
            push_client(config)?,
            config.services.clone(),
            Arc::clone(self.metrics),
        ))
    }
}

/// `notifier`, which also tells devices of new messages by web push when that is on. Its events
/// follow the blocklist of `attachments`.
pub(crate) fn with_message_push(
    notifier: RedisNotifier,
    attachments: &Option<AttachmentSettings>,
    store: &PgStore,
    config: &Config,
    metrics: &Arc<Metrics>,
) -> anyhow::Result<RedisNotifier> {
    let blocklist = attachments.as_ref().map(|set| Arc::clone(&set.blocklist));
    let notifier = notifier.with_blocklist(blocklist);
    let Some(config) = &config.web_push else {
        return Ok(notifier);
    };
    let push = MessagePush::new(
        store.clone(),
        &notifier,
        push_client(config)?,
        config.services.clone(),
        Arc::clone(metrics),
    );
    Ok(notifier.with_messages(Arc::new(push)))
}

/// Calls and messages have a client each, so that they share no connection.
fn push_client(config: &WebPushConfig) -> anyhow::Result<PushClient> {
    PushClient::new(config.vapid.clone(), config.proxy.as_ref()).context("the web push client")
}

/// Runs the sweeper of `calls`, if calls are on.
pub(crate) fn spawn_sweeper<E: Send + 'static>(
    servers: &mut JoinSet<Result<(), E>>,
    calls: Option<Arc<CallEngine>>,
    shutdown: &CancellationToken,
) {
    let Some(calls) = calls else {
        return;
    };
    let shutdown = shutdown.clone();
    servers.spawn(async move {
        calls.run_sweeper(shutdown).await;
        Ok(())
    });
}

/// What the API for subscriptions needs; nothing while web push is off.
pub(crate) fn subscription_settings(config: Option<&WebPushConfig>) -> Option<WebPushSettings> {
    config.map(|web_push| WebPushSettings {
        public_key: web_push.vapid.public_key().to_owned(),
        services: web_push.services.clone(),
    })
}
