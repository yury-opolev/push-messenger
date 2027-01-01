//! Rate limits (spec §5.6): per account and per IP, on signup, login, verification resend,
//! password reset, opening email links, handle lookup, template submission, the
//! template catalog and the call history, and on sign-in by token (Entra ID
//! or an external provider). Accounts are never locked; a
//! request over a limit is refused with `rate_limited` and a retry delay.
//!
//! Counters are fixed windows in Redis (`INCR`, then `EXPIRE … NX`), keyed by a hash of
//! the subject, so no email address or IP is stored in Redis. An IPv6 client is counted
//! by its /64 prefix, which one subscriber usually holds whole; an IPv4 address (also
//! mapped into IPv6) whole. Login counts per account **and** IP, so nobody can lock a user
//! out from another address, under a higher ceiling per account against guessing from
//! many addresses.
//!
//! When Redis does not answer within 500 ms the request is refused with a retryable
//! `unavailable` and a warning logged (fail closed): without counters nothing would slow
//! down signup floods, email bombing or guessing. Refresh is not limited, so signed-in
//! devices keep working.
//!
//! An email address is counted in the form that the database compares (`addresses`).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use redis::aio::ConnectionManager;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::computers::places::RedisPlaces;
use crate::error::AuthError;

mod addresses;

/// Whom a limit counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    /// The client's IP (an IPv6 /64).
    Ip,
    /// The account: an email address or a user id.
    Account,
    /// The account from one IP.
    AccountAndIp,
}

impl Scope {
    fn name(self) -> &'static str {
        match self {
            Self::Ip => "ip",
            Self::Account => "account",
            Self::AccountAndIp => "account_ip",
        }
    }
}

const HOUR: u64 = 3600;
const QUARTER: u64 = 900;
const MINUTE: u64 = 60;
const DAY: u64 = 24 * HOUR;

/// At most `max` requests per `seconds`.
const fn per(max: u32, seconds: u64) -> Limit {
    Limit {
        max,
        window: Duration::from_secs(seconds),
    }
}

const SIGNUP_LIMITS: &[(Scope, Limit)] =
    &[(Scope::Ip, per(20, HOUR)), (Scope::Account, per(5, HOUR))];
const LOGIN_LIMITS: &[(Scope, Limit)] = &[
    (Scope::Ip, per(60, QUARTER)),
    (Scope::AccountAndIp, per(10, QUARTER)),
    (Scope::Account, per(100, HOUR)),
];
const EMAIL_LIMITS: &[(Scope, Limit)] =
    &[(Scope::Ip, per(20, HOUR)), (Scope::Account, per(3, HOUR))];
const LINK_LIMITS: &[(Scope, Limit)] = &[(Scope::Ip, per(60, HOUR))];
// Spec §5.5: 20 lookups per hour per user.
const LOOKUP_LIMITS: &[(Scope, Limit)] =
    &[(Scope::Ip, per(120, HOUR)), (Scope::Account, per(20, HOUR))];
// The sessions of one person find each other as often as they work. This only stops a client that
// asks without end.
const OWN_SESSION_LOOKUP_LIMITS: &[(Scope, Limit)] = &[(Scope::Account, per(3000, HOUR))];
// Like login per IP; per identity once the token is known to be good.
const ENTRA_LIMITS: &[(Scope, Limit)] = &[(Scope::Ip, per(60, QUARTER))];
const ENTRA_ACCOUNT_LIMITS: &[(Scope, Limit)] = &[(Scope::Account, per(20, QUARTER))];
// Handles are public names: a few changes a day, so nobody cycles through them.
const HANDLE_CHANGE_LIMITS: &[(Scope, Limit)] =
    &[(Scope::Ip, per(30, HOUR)), (Scope::Account, per(5, DAY))];
const ADMIN_LIMITS: &[(Scope, Limit)] = &[(Scope::Ip, per(60, QUARTER))];
const ADMIN_AUTH_FAILURE_LIMITS: &[(Scope, Limit)] = &[(Scope::Ip, per(20, QUARTER))];
const AGENTS_LIMITS: &[(Scope, Limit)] = &[
    (Scope::Ip, per(300, QUARTER)),
    (Scope::Account, per(120, QUARTER)),
];
// All people of a company may share an address. This is against floods; one program that repeats a
// call meets the limit of its computer first.
const COMPUTER_KEY_LIMITS: &[(Scope, Limit)] = &[(Scope::Ip, per(6000, QUARTER))];
const CONNECTED_COMPUTER_LIMITS: &[(Scope, Limit)] = &[(Scope::Account, per(300, QUARTER))];
// Each submission waits for a review (spec 2026-10-26 rich message templates, D6).
const TEMPLATE_SUBMIT_LIMITS: &[(Scope, Limit)] =
    &[(Scope::Ip, per(60, HOUR)), (Scope::Account, per(10, HOUR))];
// Clients poll the catalog (spec D8), mostly answered 304; this only bounds a loop.
const TEMPLATE_CATALOG_LIMITS: &[(Scope, Limit)] = &[
    (Scope::Ip, per(600, MINUTE)),
    (Scope::Account, per(120, MINUTE)),
];
// Clients refresh the history on CallHistoryChanged; this only bounds a loop.
const CALL_HISTORY_LIMITS: &[(Scope, Limit)] = &[
    (Scope::Ip, per(600, MINUTE)),
    (Scope::Account, per(120, MINUTE)),
];
// Spec 2026-11-03 voice calls §8: 60 per user per hour (a client asks before each
// call and when its credentials near expiry), more per IP for shared addresses.
const TURN_LIMITS: &[(Scope, Limit)] =
    &[(Scope::Ip, per(600, HOUR)), (Scope::Account, per(60, HOUR))];
// A page reads its push subscription and renews it at each start, on every device of the person. So this
// allows 120 starts.
const PUSH_SUBSCRIPTION_LIMITS: &[(Scope, Limit)] = &[
    (Scope::Ip, per(600, HOUR)),
    (Scope::Account, per(240, HOUR)),
];
// An owner reads their agents' chats page by page; this bounds scraping with a
// stolen token (spec 2026-11-06 agent connections §5.3). Turning notifications off
// should always work, so the same high limit fits there.
const AGENT_OWNER_LIMITS: &[(Scope, Limit)] = &[
    (Scope::Ip, per(1200, HOUR)),
    (Scope::Account, per(600, HOUR)),
];

/// What is being limited. An action is plain data, so none can be made without a name and limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Action {
    /// The name in a counter's key. No two actions share one, or they would share a count.
    name: &'static str,
    /// In the order they are counted. A refused request is not counted by the limits after the
    /// one that refused it, so a guesser stopped per account and IP does not use up the
    /// account's ceiling.
    limits: &'static [(Scope, Limit)],
}

impl Action {
    pub const SIGNUP: Self = Self {
        name: "signup",
        limits: SIGNUP_LIMITS,
    };
    pub const LOGIN: Self = Self {
        name: "login",
        limits: LOGIN_LIMITS,
    };
    pub const RESEND_VERIFICATION: Self = Self {
        name: "resend",
        limits: EMAIL_LIMITS,
    };
    pub const FORGOT_PASSWORD: Self = Self {
        name: "forgot",
        limits: EMAIL_LIMITS,
    };
    /// Opening a verification or reset link.
    pub const OPEN_LINK: Self = Self {
        name: "link",
        limits: LINK_LIMITS,
    };
    pub const HANDLE_LOOKUP: Self = Self {
        name: "lookup",
        limits: LOOKUP_LIMITS,
    };
    /// A lookup that finds a session of the same person.
    pub const OWN_SESSION_LOOKUP: Self = Self {
        name: "own_session_lookup",
        limits: OWN_SESSION_LOOKUP_LIMITS,
    };
    /// `POST /v1/auth/{provider}` (Entra ID, an OpenID provider, an agent's key or the
    /// external provider), counted per IP before the token is checked; every provider
    /// shares the count.
    pub const ENTRA_SIGN_IN: Self = Self {
        name: "entra",
        limits: ENTRA_LIMITS,
    };
    /// `POST /v1/auth/{provider}`, counted per identity `(provider, issuer, subject)` once
    /// the token is accepted and admitted.
    pub const ENTRA_ACCOUNT: Self = Self {
        name: "entra_account",
        limits: ENTRA_ACCOUNT_LIMITS,
    };
    /// `PATCH /v1/users/me` with a handle: per IP and per user.
    pub const HANDLE_CHANGE: Self = Self {
        name: "handle_change",
        limits: HANDLE_CHANGE_LIMITS,
    };
    /// The admin API with the admin token, per IP.
    pub const ADMIN: Self = Self {
        name: "admin",
        limits: ADMIN_LIMITS,
    };
    /// Calls of the admin API without the right token, per IP; counted apart from
    /// [`Action::ADMIN`], so they never lock the token's holder out.
    pub const ADMIN_AUTH_FAILURE: Self = Self {
        name: "admin_auth_failure",
        limits: ADMIN_AUTH_FAILURE_LIMITS,
    };
    pub const AGENT_MANAGEMENT: Self = Self {
        name: "agents",
        limits: AGENTS_LIMITS,
    };
    /// The routes that a computer calls with its key, and its configuration: per IP.
    pub const COMPUTER_KEY: Self = Self {
        name: "computer_key",
        limits: COMPUTER_KEY_LIMITS,
    };
    /// The same routes, per connected computer, counted once the server has found it by its key.
    pub const CONNECTED_COMPUTER: Self = Self {
        name: "connected_computer",
        limits: CONNECTED_COMPUTER_LIMITS,
    };
    /// `POST /v1/templates`: per IP and per user.
    pub const TEMPLATE_SUBMIT: Self = Self {
        name: "template_submit",
        limits: TEMPLATE_SUBMIT_LIMITS,
    };
    /// `GET /v1/templates`: per IP and per user.
    pub const TEMPLATE_CATALOG: Self = Self {
        name: "template_catalog",
        limits: TEMPLATE_CATALOG_LIMITS,
    };
    /// `GET /v1/calls` and `DELETE /v1/calls/{call_id}`: per IP and per user.
    pub const CALL_HISTORY: Self = Self {
        name: "call_history",
        limits: CALL_HISTORY_LIMITS,
    };
    /// `GET /v1/calls/ice-servers`: per IP and per user.
    pub const TURN_CREDENTIALS: Self = Self {
        name: "turn",
        limits: TURN_LIMITS,
    };
    /// The owner routes of an agent, `/v1/agents/{agent_id}/…` (spec 2026-11-06 agent
    /// connections): per IP and per user.
    pub const AGENT_OWNER: Self = Self {
        name: "agent_owner",
        limits: AGENT_OWNER_LIMITS,
    };
    /// `GET` and `PUT /v1/devices/current/push`: per IP and per user.
    pub const PUSH_SUBSCRIPTION: Self = Self {
        name: "push_subscription",
        limits: PUSH_SUBSCRIPTION_LIMITS,
    };
    /// `DELETE /v1/devices/current/push`: per IP and per user. Counted apart, so that whoever
    /// has used up the renewals can still turn the notifications off.
    pub const PUSH_UNSUBSCRIBE: Self = Self {
        name: "push_unsubscribe",
        limits: AGENT_OWNER_LIMITS,
    };

    /// The limits of the action, in the order they are counted.
    pub fn limits(self) -> &'static [(Scope, Limit)] {
        self.limits
    }
}

/// At most `max` requests per `window`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    pub max: u32,
    pub window: Duration,
}

/// The answer of a counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Allowed,
    Limited { retry_after_s: u64 },
}

/// A store of fixed-window counters.
#[async_trait]
pub trait Counter: Send + Sync {
    /// Counts one request against `key` and says whether it is within `limit`.
    async fn hit(&self, key: &str, limit: Limit) -> Result<Outcome, String>;
}

/// The rate limits of the API over one counter store.
#[derive(Clone)]
pub struct Limits {
    counter: Arc<dyn Counter>,
}

impl std::fmt::Debug for Limits {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Limits")
    }
}

impl Limits {
    pub fn new(counter: Arc<dyn Counter>) -> Self {
        Self { counter }
    }

    /// Counts a request for `action` from `ip` about `account` (a user id or an identity;
    /// [`Limits::check_address`] is for an email address); `RateLimited` if any of its
    /// limits is exceeded. A failing counter refuses the request with the retryable
    /// `Unavailable`.
    pub async fn check(
        &self,
        action: Action,
        ip: Option<IpAddr>,
        account: Option<&str>,
    ) -> Result<(), AuthError> {
        let account = account.map(|account| account.trim().to_lowercase());
        self.count(action, action.limits(), (ip, account)).await
    }

    /// Counts against `limits` of `action`, in their order. The account is taken as it is.
    async fn count(
        &self,
        action: Action,
        limits: &[(Scope, Limit)],
        (ip, account): (Option<IpAddr>, Option<String>),
    ) -> Result<(), AuthError> {
        let ip = ip.map(ip_subject);
        for &(scope, limit) in limits {
            let subject = match (scope, &ip, &account) {
                (Scope::Ip, Some(ip), _) => ip.clone(),
                (Scope::Account, _, Some(account)) => account.clone(),
                // Length-prefixed, so no account and IP pair can pose as another.
                (Scope::AccountAndIp, Some(ip), Some(account)) => {
                    format!("{}:{account}{ip}", account.len())
                }
                _ => continue,
            };
            match self.counter.hit(&key(action, scope, &subject), limit).await {
                Ok(Outcome::Allowed) => {}
                Ok(Outcome::Limited { retry_after_s }) => {
                    return Err(AuthError::RateLimited { retry_after_s });
                }
                Err(error) => {
                    tracing::warn!(%error, action = action.name, "rate limit not checked; refusing the request");
                    return Err(AuthError::Unavailable);
                }
            }
        }
        Ok(())
    }
}

/// What an IP is counted as: an IPv4 address whole, also when mapped into IPv6; an IPv6
/// address by its /64 prefix, since one subscriber usually gets a whole /64.
fn ip_subject(ip: IpAddr) -> String {
    match ip.to_canonical() {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => {
            let segments = address.segments();
            format!(
                "{:x}:{:x}:{:x}:{:x}::/64",
                segments[0], segments[1], segments[2], segments[3]
            )
        }
    }
}

/// `rl:{action}:{scope}:{hash}`: the subject is hashed, never stored.
fn key(action: Action, scope: Scope, subject: &str) -> String {
    let digest = Sha256::digest(subject.as_bytes());
    let hex: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("rl:{}:{}:{hex}", action.name, scope.name())
}

/// How long a Redis call may take before the request is refused without it.
pub const REDIS_TIMEOUT: Duration = Duration::from_millis(500);

/// Counters in Redis.
#[derive(Clone)]
pub struct RedisCounter {
    connection: ConnectionManager,
    shutdown: CancellationToken,
}

impl RedisCounter {
    /// Connects to Redis at `url`; the connection reconnects by itself. Calls give up
    /// when `shutdown` is cancelled.
    pub async fn connect(url: &str, shutdown: CancellationToken) -> redis::RedisResult<Self> {
        Self::with_connector(&push_credentials::RedisConnector::password(url)?, shutdown).await
    }

    /// Counters through `connector` (password or Entra ID).
    pub async fn with_connector(
        connector: &push_credentials::RedisConnector,
        shutdown: CancellationToken,
    ) -> redis::RedisResult<Self> {
        let connection = connector
            .connection_manager(redis::aio::ConnectionManagerConfig::new())
            .await?;
        Ok(Self {
            connection,
            shutdown,
        })
    }

    /// Who is connected, read through the same connection.
    pub(crate) fn places(&self) -> Arc<RedisPlaces> {
        Arc::new(RedisPlaces::new(self.connection.clone()))
    }
}

#[async_trait]
impl Counter for RedisCounter {
    async fn hit(&self, key: &str, limit: Limit) -> Result<Outcome, String> {
        let window = limit.window.as_secs().max(1);
        let mut pipeline = redis::pipe();
        pipeline
            .atomic()
            .incr(key, 1)
            .cmd("EXPIRE")
            .arg(key)
            .arg(window)
            .arg("NX")
            .ignore()
            .ttl(key);
        // Sent again once if the connection had been closed: a hit counted twice, once,
        // only tightens the limit a little.
        let (pipeline, connection) = (&pipeline, &self.connection);
        let call = push_credentials::retry_if_dropped(|| async move {
            pipeline
                .query_async::<(u64, i64)>(&mut connection.clone())
                .await
        });
        let (count, ttl) = tokio::select! {
            () = self.shutdown.cancelled() => return Err("shutting down".to_owned()),
            result = tokio::time::timeout(REDIS_TIMEOUT, call) => result
                .map_err(|_| "redis did not answer in time".to_owned())?
                .map_err(|error| error.to_string())?,
        };
        if count <= u64::from(limit.max) {
            Ok(Outcome::Allowed)
        } else {
            Ok(Outcome::Limited {
                retry_after_s: ttl.max(1) as u64,
            })
        }
    }
}

/// Counters in this process, for tests and single-instance local runs.
#[derive(Debug, Default)]
pub struct MemoryCounter {
    counts: Mutex<HashMap<String, (u32, Instant)>>,
}

#[async_trait]
impl Counter for MemoryCounter {
    async fn hit(&self, key: &str, limit: Limit) -> Result<Outcome, String> {
        let now = Instant::now();
        let mut counts = self.counts.lock().expect("not poisoned");
        let (count, ends) = counts
            .entry(key.to_owned())
            .or_insert((0, now + limit.window));
        if now >= *ends {
            *count = 0;
            *ends = now + limit.window;
        }
        *count += 1;
        if *count <= limit.max {
            Ok(Outcome::Allowed)
        } else {
            Ok(Outcome::Limited {
                retry_after_s: ends.saturating_duration_since(now).as_secs().max(1),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Broken;

    #[async_trait]
    impl Counter for Broken {
        async fn hit(&self, _key: &str, _limit: Limit) -> Result<Outcome, String> {
            Err("connection refused".to_owned())
        }
    }

    fn ip(last: u8) -> Option<IpAddr> {
        Some(IpAddr::from([10, 0, 0, last]))
    }

    fn memory() -> Limits {
        Limits::new(Arc::new(MemoryCounter::default()))
    }

    #[tokio::test]
    async fn an_account_is_limited_across_ips_and_an_ip_across_accounts() {
        let limits = memory();
        for attempt in 0..3 {
            limits
                .check(
                    Action::RESEND_VERIFICATION,
                    ip(attempt),
                    Some("a@example.com"),
                )
                .await
                .unwrap();
        }
        let refused = limits
            .check(Action::RESEND_VERIFICATION, ip(9), Some("A@Example.com "))
            .await;
        assert!(
            matches!(refused, Err(AuthError::RateLimited { retry_after_s }) if retry_after_s > 3000),
            "{refused:?}"
        );
        // Other accounts from one IP: 20 per hour.
        for attempt in 0..20 {
            limits
                .check(
                    Action::SIGNUP,
                    ip(1),
                    Some(&format!("{attempt}@example.com")),
                )
                .await
                .unwrap();
        }
        assert!(
            limits
                .check(Action::SIGNUP, ip(1), Some("new@example.com"))
                .await
                .is_err()
        );
        assert!(
            limits
                .check(Action::SIGNUP, ip(2), Some("new@example.com"))
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn login_counts_per_account_and_ip_under_a_ceiling_per_account() {
        let limits = memory();
        for _ in 0..10 {
            limits
                .check(Action::LOGIN, ip(1), Some("a@example.com"))
                .await
                .unwrap();
        }
        let refused = limits
            .check(Action::LOGIN, ip(1), Some("a@example.com"))
            .await;
        assert!(
            matches!(refused, Err(AuthError::RateLimited { retry_after_s }) if retry_after_s <= 900),
            "{refused:?}"
        );
        // The owner, from another address, is not locked out.
        limits
            .check(Action::LOGIN, ip(2), Some("a@example.com"))
            .await
            .unwrap();
        // Guessing from many addresses meets the ceiling: 100 per hour, 89 to go.
        for attempt in 0..89u8 {
            limits
                .check(Action::LOGIN, ip(3 + attempt / 10), Some("a@example.com"))
                .await
                .unwrap();
        }
        let refused = limits
            .check(Action::LOGIN, ip(12), Some("a@example.com"))
            .await;
        assert!(
            matches!(refused, Err(AuthError::RateLimited { retry_after_s }) if retry_after_s > 900),
            "{refused:?}"
        );
    }

    #[tokio::test]
    async fn ipv6_clients_are_counted_by_their_64_prefix() {
        let limits = memory();
        for host in 0..20u16 {
            let address = IpAddr::from([0x2001, 0xdb8, 1, 2, host, 0, 0, 1]);
            limits
                .check(Action::OPEN_LINK, Some(address), None)
                .await
                .unwrap();
        }
        for _ in 0..40 {
            limits
                .check(Action::OPEN_LINK, "2001:db8:1:2::ffff".parse().ok(), None)
                .await
                .unwrap();
        }
        assert!(
            limits
                .check(Action::OPEN_LINK, "2001:db8:1:2:9::9".parse().ok(), None)
                .await
                .is_err(),
            "60 per hour for the whole /64"
        );
        assert!(
            limits
                .check(Action::OPEN_LINK, "2001:db8:1:3::1".parse().ok(), None)
                .await
                .is_ok(),
            "another /64"
        );
        assert_eq!(
            ip_subject("::ffff:10.0.0.1".parse().unwrap()),
            ip_subject("10.0.0.1".parse().unwrap())
        );
    }

    #[test]
    fn handle_lookups_follow_the_spec() {
        assert!(Action::HANDLE_LOOKUP.limits().contains(&(
            Scope::Account,
            Limit {
                max: 20,
                window: Duration::from_secs(3600)
            }
        )));
    }

    #[tokio::test]
    async fn a_failing_counter_refuses_with_a_retryable_error() {
        let limits = Limits::new(Arc::new(Broken));
        let refused = limits
            .check(Action::LOGIN, ip(1), Some("a@example.com"))
            .await;
        assert_eq!(refused, Err(AuthError::Unavailable));
        assert!(AuthError::Unavailable.retryable());
        assert_eq!(AuthError::Unavailable.status(), 503);
    }

    #[test]
    fn every_action_has_a_counter_of_its_own() {
        let actions = [
            Action::SIGNUP,
            Action::LOGIN,
            Action::RESEND_VERIFICATION,
            Action::FORGOT_PASSWORD,
            Action::OPEN_LINK,
            Action::HANDLE_LOOKUP,
            Action::OWN_SESSION_LOOKUP,
            Action::ENTRA_SIGN_IN,
            Action::ENTRA_ACCOUNT,
            Action::HANDLE_CHANGE,
            Action::ADMIN,
            Action::ADMIN_AUTH_FAILURE,
            Action::AGENT_MANAGEMENT,
            Action::COMPUTER_KEY,
            Action::CONNECTED_COMPUTER,
            Action::TEMPLATE_SUBMIT,
            Action::TEMPLATE_CATALOG,
            Action::CALL_HISTORY,
            Action::TURN_CREDENTIALS,
            Action::AGENT_OWNER,
            Action::PUSH_SUBSCRIPTION,
            Action::PUSH_UNSUBSCRIBE,
        ];
        let names: std::collections::HashSet<_> =
            actions.iter().map(|action| action.name).collect();
        assert_eq!(names.len(), actions.len());
    }

    #[test]
    fn keys_hash_the_subject() {
        let key = key(Action::LOGIN, Scope::Account, "alice@example.com");
        assert!(key.starts_with("rl:login:account:"), "{key}");
        assert!(!key.contains("alice"), "{key}");
        assert_eq!(key.len(), "rl:login:account:".len() + 32);
    }
}
