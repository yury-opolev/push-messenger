//! The devices of a person that a message can be sent to.

use push_domain::{DeviceId, PushSubscription, WhoKey};

use crate::web_push::encrypt::{SubscriberKeys, seal};
use crate::web_push::endpoint::{Endpoint, Services};

/// A subscription that a message can be sent with.
pub(super) struct Target {
    pub(super) device: DeviceId,
    pub(super) endpoint: Endpoint,
    pub(super) keys: SubscriberKeys,
    pub(super) who_key: WhoKey,
    /// Whether the device wants to hear of missed calls.
    pub(super) wants_missed: bool,
}

impl Target {
    /// `None` when the push service is switched off, or when the stored keys do not work.
    pub(super) fn new(subscription: &PushSubscription, services: &Services) -> Option<Self> {
        let stored = &subscription.target;
        let keys = SubscriberKeys::new(&stored.p256dh, &stored.auth).ok()?;
        // Only using the key shows whether it is a point on the curve.
        seal(&[], &keys).ok()?;
        Some(Self {
            device: subscription.device,
            endpoint: Endpoint::parse(&stored.endpoint, services).ok()?,
            keys,
            who_key: subscription.who_key,
            wants_missed: subscription.kinds.missed_calls,
        })
    }
}
