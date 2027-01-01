//! How long the gateway waits for message-svc on behalf of an upload.

use std::time::Duration;

/// How long a call may take that waits for no body, and the least time of one that does.
const CALL_TIME: Duration = Duration::from_secs(300);
/// The most time of one body. It stays within the hour for which message-svc keeps the place
/// of its bytes in the store.
pub(crate) const MAX_BODY_TIME: Duration = Duration::from_secs(55 * 60);

/// `message` for a call to message-svc that takes at most `time`.
pub(super) fn within<T>(message: T, time: Duration) -> tonic::Request<T> {
    let mut request = tonic::Request::new(message);
    request.set_timeout(time);
    request
}

/// `message` for a call that waits for no body.
pub(super) fn call<T>(message: T) -> tonic::Request<T> {
    within(message, CALL_TIME)
}

/// The time for a body of `bytes` at the least speed that message-svc takes.
pub(super) fn body_time(bytes: u64, min_bytes_per_second: u64) -> Duration {
    let needed = Duration::from_secs(bytes / min_bytes_per_second.max(1));
    needed.clamp(CALL_TIME, MAX_BODY_TIME)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn the_largest_default_file_has_time_at_the_least_speed() {
        let time = body_time(25 * MIB, 8 * 1024);
        assert!(time >= Duration::from_secs(3200), "{time:?}");
        assert!(time <= MAX_BODY_TIME);
    }

    #[test]
    fn a_small_body_keeps_the_time_of_a_call_and_a_huge_one_ends_within_the_hour() {
        assert_eq!(body_time(10, 8 * 1024), CALL_TIME);
        assert_eq!(body_time(250 * MIB, 1024), MAX_BODY_TIME);
        assert_eq!(body_time(u64::MAX, 1), MAX_BODY_TIME);
    }
}
