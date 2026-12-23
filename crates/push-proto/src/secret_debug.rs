//! `Debug` for the messages that hold secrets: it names the message and the device only.

use std::fmt;

use crate::internal::v1::{PutPushSubscriptionReply, PutPushSubscriptionRequest};

impl fmt::Debug for PutPushSubscriptionRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PutPushSubscriptionRequest")
            .field("device", &self.device)
            .field("switches", &self.switches)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for PutPushSubscriptionReply {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PutPushSubscriptionReply")
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_secrets_of_a_subscription_are_not_shown() {
        let request = PutPushSubscriptionRequest {
            endpoint: "https://push.example/secret".to_owned(),
            p256dh: vec![211; 65],
            auth: vec![212; 16],
            ..Default::default()
        };
        let reply = PutPushSubscriptionReply {
            who_key: vec![213; 32],
        };

        let shown = format!("{request:?} {reply:?}");

        assert!(shown.contains("PutPushSubscriptionRequest"), "{shown}");
        for secret in ["push.example", "211", "212", "213"] {
            assert!(!shown.contains(secret), "{shown}");
        }
    }
}
