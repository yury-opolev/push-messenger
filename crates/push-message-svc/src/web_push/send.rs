//! The client that hands a message to a push service (RFC 8030).
//!
//! It speaks only HTTPS, connects only to the public addresses of a name, follows no redirect and
//! reads nothing of an answer but its status and headers. An IP address in
//! place of a name needs no lookup, so the client would not stop it: [`Endpoint::parse`] does.
//!
//! The proxy variables of the environment count for nothing. The operator can name an egress proxy
//! in the settings of web push. Then the client connects to that alone, also when it fails.
//!
//! The log names the service and what happened, and never the address, the keys or the message.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, NaiveDateTime, Utc};
use reqwest::dns::Resolve;
use reqwest::header::{
    AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER,
};
use reqwest::{Client, ClientBuilder, Proxy, StatusCode, redirect};
use tokio::time::Instant;

use super::encrypt::{SubscriberKeys, seal};
use super::endpoint::Endpoint;
use super::proxy::{ProxyAddress, ProxyResolver};
use super::resolver::{PublicResolver, SystemResolver};
use super::tokens::Tokens;
use super::vapid::Vapid;

/// The longest that one try may take, from the name lookup to the answer.
const TRY_TIMEOUT: Duration = Duration::from_secs(5);
/// A message with less time left is not sent. Its TTL would be 0, which Apple refuses, and
/// nobody could still act on it.
const SHORTEST_TIME_TO_LIVE: Duration = Duration::from_secs(1);
/// How long to wait before the second try when the service does not say.
const DEFAULT_RETRY_DELAY: Duration = Duration::from_secs(1);
/// The longest topic (RFC 8030, section 5.4).
const MAX_TOPIC_BYTES: usize = 32;

/// The topic is not 1 to 32 characters of base64url.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a topic is 1 to 32 letters, digits, hyphens or underscores")]
pub struct InvalidTopic;

/// Marks messages that replace each other. The push service can read it, so it must be a
/// random value and never the id of a call, a conversation or a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Topic(String);

impl Topic {
    pub fn new(topic: &str) -> Result<Self, InvalidTopic> {
        let is_valid = (1..=MAX_TOPIC_BYTES).contains(&topic.len())
            && topic
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
        is_valid.then(|| Self(topic.to_owned())).ok_or(InvalidTopic)
    }

    /// The first 24 bytes of `hash`, which are as long as a topic can be.
    pub(crate) fn from_hash(hash: &[u8]) -> Self {
        let bytes = &hash[..hash.len().min(MAX_TOPIC_BYTES / 4 * 3)];
        Self(URL_SAFE_NO_PAD.encode(bytes))
    }
}

/// Whether a device that saves power is woken for the message (RFC 8030, section 5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    Normal,
    High,
}

impl Urgency {
    fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::High => "high",
        }
    }
}

/// One message for one subscription. No `Debug`: the payload is private.
pub struct Message<'a> {
    pub payload: &'a [u8],
    pub topic: &'a Topic,
    pub urgency: Urgency,
    /// When the message is of no more use. A push service does not deliver it after this.
    pub expires_at: Instant,
    /// When to stop trying to hand it over.
    pub deadline: Instant,
}

/// What became of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The push service took it.
    Accepted,
    /// The subscription no longer exists. It can be deleted.
    Gone,
    /// The service had no time for it, also at the second try if there was one.
    Busy(StatusCode),
    /// The service refused it for another reason.
    Rejected(StatusCode),
    /// No answer: no public address, no connection or no time left.
    Unreachable,
    /// The deadline passed, or the message lost its use, before a first try could start.
    TooLate,
    /// It could not be encrypted or signed, so nothing was sent.
    NotSealed,
}

impl Outcome {
    /// The name for the log and for counters.
    pub fn name(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Gone => "gone",
            Self::Busy(_) => "busy",
            Self::Rejected(_) => "rejected",
            Self::Unreachable => "unreachable",
            Self::TooLate => "too_late",
            Self::NotSealed => "not_sealed",
        }
    }

    /// The first digit of the answer's status, or `none` without an answer.
    pub fn status_class(self) -> &'static str {
        match self {
            Self::Accepted => "2xx",
            Self::Gone => "4xx",
            Self::Busy(status) | Self::Rejected(status) if status.is_server_error() => "5xx",
            Self::Busy(status) | Self::Rejected(status) if status.is_client_error() => "4xx",
            Self::Busy(_) | Self::Rejected(_) => "3xx",
            Self::Unreachable | Self::TooLate | Self::NotSealed => "none",
        }
    }

    fn from_status(status: StatusCode) -> Self {
        match status {
            StatusCode::NOT_FOUND | StatusCode::GONE => Self::Gone,
            StatusCode::TOO_MANY_REQUESTS => Self::Busy(status),
            status if status.is_server_error() => Self::Busy(status),
            status if status.is_success() => Self::Accepted,
            status => Self::Rejected(status),
        }
    }
}

/// Sends messages to push services.
pub struct PushClient {
    http: Client,
    tokens: Tokens,
}

/// A request that is ready to go. A second try sends the same bytes.
struct Prepared<'a> {
    endpoint: &'a Endpoint,
    message: &'a Message<'a>,
    body: Vec<u8>,
    authorization: HeaderValue,
}

/// The result of one try.
struct Answer {
    outcome: Outcome,
    /// How long to wait before the next try, if one makes sense.
    retry_after: Option<Duration>,
}

impl PushClient {
    /// A client that signs with `vapid` and sends through `proxy`, if there is one. Fails when TLS
    /// cannot be set up.
    pub fn new(vapid: Vapid, proxy: Option<&ProxyAddress>) -> reqwest::Result<Self> {
        let http = match proxy {
            None => http_client(PublicResolver(SystemResolver)),
            Some(proxy) => proxied_client(proxy, ProxyResolver(proxy.clone()))?,
        };
        let http = http.build()?;
        Ok(Self {
            http,
            tokens: Tokens::new(vapid),
        })
    }

    /// Encrypts `message` for `subscriber` and hands it to the push service. Tries a second time
    /// when the service is busy and the deadline leaves time for it.
    pub async fn send(
        &self,
        endpoint: &Endpoint,
        subscriber: &SubscriberKeys,
        message: &Message<'_>,
    ) -> Outcome {
        self.send_with(endpoint, subscriber, message, wait).await
    }

    /// [`Self::send`], where the caller does the waiting before a second try: `pause` gets the
    /// time that the service asks for. It answers what to keep until the second try is done, or
    /// nothing when the message is no longer wanted.
    pub async fn send_with<F, T>(
        &self,
        endpoint: &Endpoint,
        subscriber: &SubscriberKeys,
        message: &Message<'_>,
        pause: impl FnOnce(Duration) -> F,
    ) -> Outcome
    where
        F: Future<Output = Option<T>>,
    {
        let outcome = self.deliver(endpoint, subscriber, message, pause).await;
        if outcome == Outcome::Accepted {
            self.tokens.confirm(&endpoint.audience());
        }
        tracing::info!(
            service = endpoint.service().name(),
            outcome = outcome.name(),
            status = outcome.status_class(),
            "web push"
        );
        outcome
    }

    async fn deliver<F, T>(
        &self,
        endpoint: &Endpoint,
        subscriber: &SubscriberKeys,
        message: &Message<'_>,
        pause: impl FnOnce(Duration) -> F,
    ) -> Outcome
    where
        F: Future<Output = Option<T>>,
    {
        let Some(prepared) = self.prepare(endpoint, subscriber, message) else {
            return Outcome::NotSealed;
        };
        let first = self.try_once(&prepared).await;
        let time_left = message.deadline.saturating_duration_since(Instant::now());
        let Some(delay) = first.retry_after.filter(|delay| *delay < time_left) else {
            return first.outcome;
        };
        let Some(_kept) = pause(delay).await else {
            return first.outcome;
        };
        match self.try_once(&prepared).await.outcome {
            Outcome::TooLate => first.outcome,
            outcome => outcome,
        }
    }

    fn prepare<'a>(
        &self,
        endpoint: &'a Endpoint,
        subscriber: &SubscriberKeys,
        message: &'a Message<'a>,
    ) -> Option<Prepared<'a>> {
        let authorization = self
            .tokens
            .authorization(&endpoint.audience(), Utc::now())?;
        Some(Prepared {
            endpoint,
            message,
            body: seal(message.payload, subscriber).ok()?,
            authorization,
        })
    }

    async fn try_once(&self, prepared: &Prepared<'_>) -> Answer {
        let now = Instant::now();
        let time_to_live = prepared.message.expires_at.saturating_duration_since(now);
        let Some(timeout) = try_timeout(prepared.message.deadline, now)
            .filter(|_| time_to_live >= SHORTEST_TIME_TO_LIVE)
        else {
            return Answer::last(Outcome::TooLate);
        };
        let request = self
            .http
            .post(prepared.endpoint.as_str())
            .timeout(timeout)
            .header(AUTHORIZATION, prepared.authorization.clone())
            .header(CONTENT_ENCODING, "aes128gcm")
            .header(CONTENT_TYPE, "application/octet-stream")
            .header("TTL", time_to_live.as_secs())
            .header("Topic", &prepared.message.topic.0)
            .header("Urgency", prepared.message.urgency.as_str())
            .body(prepared.body.clone());
        match request.send().await {
            Ok(response) => Answer::from_response(response.status(), response.headers()),
            Err(_) => Answer::last(Outcome::Unreachable),
        }
    }
}

async fn wait(delay: Duration) -> Option<()> {
    tokio::time::sleep(delay).await;
    Some(())
}

impl Answer {
    fn last(outcome: Outcome) -> Self {
        Self {
            outcome,
            retry_after: None,
        }
    }

    fn from_response(status: StatusCode, headers: &HeaderMap) -> Self {
        let outcome = Outcome::from_status(status);
        let is_busy = matches!(outcome, Outcome::Busy(_));
        Self {
            outcome,
            retry_after: is_busy.then(|| retry_delay(headers, Utc::now())),
        }
    }
}

/// The rules for every connection. Every name is looked up by `resolver` alone. The HTTP
/// connector does not ask it about an IP address, so none may get here.
fn http_client(resolver: impl Resolve + 'static) -> ClientBuilder {
    Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(redirect::Policy::none())
        .dns_resolver(Arc::new(resolver))
}

/// The same client, which asks `proxy` for each connection. `resolver` has to find the proxy only.
fn proxied_client(
    proxy: &ProxyAddress,
    resolver: impl Resolve + 'static,
) -> reqwest::Result<ClientBuilder> {
    // After `no_proxy` in `http_client`, which removes every proxy set before it.
    Ok(http_client(resolver).proxy(Proxy::https(proxy.as_str())?))
}

/// The time that a try may take now, or nothing when the deadline has passed.
fn try_timeout(deadline: Instant, now: Instant) -> Option<Duration> {
    let time_left = deadline.saturating_duration_since(now);
    (!time_left.is_zero()).then(|| time_left.min(TRY_TIMEOUT))
}

/// How long the service asks to wait: seconds or a date (RFC 9110, section 10.2.3).
fn retry_delay(headers: &HeaderMap, now: DateTime<Utc>) -> Duration {
    headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| parse_seconds(value).or_else(|| parse_date(value, now)))
        .unwrap_or(DEFAULT_RETRY_DELAY)
}

fn parse_seconds(value: &str) -> Option<Duration> {
    value.parse().ok().map(Duration::from_secs)
}

/// The time from `now` to the date, which is nothing when the date has passed.
fn parse_date(value: &str, now: DateTime<Utc>) -> Option<Duration> {
    let date = NaiveDateTime::parse_from_str(value, "%a, %d %b %Y %H:%M:%S GMT").ok()?;
    Some((date.and_utc() - now).to_std().unwrap_or_default())
}

#[cfg(test)]
mod tests;
