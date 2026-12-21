//! The signing keys of an identity provider, shared by every sign-in that checks tokens
//! itself. Keys are fetched on first use (and warmed at start-up), kept for `max_age`,
//! fetched again for a token naming an unknown key at most every `unknown_kid_cooldown`,
//! and kept up to `stale_for` longer while the provider is down. Without usable keys the
//! sign-in fails closed. A cache's fetches are serialised by its lock, so a burst of
//! sign-ins fetches once.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use jsonwebtoken::DecodingKey;
use serde::Deserialize;
use serde::de::DeserializeOwned;

/// Largest metadata or key set read.
const MAX_DOCUMENT_BYTES: usize = 256 * 1024;
/// Most keys taken from one key set.
const MAX_KEYS: usize = 64;
/// Longest wait for a connection.
const MAX_CONNECT: Duration = Duration::from_secs(5);

/// How keys are kept and fetched. Tests shorten these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyTiming {
    /// Keys older than this are fetched again before use.
    pub max_age: Duration,
    /// While fetching fails, keys up to `max_age + stale_for` old are still used.
    pub stale_for: Duration,
    /// A token naming an unknown key fetches the keys again at most this often.
    pub unknown_kid_cooldown: Duration,
    /// After a failed fetch, the next one waits this long; sign-ins fail meanwhile unless
    /// cached keys are still usable.
    pub retry_after_failure: Duration,
    /// Each request's limit, the answer included.
    pub fetch_timeout: Duration,
}

impl Default for KeyTiming {
    fn default() -> Self {
        Self {
            max_age: Duration::from_secs(24 * 3600),
            stale_for: Duration::from_secs(24 * 3600),
            unknown_kid_cooldown: Duration::from_secs(300),
            retry_after_failure: Duration::from_secs(10),
            fetch_timeout: Duration::from_secs(10),
        }
    }
}

/// The keys of one source, by key id.
#[derive(Default)]
pub(crate) struct KeyCache {
    cached: tokio::sync::Mutex<Cached>,
}

#[derive(Default)]
struct Cached {
    keys: HashMap<String, DecodingKey>,
    fetched_at: Option<Instant>,
    tried_at: Option<Instant>,
    last_error: Option<String>,
}

impl KeyCache {
    /// Fetches the keys if they never were: `None` when they are there already.
    pub(crate) async fn warm<F, Fut>(&self, fetch: F) -> Option<Result<(), String>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<HashMap<String, DecodingKey>, String>>,
    {
        let mut cached = self.cached.lock().await;
        if cached.fetched_at.is_some() {
            return None;
        }
        cached.tried_at = Some(Instant::now());
        Some(cached.store(fetch().await))
    }

    /// The key `kid`; `None` if the source does not publish it. An error, with its reason,
    /// when no usable keys can be had.
    pub(crate) async fn key<F, Fut>(
        &self,
        kid: &str,
        timing: KeyTiming,
        fetch: F,
    ) -> Result<Option<DecodingKey>, String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<HashMap<String, DecodingKey>, String>>,
    {
        let mut cached = self.cached.lock().await;
        let now = Instant::now();
        if cached.is_fetch_due(kid, timing, now) {
            cached.tried_at = Some(now);
            if cached.store(fetch().await).is_ok() {
                return Ok(cached.keys.get(kid).cloned());
            }
        }
        if !cached.is_younger_than(timing.max_age + timing.stale_for, now) {
            return Err(cached
                .last_error
                .clone()
                .unwrap_or_else(|| "no current signing keys".to_owned()));
        }
        Ok(cached.keys.get(kid).cloned())
    }
}

impl Cached {
    fn is_younger_than(&self, age: Duration, now: Instant) -> bool {
        self.fetched_at
            .is_some_and(|at| now.duration_since(at) < age)
    }

    /// Whether the keys are too old or lack `kid`, and the last try is long enough ago.
    fn is_fetch_due(&self, kid: &str, timing: KeyTiming, now: Instant) -> bool {
        let fresh = self.is_younger_than(timing.max_age, now);
        let wait = if fresh {
            timing.unknown_kid_cooldown
        } else {
            timing.retry_after_failure
        };
        let due = self
            .tried_at
            .is_none_or(|at| now.duration_since(at) >= wait);
        due && (!fresh || !self.keys.contains_key(kid))
    }

    /// Keeps fetched keys; after a failure the earlier ones stay.
    fn store(
        &mut self,
        fetched: Result<HashMap<String, DecodingKey>, String>,
    ) -> Result<(), String> {
        match fetched {
            Ok(keys) => {
                self.keys = keys;
                self.fetched_at = Some(Instant::now());
                self.last_error = None;
                Ok(())
            }
            Err(error) => {
                self.last_error = Some(error.clone());
                Err(error)
            }
        }
    }
}

/// A key set as a provider publishes it.
#[derive(Deserialize)]
pub(crate) struct KeySet {
    #[serde(default)]
    keys: Vec<Jwk>,
}

#[derive(Deserialize)]
struct Jwk {
    #[serde(default)]
    kty: String,
    #[serde(default, rename = "use")]
    usage: Option<String>,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default)]
    n: Option<String>,
    #[serde(default)]
    e: Option<String>,
}

/// The client that fetches keys. It follows no redirect: the keys come from the configured
/// address only.
pub(crate) fn http_client(timing: KeyTiming) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(timing.fetch_timeout.min(MAX_CONNECT))
        .timeout(timing.fetch_timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

/// The RSA signing keys of `set`, by key id.
pub(crate) fn rsa_keys(set: KeySet) -> Result<HashMap<String, DecodingKey>, String> {
    let keys: HashMap<String, DecodingKey> = set
        .keys
        .into_iter()
        .take(MAX_KEYS)
        .filter(|key| key.kty == "RSA" && key.usage.as_deref().is_none_or(|usage| usage == "sig"))
        .filter_map(|key| {
            let decoding =
                DecodingKey::from_rsa_components(key.n.as_deref()?, key.e.as_deref()?).ok()?;
            Some((key.kid?, decoding))
        })
        .collect();
    if keys.is_empty() {
        return Err("the key set has no RSA signing key".to_owned());
    }
    Ok(keys)
}

/// A JSON document, read up to [`MAX_DOCUMENT_BYTES`].
pub(crate) async fn json_document<T: DeserializeOwned>(
    http: &reqwest::Client,
    url: &str,
) -> Result<T, String> {
    let mut response = http.get(url).send().await.map_err(describe)?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(describe)? {
        if body.len() + chunk.len() > MAX_DOCUMENT_BYTES {
            return Err("the answer is larger than 256 KiB".to_owned());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| "the answer is not the expected JSON".to_owned())
}

fn describe(error: reqwest::Error) -> String {
    if error.is_timeout() {
        "the request timed out".to_owned()
    } else {
        "the authority could not be reached".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::future::IntoFuture;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::response::Redirect;
    use axum::routing::get;
    use serde_json::{Value, json};

    use super::*;
    use crate::entra::testing::{KEY_A, KEY_B};

    /// Reads `path` of a provider that has `router`, as a sign-in reads its keys.
    async fn read(router: Router, path: &str) -> Result<Value, String> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(axum::serve(listener, router).into_future());
        let http = http_client(KeyTiming::default()).unwrap();
        json_document(&http, &format!("http://{address}{path}")).await
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed() {
        let visits = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&visits);
        let elsewhere = move || async move {
            counted.fetch_add(1, Ordering::SeqCst);
            "{}"
        };
        let router = Router::new()
            .route("/keys", get(async || Redirect::temporary("/elsewhere")))
            .route("/elsewhere", get(elsewhere));
        assert_eq!(read(router, "/keys").await, Err("HTTP 307".to_owned()));
        assert_eq!(visits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn an_answer_of_256_kib_is_read_and_a_longer_one_is_not() {
        let text = |bytes: usize| format!("\"{}\"", "a".repeat(bytes - 2));
        let (longest, too_long) = (text(256 * 1024), text(256 * 1024 + 1));
        let router = Router::new()
            .route("/longest", get(async || longest))
            .route("/too-long", get(async || too_long));
        assert!(read(router.clone(), "/longest").await.is_ok());
        assert_eq!(
            read(router, "/too-long").await,
            Err("the answer is larger than 256 KiB".to_owned())
        );
    }

    fn key_ids(keys: &[Value]) -> Result<Vec<String>, String> {
        let set = serde_json::from_value(json!({ "keys": keys })).unwrap();
        rsa_keys(set).map(|keys| keys.into_keys().collect())
    }

    #[test]
    fn only_rsa_keys_for_signatures_with_an_id_are_taken() {
        let changed = |name: &str, value: Value| {
            let mut key = KEY_B.jwk();
            key[name] = value;
            key
        };
        for other in [
            changed("use", json!("enc")),
            changed("kty", json!("EC")),
            changed("kid", Value::Null),
            changed("n", Value::Null),
        ] {
            let only_a = Ok(vec![KEY_A.kid.to_owned()]);
            assert_eq!(key_ids(&[KEY_A.jwk(), other.clone()]), only_a);
            assert!(
                key_ids(&[other])
                    .unwrap_err()
                    .contains("no RSA signing key")
            );
        }
    }
}
