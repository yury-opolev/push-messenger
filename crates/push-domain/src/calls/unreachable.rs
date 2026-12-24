//! A call that rings although no device of the callee is connected.

use super::machine::{CallRecord, CallState, EndReason, Outcome, end};

/// Ends `record` as `Unreachable` at `now_ms`, for a call whose last way to reach the callee has
/// failed. `None` when the call was answered or a device rings: then it goes on.
pub fn unreachable(record: &CallRecord, now_ms: i64) -> Option<Outcome> {
    let is_waiting = record.state == CallState::Ringing && record.ringing_devices.is_empty();
    is_waiting.then(|| end(record, EndReason::Unreachable, now_ms))
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::super::machine::{Delivery, Timing, start};
    use super::*;
    use crate::ids::{DeviceId, UserId};

    fn ringing(devices: Vec<DeviceId>) -> CallRecord {
        let (caller, callee) = (UserId::new(), UserId::new());
        let offer = "v=0".to_owned();
        let timing = Timing::default();
        let call = Uuid::now_v7();
        start(
            call,
            caller,
            DeviceId::new(),
            callee,
            offer,
            devices,
            0,
            &timing,
        )
        .0
    }

    #[test]
    fn a_call_without_a_device_ends_and_only_the_caller_is_told() {
        let record = ringing(Vec::new());

        let outcome = unreachable(&record, 700).unwrap();

        assert_eq!(outcome.record, None);
        assert_eq!(outcome.ended, Some(EndReason::Unreachable));
        assert!(outcome.changed);
        assert_eq!(
            outcome.deliveries,
            [Delivery::Ended {
                user: record.caller,
                to: vec![record.caller_device],
                reason: EndReason::Unreachable,
                duration_s: None,
            }]
        );
    }

    #[test]
    fn a_call_that_rings_a_device_or_was_answered_goes_on() {
        let device = DeviceId::new();
        let rings = ringing(vec![device]);
        let answered = CallRecord {
            state: CallState::Active,
            callee_device: Some(device),
            ..ringing(Vec::new())
        };

        assert_eq!(unreachable(&rings, 700), None);
        assert_eq!(unreachable(&answered, 700), None);
    }
}
