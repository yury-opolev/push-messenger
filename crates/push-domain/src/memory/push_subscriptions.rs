//! Push subscriptions of the in-memory store.

use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::{InMemoryStore, State};
use crate::error::{DomainError, DomainResult};
use crate::ids::{DeviceId, UserId};
use crate::push_subscriptions::{
    PushKind, PushSubscription, PushSubscriptionStore, WhoKey, push_subscriptions_expire_before,
    push_subscriptions_reset_until,
};

/// The subscription of each device and when it was last renewed.
pub(super) type Subscriptions = BTreeMap<DeviceId, (PushSubscription, DateTime<Utc>)>;

impl State {
    /// See [`Tx::revoke_device`](crate::Tx::revoke_device).
    pub(super) fn revoke_device(&mut self, device: DeviceId) {
        if let Some(row) = self.devices.get_mut(&device) {
            row.revoked = true;
        }
        self.subscriptions.remove(&device);
    }

    /// Records `user` deleted at `at`; whether they were not deleted before.
    pub(super) fn delete_user(&mut self, user: UserId, at: DateTime<Utc>) -> bool {
        self.subscriptions.retain(|_, (one, _)| one.user != user);
        let first = !self.deleted_users.contains_key(&user);
        self.deleted_users.entry(user).or_insert(at);
        first
    }

    /// See [`Tx::record_password_reset`](crate::Tx::record_password_reset).
    pub(super) fn reset_password(&mut self, user: UserId, at: DateTime<Utc>) -> DateTime<Utc> {
        let latest = self.password_resets.entry(user).or_insert(at);
        *latest = (*latest).max(at);
        let latest = *latest;
        let end = push_subscriptions_reset_until(latest);
        self.subscriptions
            .retain(|_, (one, renewed_at)| one.user != user || *renewed_at > end);
        latest
    }

    fn was_reset_after(&self, user: UserId, time: DateTime<Utc>) -> bool {
        self.password_resets
            .get(&user)
            .is_some_and(|reset| time <= push_subscriptions_reset_until(*reset))
    }

    fn live_subscriptions(
        &self,
        user: UserId,
        now: DateTime<Utc>,
    ) -> impl Iterator<Item = &PushSubscription> {
        self.subscriptions
            .values()
            .filter(move |(one, renewed_at)| {
                one.user == user && *renewed_at > push_subscriptions_expire_before(now)
            })
            .map(|(one, _)| one)
    }

    fn put_subscription(&mut self, mut new: PushSubscription, now: DateTime<Utc>) -> WhoKey {
        if let Some((old, _)) = self.subscriptions.get(&new.device) {
            new.kinds.sessions = new.kinds.sessions.renewed_from(old.kinds.sessions);
            if old.target == new.target {
                new.who_key = old.who_key;
            }
        }
        let key = new.who_key;
        self.subscriptions
            .retain(|_, (old, _)| old.target.endpoint != new.target.endpoint);
        self.subscriptions.insert(new.device, (new, now));
        key
    }
}

#[async_trait]
impl PushSubscriptionStore for InMemoryStore {
    async fn put_push_subscription(
        &self,
        subscription: PushSubscription,
        now: DateTime<Utc>,
    ) -> DomainResult<WhoKey> {
        let mut state = self.state.lock().await;
        let user = subscription.user;
        let Some(row) = state.devices.get(&subscription.device) else {
            return Err(DomainError::DeviceNotKnownYet);
        };
        if row.user != user || row.revoked || state.deleted_users.contains_key(&user) {
            return Err(DomainError::UnknownDevice);
        }
        if state.was_reset_after(user, now) {
            return Err(DomainError::DeviceNotKnownYet);
        }
        Ok(state.put_subscription(subscription, now))
    }

    async fn push_subscription(
        &self,
        device: DeviceId,
        user: UserId,
        now: DateTime<Utc>,
    ) -> DomainResult<Option<PushSubscription>> {
        let state = self.state.lock().await;
        let mut live = state.live_subscriptions(user, now);
        Ok(live.find(|one| one.device == device).cloned())
    }

    async fn delete_push_subscription(&self, device: DeviceId, user: UserId) -> DomainResult<()> {
        let mut state = self.state.lock().await;
        state
            .subscriptions
            .retain(|_, (one, _)| (one.device, one.user) != (device, user));
        Ok(())
    }

    async fn delete_push_endpoint(&self, device: DeviceId, endpoint: &str) -> DomainResult<()> {
        let mut state = self.state.lock().await;
        state
            .subscriptions
            .retain(|_, (one, _)| one.device != device || one.target.endpoint != endpoint);
        Ok(())
    }

    async fn push_subscriptions_for(
        &self,
        user: UserId,
        kind: PushKind,
        now: DateTime<Utc>,
    ) -> DomainResult<Vec<PushSubscription>> {
        let state = self.state.lock().await;
        let live = state.live_subscriptions(user, now);
        Ok(live
            .filter(|one| one.kinds.include(kind))
            .cloned()
            .collect())
    }

    async fn purge_push_subscriptions(&self, now: DateTime<Utc>) -> DomainResult<u64> {
        let mut state = self.state.lock().await;
        let before = state.subscriptions.len();
        let limit = push_subscriptions_expire_before(now);
        state
            .subscriptions
            .retain(|_, (_, renewed_at)| *renewed_at > limit);
        Ok((before - state.subscriptions.len()) as u64)
    }
}
