//! The HTTP answer to a download that message-svc refused.

use axum::http::StatusCode;
use axum::response::Response;
use push_proto::error_from_status;
use push_proto::v1::{Error, ErrorCode};
use tonic::Code;

use super::download_access::switched_off;
use super::{forbidden, not_found, refusal, retry_later, snake, unavailable};

/// The answer for `status`: a link that does not hold is 403, an unknown attachment 404, a
/// file whose scan is not done 409 `scan_pending` (a later try may find it cleared), and
/// blocked content (quarantined, or on the blocklist) 403 `blocked_content`. The device of an
/// access token is refused as for an upload. A form that is off only at message-svc is refused
/// as one that is off here.
pub(super) fn download_refused(status: &tonic::Status) -> Response {
    let error = error_from_status(status);
    match status.code() {
        Code::PermissionDenied => permission_denied(&error),
        Code::Unauthenticated => refusal(
            StatusCode::UNAUTHORIZED,
            &snake(error.code()),
            &error.message,
        ),
        Code::Unavailable if error.code() == ErrorCode::DeviceNotReady => retry_later(
            StatusCode::SERVICE_UNAVAILABLE,
            "device_not_ready",
            "the device is not ready yet; retry shortly",
            1,
        ),
        Code::NotFound => not_found(),
        Code::FailedPrecondition => precondition_failed(status),
        other => {
            tracing::warn!(code = ?other, "a download failed");
            unavailable()
        }
    }
}

fn permission_denied(error: &Error) -> Response {
    match error.code() {
        ErrorCode::UnknownDevice => {
            refusal(StatusCode::FORBIDDEN, &snake(error.code()), &error.message)
        }
        ErrorCode::DownloadMethodOff => switched_off(),
        _ => forbidden(),
    }
}

fn precondition_failed(status: &tonic::Status) -> Response {
    let error = error_from_status(status);
    match error.code() {
        ErrorCode::AttachmentBlocked => refusal(
            StatusCode::FORBIDDEN,
            "blocked_content",
            "this content is blocked",
        ),
        ErrorCode::ScanPending => refusal(
            StatusCode::CONFLICT,
            "scan_pending",
            "the file is being scanned; try again shortly",
        ),
        _ => unavailable(),
    }
}

#[cfg(test)]
mod tests {
    use push_proto::error_status;

    use super::*;

    fn refused(code: Code, error: ErrorCode, message: &str) -> StatusCode {
        let error = Error {
            code: error.into(),
            message: message.to_owned(),
            ..Error::default()
        };
        download_refused(&error_status(code, error)).status()
    }

    #[test]
    fn each_refusal_has_its_own_status() {
        let table = [
            (Code::PermissionDenied, ErrorCode::Rejected, "", 403),
            (Code::PermissionDenied, ErrorCode::UnknownDevice, "", 403),
            (
                Code::PermissionDenied,
                ErrorCode::DownloadMethodOff,
                "",
                403,
            ),
            (Code::Unauthenticated, ErrorCode::PasswordChanged, "", 401),
            (Code::Unavailable, ErrorCode::DeviceNotReady, "", 503),
            (Code::NotFound, ErrorCode::TargetNotFound, "", 404),
            (
                Code::FailedPrecondition,
                ErrorCode::AttachmentBlocked,
                "an attachment is blocked",
                403,
            ),
            (
                Code::FailedPrecondition,
                ErrorCode::ScanPending,
                "scan pending",
                409,
            ),
            (
                Code::FailedPrecondition,
                ErrorCode::NotAvailable,
                "scan pending",
                503,
            ),
            (
                Code::FailedPrecondition,
                ErrorCode::NotAvailable,
                "attachments are not available",
                503,
            ),
            (Code::Internal, ErrorCode::Unavailable, "", 503),
        ];
        for (code, error, message, expected) in table {
            let status = refused(code, error, message);
            assert_eq!(status.as_u16(), expected, "{code:?} {message}");
        }
    }
}
