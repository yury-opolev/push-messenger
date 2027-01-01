//! Rate limits of the gateway: the requests that let someone guess or probe (redeeming
//! invites, contact requests, creating invites, presence reads), `Identify` per device
//! (spec §7.3), writes (`Send`, `Edit`, `Delete`) and reactions per user, `CallInvite` per user,
//! every other request per user as a read or a change, and frames per connection.
//!
//! Request limits are fixed windows in Redis (`INCR`, then `EXPIRE … NX`), keyed by a
//! hash of the subject, so no user id or IP is stored in Redis; they count across every
//! gateway. When Redis does not answer within 500 ms the request is refused with a
//! retryable `UNAVAILABLE` and a warning (fail closed, like auth-svc): without counters
//! nothing would stop someone guessing invite codes; `CallInvite` fails closed too (calls
//! need Redis anyway). `Identify`, writes, reads and changes fail
//! open instead: signed-in devices must keep connecting and messaging while Redis is down
//! (spec §12, test 4); meanwhile these are bounded only by the frame budget. After a failure
//! reads and changes do not ask Redis for a few seconds, so one that hangs does not hold them up.
//!
//! The frame budget is per connection, in memory: a token bucket of 100 frames refilled
//! at 20 a second. A connection that runs dry is closed with 4004.

use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use push_proto::v1::request;
use redis::aio::ConnectionManager;
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// What is being limited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// `RedeemInvite`: guessing codes.
    RedeemInvite,
    /// `ContactRequest`: probing user ids, or flooding users with requests.
    ContactRequest,
    /// `CreateInvite`: filling the invite table.
    CreateInvite,
    /// `Identify`, per device: reconnect loops.
    Identify,
    /// `Send`, `Edit` and `Delete`, per user across their devices: flooding conversations
    /// and storage.
    Write,
    /// `GetPresence`, per user: probing who is online, or loading Redis with batch reads.
    Presence,
    /// `CallInvite`, per user, refused or not: ringing people over and over. The limit is
    /// configured (`PUSH_CALLS_ATTEMPTS_PER_HOUR`, [`Limits::with_call_attempts`]).
    CallInvite,
    /// RecordAgentActions, per user: a bridge batches every two seconds, so this is far above
    /// normal and below a flood of records.
    AgentActions,
    /// `SetReaction` and `SeeReactions`, per user: each one writes and is told to others or to
    /// the user's own devices.
    Reaction,
    /// `SyncReactions`, per user: one may read up to 500 chats.
    ReactionSync,
    /// Lists, history and links, per user across their devices.
    Read,
    /// Changes of contacts, chats, groups and settings, per user across their devices.
    Change,
}

/// Whom a limit counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    /// The client's IP (an IPv6 /64).
    Ip,
    User,
    Device,
}

/// At most `max` per `window`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    pub max: u32,
    pub window: Duration,
}

const fn per(max: u32, seconds: u64) -> Limit {
    Limit {
        max,
        window: Duration::from_secs(seconds),
    }
}

const HOUR: u64 = 3600;
/// `CallInvite` frames a user may send per hour unless configured otherwise.
const DEFAULT_CALL_ATTEMPTS: u32 = 30;
/// Lists, pages of history and links a user may read per minute unless configured otherwise. An
/// app reads two lists and a page for each chat that it shows, so ten apps that connect at once
/// with 200 chats each read about 2000.
pub(crate) const DEFAULT_READS: u32 = 3000;
/// Changes of contacts, chats, groups and settings a user may make per minute unless configured
/// otherwise: five each second, more than a person who tidies up a long list.
pub(crate) const DEFAULT_CHANGES: u32 = 300;
const MINUTE: u64 = 60;

impl Action {
    /// The action that a request is limited as. Every kind is named here, so a new one needs a
    /// decision.
    pub fn of(body: &request::Body) -> Self {
        match body {
            // A preview checks a code as a redeem does, so it shares the redeem's budget.
            request::Body::RedeemInvite(_) | request::Body::PreviewInvite(_) => Self::RedeemInvite,
            request::Body::ContactRequest(_) => Self::ContactRequest,
            request::Body::CreateInvite(_) => Self::CreateInvite,
            request::Body::GetPresence(_) => Self::Presence,
            request::Body::RecordAgentActions(_) => Self::AgentActions,
            request::Body::SetReaction(_) | request::Body::SeeReactions(_) => Self::Reaction,
            request::Body::SyncReactions(_) => Self::ReactionSync,
            request::Body::ListConversations(_)
            | request::Body::FetchHistory(_)
            | request::Body::ListContacts(_)
            | request::Body::GetAgentSettings(_)
            | request::Body::ListOutgoingActions(_)
            | request::Body::AttachmentLink(_) => Self::Read,
            request::Body::OpenDirect(_)
            | request::Body::ContactAccept(_)
            | request::Body::ContactDecline(_)
            | request::Body::ContactBlock(_)
            | request::Body::ContactUnblock(_)
            | request::Body::RevokeInvite(_)
            | request::Body::CreateGroup(_)
            | request::Body::AddMembers(_)
            | request::Body::RemoveMember(_)
            | request::Body::LeaveGroup(_)
            | request::Body::RenameGroup(_)
            | request::Body::SetRole(_)
            | request::Body::SetPresenceSharing(_)
            | request::Body::HideConversation(_)
            | request::Body::UnhideConversation(_)
            | request::Body::SetAuditOptOut(_)
            | request::Body::WorkFinished(_) => Self::Change,
        }
    }

    /// Whether the action goes on while the counters cannot be reached: what an app needs to
    /// connect and to show and change its chats, as writes do.
    fn fails_open(self) -> bool {
        matches!(
            self,
            Self::Identify | Self::Write | Self::Read | Self::Change
        )
    }

    fn name(self) -> &'static str {
        match self {
            Self::RedeemInvite => "redeem",
            Self::ContactRequest => "contact",
            Self::CreateInvite => "invite",
            Self::Identify => "identify",
            Self::Write => "write",
            Self::Presence => "presence",
            Self::CallInvite => "call",
            Self::AgentActions => "agent_actions",
            Self::Reaction | Self::ReactionSync | Self::Read | Self::Change => self.short_name(),
        }
    }

    fn short_name(self) -> &'static str {
        match self {
            Self::Reaction => "reaction",
            Self::ReactionSync => "reaction_sync",
            Self::Read => "read",
            _ => "change",
        }
    }

    /// The limits of the action, in the order they are counted. A request refused by one
    /// is not counted by the later ones. None for an action whose limit is configured:
    /// [`Limits`] knows it.
    pub fn limits(self) -> &'static [(Scope, Limit)] {
        // 50-bit codes: 20 guesses an hour per user and 60 per address. The user is
        // counted first, so a user over their own limit does not use up the quota of an
        // address shared behind NAT.
        const REDEEM: &[(Scope, Limit)] =
            &[(Scope::User, per(20, HOUR)), (Scope::Ip, per(60, HOUR))];
        const CONTACT: &[(Scope, Limit)] =
            &[(Scope::User, per(30, HOUR)), (Scope::Ip, per(120, HOUR))];
        const INVITE: &[(Scope, Limit)] = &[(Scope::User, per(20, HOUR))];
        const IDENTIFY: &[(Scope, Limit)] = &[(Scope::Device, per(30, MINUTE))];
        // Two a second on average, in bursts: far above a person typing, on all their
        // devices together; the hour caps a sustained flood.
        const WRITE: &[(Scope, Limit)] = &[
            (Scope::User, per(120, MINUTE)),
            (Scope::User, per(3000, HOUR)),
        ];
        // Two batch reads a second: a client reads its contact list on start and on
        // reconnects, then hears changes pushed.
        const PRESENCE: &[(Scope, Limit)] = &[(Scope::User, per(120, MINUTE))];
        const AGENT_ACTIONS: &[(Scope, Limit)] = &[(Scope::User, per(120, MINUTE))];
        // One a second: a client asks after a connect and when a change is missing, and a
        // long absence comes in parts of 500 changes.
        const REACTION_SYNC: &[(Scope, Limit)] = &[(Scope::User, per(60, MINUTE))];
        match self {
            Self::RedeemInvite => REDEEM,
            Self::ContactRequest => CONTACT,
            Self::CreateInvite => INVITE,
            Self::Identify => IDENTIFY,
            // Reactions have the limits of writes, with a count of their own.
            Self::Write | Self::Reaction => WRITE,
            Self::ReactionSync => REACTION_SYNC,
            Self::Presence => PRESENCE,
            Self::AgentActions => AGENT_ACTIONS,
            Self::CallInvite | Self::Read | Self::Change => &[],
        }
    }
}

impl Scope {
    fn name(self) -> &'static str {
        match self {
            Self::Ip => "ip",
            Self::User => "user",
            Self::Device => "device",
        }
    }
}

/// The answer of a counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Allowed,
    Limited { retry_after_s: u32 },
}

/// A store of fixed-window counters.
#[async_trait]
pub trait Counter: Send + Sync {
    /// Counts one hit against `key`; whether it is within `limit`.
    async fn hit(&self, key: &str, limit: Limit) -> Result<Outcome, String>;
}

/// Why a limit refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Over the limit: retry after this many seconds.
    Limited { retry_after_s: u32 },
    /// The counters could not be reached.
    Unavailable,
}

/// The gateway's rate limits over one counter store.
#[derive(Clone)]
pub struct Limits {
    counter: Arc<dyn Counter>,
    /// The `CallInvite` limit: per user, per hour.
    call_attempts: [(Scope, Limit); 1],
    /// The limits of `Read` and `Change`: per user, per minute.
    reads: [(Scope, Limit); 1],
    changes: [(Scope, Limit); 1],
    /// Until when reads and changes do not ask the counters, which did not answer.
    rest_until: Arc<Mutex<Option<Instant>>>,
}

impl std::fmt::Debug for Limits {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Limits")
    }
}

/// Who did something: the subjects an action may be counted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Subject {
    pub ip: Option<IpAddr>,
    pub user: Option<Uuid>,
    pub device: Option<Uuid>,
}

impl Limits {
    pub fn new(counter: Arc<dyn Counter>) -> Self {
        Self {
            counter,
            call_attempts: [(Scope::User, per(DEFAULT_CALL_ATTEMPTS, HOUR))],
            reads: [(Scope::User, per(DEFAULT_READS, MINUTE))],
            changes: [(Scope::User, per(DEFAULT_CHANGES, MINUTE))],
            rest_until: Arc::default(),
        }
    }

    /// Counts at most `max` `CallInvite` frames per user per hour.
    pub fn with_call_attempts(mut self, max: u32) -> Self {
        self.call_attempts = [(Scope::User, per(max, HOUR))];
        self
    }

    /// Counts at most `reads` and `changes` per user per minute.
    pub fn with_requests(mut self, reads: u32, changes: u32) -> Self {
        self.reads = [(Scope::User, per(reads, MINUTE))];
        self.changes = [(Scope::User, per(changes, MINUTE))];
        self
    }

    /// Counts a request by its kind. Without counters a read or a change goes on.
    pub async fn check_request(&self, body: &request::Body, who: Subject) -> Result<(), Refused> {
        self.pass(Action::of(body), who).await
    }

    /// Counts `action`; one that needs no counters goes on without them. A read or a change does
    /// not even ask for some seconds after a failure: an app sends many, one after another, and
    /// each would wait for the time limit.
    pub(crate) async fn pass(&self, action: Action, who: Subject) -> Result<(), Refused> {
        if matches!(action, Action::Read | Action::Change) && self.counters_rest() {
            return Ok(());
        }
        match self.check(action, who).await {
            Err(Refused::Unavailable) if action.fails_open() => Ok(()),
            checked => checked,
        }
    }

    fn rest(&self) -> MutexGuard<'_, Option<Instant>> {
        (self.rest_until.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    fn counters_rest(&self) -> bool {
        self.rest().is_some_and(|until| Instant::now() < until)
    }

    fn limits_of(&self, action: Action) -> &[(Scope, Limit)] {
        match action {
            Action::CallInvite => &self.call_attempts,
            Action::Read => &self.reads,
            Action::Change => &self.changes,
            other => other.limits(),
        }
    }

    /// Counts `action` by `subject`. A failing counter is `Unavailable`; the caller
    /// decides whether that refuses.
    pub async fn check(&self, action: Action, subject: Subject) -> Result<(), Refused> {
        for &(scope, limit) in self.limits_of(action) {
            let id = match scope {
                Scope::Ip => subject.ip.map(ip_subject),
                Scope::User => subject.user.map(|user| user.to_string()),
                Scope::Device => subject.device.map(|device| device.to_string()),
            };
            let Some(id) = id else {
                continue;
            };
            match self
                .counter
                .hit(&key(action, scope, limit, &id), limit)
                .await
            {
                Ok(Outcome::Allowed) => {}
                Ok(Outcome::Limited { retry_after_s }) => {
                    return Err(Refused::Limited { retry_after_s });
                }
                Err(error) => {
                    *self.rest() = Some(Instant::now() + COUNTERS_REST);
                    tracing::warn!(%error, action = action.name(), "rate limit not checked");
                    return Err(Refused::Unavailable);
                }
            }
        }
        Ok(())
    }
}

/// What an IP is counted as: an IPv4 address whole, also when mapped into IPv6; an IPv6
/// address by its /64 prefix, since one subscriber usually gets a whole /64.
fn ip_subject(ip: IpAddr) -> String {
    ip_network(ip, 64)
}

/// The IPv4 address `ip`, or the network of the first `bits` (at most 64) of an IPv6 address.
pub(crate) fn ip_network(ip: IpAddr, bits: u8) -> String {
    match ip.to_canonical() {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => {
            let host_bits = 128 - u32::from(bits.min(128));
            let network = address.to_bits() & u128::MAX.checked_shl(host_bits).unwrap_or(0);
            let [a, b, c, d, ..] = std::net::Ipv6Addr::from_bits(network).segments();
            format!("{a:x}:{b:x}:{c:x}:{d:x}::/{bits}")
        }
    }
}

/// `gw:{action}:{scope}:{hash}:{window_s}`: the subject is hashed, never stored; the
/// window tells apart two limits of one scope.
fn key(action: Action, scope: Scope, limit: Limit, subject: &str) -> String {
    let digest = Sha256::digest(subject.as_bytes());
    let hex: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!(
        "gw:{}:{}:{hex}:{}",
        action.name(),
        scope.name(),
        limit.window.as_secs()
    )
}

/// How long a counter may take before the request is decided without it.
pub const REDIS_TIMEOUT: Duration = Duration::from_millis(500);

/// How long reads and changes leave the counters alone after a failure.
const COUNTERS_REST: Duration = Duration::from_secs(5);

/// Counters in Redis, shared by every gateway.
#[derive(Clone)]
pub struct RedisCounter {
    connection: ConnectionManager,
    shutdown: CancellationToken,
}

impl RedisCounter {
    /// Counters on `connection`; calls give up when `shutdown` is cancelled.
    pub fn new(connection: ConnectionManager, shutdown: CancellationToken) -> Self {
        Self {
            connection,
            shutdown,
        }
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
                .map_err(|error| format!("{:?}", error.kind()))?,
        };
        if count <= u64::from(limit.max) {
            Ok(Outcome::Allowed)
        } else {
            Ok(Outcome::Limited {
                retry_after_s: u32::try_from(ttl.max(1)).unwrap_or(u32::MAX),
            })
        }
    }
}

/// A connection's frame budget: a token bucket.
///
/// A backlog costs one `Ack` per `Sync` batch (up to 500 entries) when the client acks only
/// the highest seq it holds, as the SDK must (Plan 9): 10,000 waiting entries are 20 acks,
/// far inside the burst, and the next batch comes only after the ack's round trip. A client
/// that acked every `Deliver` of a backlog would spend 500 frames a batch and be closed
/// with 4004.
#[derive(Debug, Clone)]
pub struct FrameBudget {
    tokens: f64,
    updated: Instant,
}

impl FrameBudget {
    /// Frames a connection may send at once.
    pub const BURST: f64 = 100.0;
    /// Frames a second a connection may keep sending.
    pub const PER_SECOND: f64 = 20.0;

    pub fn new() -> Self {
        Self {
            tokens: Self::BURST,
            updated: Instant::now(),
        }
    }

    /// Spends one frame; false when the budget is exhausted.
    pub fn spend(&mut self) -> bool {
        let now = Instant::now();
        let refill = now.duration_since(self.updated).as_secs_f64() * Self::PER_SECOND;
        self.tokens = (self.tokens + refill).min(Self::BURST);
        self.updated = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

impl Default for FrameBudget {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;

    use push_proto::v1::{
        ContactRequest, CreateInvite, FetchHistory, GetPresence, ListContacts, ListConversations,
        PreviewInvite, RecordAgentActions, RedeemInvite, SeeReactions, SetReaction, SyncReactions,
    };

    use super::*;

    /// Counters in this process.
    #[derive(Debug, Default)]
    struct MemoryCounter {
        counts: std::sync::Mutex<HashMap<String, (u32, Instant)>>,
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
                let left = ends.saturating_duration_since(now).as_secs().max(1);
                Ok(Outcome::Limited {
                    retry_after_s: u32::try_from(left).unwrap_or(u32::MAX),
                })
            }
        }
    }

    struct Broken;

    #[async_trait]
    impl Counter for Broken {
        async fn hit(&self, _key: &str, _limit: Limit) -> Result<Outcome, String> {
            Err("connection refused".to_owned())
        }
    }

    pub(crate) fn memory() -> Limits {
        Limits::new(Arc::new(MemoryCounter::default()))
    }

    fn from(ip: u8, user: Uuid) -> Subject {
        Subject {
            ip: Some(IpAddr::from([10, 0, 0, ip])),
            user: Some(user),
            device: None,
        }
    }

    #[test]
    fn every_request_has_a_limit_of_its_kind() {
        let redeem = request::Body::RedeemInvite(RedeemInvite::default());
        let ask = request::Body::ContactRequest(ContactRequest::default());
        let invite = request::Body::CreateInvite(CreateInvite::default());
        let list = request::Body::ListContacts(ListContacts {});
        let presence = request::Body::GetPresence(GetPresence::default());
        assert_eq!(Action::of(&redeem), Action::RedeemInvite);
        let preview = request::Body::PreviewInvite(PreviewInvite::default());
        assert_eq!(Action::of(&preview), Action::RedeemInvite);
        assert_eq!(Action::of(&ask), Action::ContactRequest);
        assert_eq!(Action::of(&invite), Action::CreateInvite);
        assert_eq!(Action::of(&presence), Action::Presence);
        assert_eq!(Action::of(&list), Action::Read);
        let history = request::Body::FetchHistory(FetchHistory::default());
        assert_eq!(Action::of(&history), Action::Read);
        let chats = request::Body::ListConversations(ListConversations::default());
        assert_eq!(Action::of(&chats), Action::Read);
        let changes = [
            request::Body::HideConversation(Default::default()),
            request::Body::UnhideConversation(Default::default()),
            request::Body::ContactBlock(Default::default()),
            request::Body::ContactUnblock(Default::default()),
            request::Body::SetPresenceSharing(Default::default()),
            request::Body::CreateGroup(Default::default()),
            request::Body::AddMembers(Default::default()),
            request::Body::LeaveGroup(Default::default()),
            request::Body::WorkFinished(Default::default()),
        ];
        for change in changes {
            assert_eq!(Action::of(&change), Action::Change, "{change:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn agent_action_batches_are_counted_per_user_by_the_minute() {
        let batch = request::Body::RecordAgentActions(RecordAgentActions::default());
        assert_eq!(Action::of(&batch), Action::AgentActions);
        let limits = memory();
        let agent = Subject {
            ip: None,
            user: Some(Uuid::now_v7()),
            device: None,
        };
        for _ in 0..120 {
            limits.check(Action::AgentActions, agent).await.unwrap();
        }
        assert!(matches!(
            limits.check(Action::AgentActions, agent).await,
            Err(Refused::Limited { .. })
        ));
        let other = Subject {
            user: Some(Uuid::now_v7()),
            ..agent
        };
        limits.check(Action::AgentActions, other).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn reactions_and_their_syncs_are_counted_per_user_apart_from_writes() {
        let set = request::Body::SetReaction(SetReaction::default());
        let sync = request::Body::SyncReactions(SyncReactions::default());
        let limits = memory();
        let user = Subject {
            user: Some(Uuid::now_v7()),
            ..Subject::default()
        };
        let see = request::Body::SeeReactions(SeeReactions::default());
        assert_eq!(Action::of(&see), Action::of(&set));
        for (body, most) in [(set, 120), (sync, 60)] {
            let action = Action::of(&body);
            for _ in 0..most {
                limits.check(action, user).await.unwrap();
            }
            assert!(matches!(
                limits.check(action, user).await,
                Err(Refused::Limited { retry_after_s }) if retry_after_s <= 60
            ));
        }
        limits.check(Action::Write, user).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn presence_reads_are_counted_per_user_by_the_minute() {
        let limits = memory();
        let reader = Subject {
            ip: Some(IpAddr::from([10, 0, 0, 1])),
            user: Some(Uuid::now_v7()),
            device: None,
        };
        for _ in 0..120 {
            limits.check(Action::Presence, reader).await.unwrap();
        }
        assert!(matches!(
            limits.check(Action::Presence, reader).await,
            Err(Refused::Limited { retry_after_s }) if retry_after_s <= 60
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_user_is_limited_across_addresses_and_an_address_across_users() {
        let limits = memory();
        let alice = Uuid::now_v7();
        for attempt in 0..20 {
            limits
                .check(Action::RedeemInvite, from(attempt, alice))
                .await
                .unwrap();
        }
        let refused = limits.check(Action::RedeemInvite, from(99, alice)).await;
        assert!(
            matches!(refused, Err(Refused::Limited { retry_after_s }) if retry_after_s > 3000),
            "{refused:?}"
        );
        // One address, many users: 60 an hour.
        for _ in 0..60 {
            let user = Uuid::now_v7();
            limits
                .check(Action::RedeemInvite, from(200, user))
                .await
                .unwrap();
        }
        assert!(
            limits
                .check(Action::RedeemInvite, from(200, Uuid::now_v7()))
                .await
                .is_err()
        );
        // The window ends.
        tokio::time::advance(Duration::from_secs(3600)).await;
        assert!(
            limits
                .check(Action::RedeemInvite, from(99, alice))
                .await
                .is_ok()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_user_over_their_limit_does_not_use_up_the_shared_address() {
        let limits = memory();
        let noisy = Uuid::now_v7();
        for _ in 0..20 {
            limits
                .check(Action::RedeemInvite, from(7, noisy))
                .await
                .unwrap();
        }
        // Refused by their own limit: these must not count against the address.
        for _ in 0..100 {
            assert!(
                limits
                    .check(Action::RedeemInvite, from(7, noisy))
                    .await
                    .is_err()
            );
        }
        // The address has used 20 of its 60; 40 other users still fit.
        for _ in 0..40 {
            limits
                .check(Action::RedeemInvite, from(7, Uuid::now_v7()))
                .await
                .unwrap();
        }
        assert!(
            limits
                .check(Action::RedeemInvite, from(7, Uuid::now_v7()))
                .await
                .is_err()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn identify_is_counted_per_device() {
        let limits = memory();
        let device = Subject {
            device: Some(Uuid::now_v7()),
            ..Subject::default()
        };
        for _ in 0..30 {
            limits.check(Action::Identify, device).await.unwrap();
        }
        assert!(matches!(
            limits.check(Action::Identify, device).await,
            Err(Refused::Limited { retry_after_s }) if retry_after_s <= 60
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn writes_are_counted_per_user_by_the_minute_and_the_hour() {
        let limits = memory();
        let alice = Uuid::now_v7();
        let writer = Subject {
            user: Some(alice),
            ..Subject::default()
        };
        for _ in 0..120 {
            limits.check(Action::Write, writer).await.unwrap();
        }
        assert!(matches!(
            limits.check(Action::Write, writer).await,
            Err(Refused::Limited { retry_after_s }) if retry_after_s <= 60
        ));
        // Another user is not affected.
        let bob = Subject {
            user: Some(Uuid::now_v7()),
            ..Subject::default()
        };
        limits.check(Action::Write, bob).await.unwrap();
        // 120 a minute for 24 more minutes reach the hour's 3,000; the 25th minute is
        // refused by the hour, not the minute.
        for _ in 0..24 {
            tokio::time::advance(Duration::from_secs(60)).await;
            for _ in 0..120 {
                limits.check(Action::Write, writer).await.unwrap();
            }
        }
        tokio::time::advance(Duration::from_secs(60)).await;
        assert!(matches!(
            limits.check(Action::Write, writer).await,
            Err(Refused::Limited { retry_after_s }) if retry_after_s > 60
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn call_invites_are_counted_per_user_by_the_configured_hour() {
        let limits = memory().with_call_attempts(3);
        let caller = Subject {
            user: Some(Uuid::now_v7()),
            ..Subject::default()
        };
        for _ in 0..3 {
            limits.check(Action::CallInvite, caller).await.unwrap();
        }
        assert!(matches!(
            limits.check(Action::CallInvite, caller).await,
            Err(Refused::Limited { retry_after_s }) if retry_after_s > 3000
        ));
        let other = Subject {
            user: Some(Uuid::now_v7()),
            ..Subject::default()
        };
        limits.check(Action::CallInvite, other).await.unwrap();
        tokio::time::advance(Duration::from_secs(3600)).await;
        limits.check(Action::CallInvite, caller).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn call_invites_default_to_30_an_hour() {
        let limits = memory();
        let caller = Subject {
            user: Some(Uuid::now_v7()),
            ..Subject::default()
        };
        for _ in 0..30 {
            limits.check(Action::CallInvite, caller).await.unwrap();
        }
        assert!(limits.check(Action::CallInvite, caller).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn reads_and_changes_are_counted_per_user_by_the_configured_minute() {
        let limits = memory().with_requests(5, 2);
        let list = request::Body::ListContacts(ListContacts {});
        let hide = request::Body::HideConversation(Default::default());
        let alice = Uuid::now_v7();
        for (body, most) in [(list, 5), (hide, 2)] {
            // Two addresses, as of two devices, share the limit of the person.
            for count in 0..most {
                let who = from(count, alice);
                limits.check_request(&body, who).await.unwrap();
            }
            assert!(matches!(
                limits.check_request(&body, from(9, alice)).await,
                Err(Refused::Limited { retry_after_s }) if retry_after_s <= 60
            ));
            let agent = from(9, Uuid::now_v7());
            limits.check_request(&body, agent).await.unwrap();
        }
        tokio::time::advance(Duration::from_secs(60)).await;
        let list = request::Body::ListContacts(ListContacts {});
        limits.check_request(&list, from(1, alice)).await.unwrap();
    }

    #[tokio::test]
    async fn reads_and_changes_go_on_without_counters_and_guesses_do_not() {
        let limits = Limits::new(Arc::new(Broken));
        let who = from(1, Uuid::now_v7());
        let list = request::Body::ListContacts(ListContacts {});
        let hide = request::Body::HideConversation(Default::default());
        for body in [list, hide] {
            assert_eq!(limits.check_request(&body, who).await, Ok(()));
        }
        let guess = request::Body::RedeemInvite(RedeemInvite::default());
        let refused = limits.check_request(&guess, who).await;
        assert_eq!(refused, Err(Refused::Unavailable));
    }

    /// Counters that give up after their time limit, as Redis does when it hangs.
    #[derive(Default)]
    struct Hanging {
        asked: std::sync::atomic::AtomicU32,
    }

    #[async_trait]
    impl Counter for Hanging {
        async fn hit(&self, _key: &str, _limit: Limit) -> Result<Outcome, String> {
            self.asked
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tokio::time::sleep(REDIS_TIMEOUT).await;
            Err("no answer".to_owned())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn counters_that_hang_hold_up_one_read_and_not_the_next_ones() {
        let counter = Arc::new(Hanging::default());
        let limits = Limits::new(counter.clone());
        let asked = || counter.asked.load(std::sync::atomic::Ordering::Relaxed);
        let who = from(1, Uuid::now_v7());
        let list = request::Body::ListContacts(ListContacts {});
        let hide = request::Body::HideConversation(Default::default());
        let began = Instant::now();
        for _ in 0..200 {
            limits.check_request(&list, who).await.unwrap();
        }
        limits.clone().check_request(&hide, who).await.unwrap();
        assert!(began.elapsed() < Duration::from_secs(1));
        assert_eq!(asked(), 1);
        // A guess is never let through without its count.
        let guess = request::Body::RedeemInvite(RedeemInvite::default());
        assert!(limits.check_request(&guess, who).await.is_err());
        assert_eq!(asked(), 2);

        tokio::time::advance(Duration::from_secs(10)).await;
        limits.check_request(&list, who).await.unwrap();
        assert_eq!(asked(), 3, "asked again after a while");
    }

    #[tokio::test]
    async fn a_failing_counter_is_unavailable() {
        let limits = Limits::new(Arc::new(Broken));
        assert_eq!(
            limits
                .check(Action::ContactRequest, from(1, Uuid::now_v7()))
                .await,
            Err(Refused::Unavailable)
        );
    }

    #[test]
    fn keys_hash_the_subject() {
        let user = Uuid::now_v7().to_string();
        let key = key(Action::ContactRequest, Scope::User, per(30, HOUR), &user);
        assert!(key.starts_with("gw:contact:user:"), "{key}");
        assert!(key.ends_with(":3600"), "{key}");
        assert!(!key.contains(&user), "{key}");
        assert_eq!(
            ip_subject("::ffff:10.0.0.1".parse().unwrap()),
            ip_subject("10.0.0.1".parse().unwrap())
        );
        assert_eq!(
            ip_subject("2001:db8:1:2:3:4:5:6".parse().unwrap()),
            "2001:db8:1:2::/64"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_frame_budget_allows_bursts_and_a_steady_rate() {
        let mut budget = FrameBudget::new();
        for _ in 0..100 {
            assert!(budget.spend());
        }
        assert!(!budget.spend(), "the burst is used up");
        tokio::time::advance(Duration::from_millis(500)).await;
        for _ in 0..10 {
            assert!(budget.spend(), "20 a second come back");
        }
        assert!(!budget.spend());
    }
}
