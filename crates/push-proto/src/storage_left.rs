//! The bytes that still fit a full storage quota, which a refused upload tells the gateway
//! beside the client error. It is a second detail of the same gRPC status, so the client
//! error stays as it is.

use prost::Message;
use tonic::Status;

use crate::codec::{Any, RpcStatus};
use crate::internal::v1::StorageLeft;

const STORAGE_LEFT_TYPE_URL: &str = "type.googleapis.com/push.internal.v1.StorageLeft";

/// `status` with the bytes that still fit added to its details.
pub fn with_remaining_bytes(status: Status, remaining: u64) -> Status {
    let mut rich = RpcStatus::decode(status.details()).unwrap_or_default();
    rich.details.push(Any {
        type_url: STORAGE_LEFT_TYPE_URL.to_owned(),
        value: StorageLeft {
            remaining_bytes: remaining,
        }
        .encode_to_vec(),
    });
    Status::with_details(status.code(), status.message(), rich.encode_to_vec().into())
}

/// The bytes that still fit, when `status` says.
pub fn remaining_bytes(status: &Status) -> Option<u64> {
    let rich = RpcStatus::decode(status.details()).ok()?;
    let detail = rich
        .details
        .into_iter()
        .find(|detail| detail.type_url == STORAGE_LEFT_TYPE_URL)?;
    let left = StorageLeft::decode(detail.value.as_slice()).ok()?;
    Some(left.remaining_bytes)
}

#[cfg(test)]
mod tests {
    use tonic::Code;

    use super::*;
    use crate::v1::{Error, ErrorCode};
    use crate::{error_from_status, error_status};

    fn refusal() -> Status {
        let error = Error {
            code: ErrorCode::Rejected.into(),
            message: "full".to_owned(),
            ..Error::default()
        };
        error_status(Code::ResourceExhausted, error)
    }

    #[test]
    fn the_remaining_bytes_ride_beside_the_client_error() {
        let status = with_remaining_bytes(refusal(), 0);
        assert_eq!(remaining_bytes(&status), Some(0));
        assert_eq!(
            remaining_bytes(&with_remaining_bytes(refusal(), 41)),
            Some(41)
        );
        assert_eq!(status.code(), Code::ResourceExhausted);
        let error = error_from_status(&status);
        assert_eq!(
            (error.code(), error.message.as_str()),
            (ErrorCode::Rejected, "full")
        );
    }

    #[test]
    fn a_status_without_them_says_none() {
        assert_eq!(remaining_bytes(&refusal()), None);
        assert_eq!(remaining_bytes(&Status::internal("x")), None);
        let bare = with_remaining_bytes(Status::internal("x"), 5);
        assert_eq!(remaining_bytes(&bare), Some(5));
    }
}
