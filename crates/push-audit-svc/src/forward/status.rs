//! How an HTTP answer decides what happens to a batch.

use reqwest::StatusCode;

use super::queue::Delivery;

/// A success sends the batch. A timeout, a rate limit, a server error, or an answer that is
/// neither success nor failure, such as an unfollowed redirect, tries again. Any other
/// client error refuses the batch for good.
pub fn classify(status: StatusCode) -> Delivery {
    if status.is_success() {
        Delivery::Sent
    } else if status == StatusCode::REQUEST_TIMEOUT || status == StatusCode::TOO_MANY_REQUESTS {
        Delivery::Retry
    } else if status.is_client_error() {
        Delivery::Rejected
    } else {
        Delivery::Retry
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_refusal_that_will_not_change_drops_a_batch() {
        let answers = [
            (200, Delivery::Sent),
            (204, Delivery::Sent),
            (302, Delivery::Retry),
            (400, Delivery::Rejected),
            (401, Delivery::Rejected),
            (408, Delivery::Retry),
            (429, Delivery::Retry),
            (500, Delivery::Retry),
            (503, Delivery::Retry),
        ];
        for (code, expected) in answers {
            let status = StatusCode::from_u16(code).unwrap();
            assert_eq!(classify(status), expected, "{code}");
        }
    }
}
