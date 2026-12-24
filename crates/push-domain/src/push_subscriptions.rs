//! Web push subscriptions: where a device can be reached while its app is closed. One for each
//! device, at most.
//!
//! The address and the keys are secrets of the device: whoever holds them can write to it. No
//! `Debug` output shows them.

use std::fmt;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};

use crate::error::DomainResult;
use crate::ids::{DeviceId, UserId};

/// A subscription that its device did not renew for this long is ignored, and then deleted. The
/// app renews it at each start.
pub const PUSH_SUBSCRIPTION_LIFETIME: TimeDelta = TimeDelta::days(30);

/// How long after a password reset a subscription can still come from before it. The time of a
/// reset is cut to whole seconds. A request that auth-svc allowed just before can take some
/// seconds to arrive, more when auth-svc waits for its database, for Redis or for message-svc.
/// The rest is for clocks that differ a little.
pub const PASSWORD_RESET_MARGIN: TimeDelta = TimeDelta::seconds(30);

/// The key of the caller hashes in a device's notifications. Only the server and that device
/// know it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WhoKey(pub [u8; 32]);

impl fmt::Debug for WhoKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("WhoKey(redacted)")
    }
}

/// What a device wants to be told about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushKind {
    Call,
    MissedCall,
    Message,
}

/// The switches of a subscription, one for each [`PushKind`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PushKinds {
    pub calls: bool,
    pub missed_calls: bool,
    pub messages: bool,
}

impl PushKinds {
    pub fn include(self, kind: PushKind) -> bool {
        match kind {
            PushKind::Call => self.calls,
            PushKind::MissedCall => self.missed_calls,
            PushKind::Message => self.messages,
        }
    }
}

/// What a browser gives when it subscribes. The caller has checked all of it.
#[derive(Clone, PartialEq, Eq)]
pub struct PushTarget {
    /// The address at the push service, in its normal form: one browser has one spelling.
    pub endpoint: String,
    /// The browser's public key.
    pub p256dh: Vec<u8>,
    /// The browser's authentication secret.
    pub auth: Vec<u8>,
}

impl fmt::Debug for PushTarget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PushTarget(redacted)")
    }
}

/// The subscription of one device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushSubscription {
    pub device: DeviceId,
    pub user: UserId,
    pub target: PushTarget,
    pub who_key: WhoKey,
    pub kinds: PushKinds,
}

/// The time of the last renewal from which on a subscription still counts at `now`: it must be
/// later than this.
pub fn push_subscriptions_expire_before(now: DateTime<Utc>) -> DateTime<Utc> {
    now - PUSH_SUBSCRIPTION_LIFETIME
}

/// The end of what a password reset at `reset_at` takes away: subscriptions renewed up to this
/// time go, and none with such a time is stored any more.
pub fn push_subscriptions_reset_until(reset_at: DateTime<Utc>) -> DateTime<Utc> {
    reset_at + PASSWORD_RESET_MARGIN
}

/// Push subscriptions. Every [`Store`](crate::Store) is one.
///
/// [`Tx::revoke_device`](crate::Tx::revoke_device) deletes the subscription of the device, and
/// [`Tx::mark_user_deleted`](crate::Tx::mark_user_deleted) those of the user.
/// [`Tx::record_password_reset`](crate::Tx::record_password_reset) deletes those of the user from
/// before the reset. No read returns the subscription of a revoked device or one that has
/// expired.
#[async_trait]
pub trait PushSubscriptionStore: Send + Sync {
    /// Stores or renews the subscription of its device and returns the key that now counts: the
    /// stored one while the target stays the same, else the given one. Another device that has
    /// the same endpoint loses it: one browser reaches one person.
    ///
    /// The new device needs no proof that it has the browser's keys. Whoever knows an endpoint,
    /// which is a long secret, can so silence that browser until its app starts again. They
    /// cannot read its notifications. To refuse a known endpoint with other keys would be worse:
    /// a stranger who came first could then keep the real browser out.
    ///
    /// `DeviceNotKnownYet` for a device never heard of, and for a `now` no later than
    /// [`push_subscriptions_reset_until`] the user's last password reset: the request may have
    /// been allowed before it, and a later one passes. `UnknownDevice` for one that is revoked
    /// or belongs to another user, and for a deleted user.
    async fn put_push_subscription(
        &self,
        subscription: PushSubscription,
        now: DateTime<Utc>,
    ) -> DomainResult<WhoKey>;
    /// The subscription of `device`, if the device belongs to `user`.
    async fn push_subscription(
        &self,
        device: DeviceId,
        user: UserId,
        now: DateTime<Utc>,
    ) -> DomainResult<Option<PushSubscription>>;
    /// Deletes the subscription of `device`, if the device belongs to `user`. Repeatable.
    async fn delete_push_subscription(&self, device: DeviceId, user: UserId) -> DomainResult<()>;
    /// Deletes the subscription of `device` if it still has this endpoint: a push service said
    /// that the endpoint is gone, and the browser may have a new one since. Repeatable.
    async fn delete_push_endpoint(&self, device: DeviceId, endpoint: &str) -> DomainResult<()>;
    /// The subscriptions of `user` that want `kind`, sorted by device.
    async fn push_subscriptions_for(
        &self,
        user: UserId,
        kind: PushKind,
        now: DateTime<Utc>,
    ) -> DomainResult<Vec<PushSubscription>>;
    /// Deletes the expired subscriptions; how many there were.
    async fn purge_push_subscriptions(&self, now: DateTime<Utc>) -> DomainResult<u64>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_shows_no_address_and_no_key() {
        let subscription = PushSubscription {
            // Fixed: a random id can hold the digits of a secret.
            device: DeviceId(uuid::Uuid::nil()),
            user: UserId(uuid::Uuid::nil()),
            target: PushTarget {
                endpoint: "https://push.example/secret".to_owned(),
                p256dh: vec![211; 65],
                auth: vec![212; 16],
            },
            who_key: WhoKey([213; 32]),
            kinds: PushKinds::default(),
        };

        let shown = format!("{subscription:?}");

        for secret in ["push.example", "211", "212", "213"] {
            assert!(!shown.contains(secret), "{shown}");
        }
    }
}
