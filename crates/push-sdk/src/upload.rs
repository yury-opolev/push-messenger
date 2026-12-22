//! The outbox's uploads: before a message with attachments is sent, each of its images and
//! files is uploaded and the upload recorded, so a restart never uploads one twice and the
//! message is sent with the same `client_msg_id` on every attempt.

use std::future::Future;
use std::sync::Arc;

use push_domain::ClientMsgId;

use crate::SdkError;
use crate::attachments::{AttachmentApi, Failure, Uploaded};
use crate::credentials::Credentials;
use crate::engine::Shared;
use crate::file_upload::upload_file_row;
use crate::store::outbox::PendingImage;

/// How uploading a message's attachments went.
#[derive(Debug)]
pub(crate) enum UploadOutcome {
    /// Every attachment has an upload (or the message is gone).
    Done,
    /// Try again later: after `retry_after_s` when the server said so.
    Retry { retry_after_s: Option<u32> },
    /// The server refused an attachment for good: the message cannot be sent.
    Failed(SdkError),
}

pub(crate) const RETRY: UploadOutcome = UploadOutcome::Retry {
    retry_after_s: None,
};

/// The server refused the upload for good: the message cannot be sent.
pub(crate) fn permanent(failure: &Failure) -> bool {
    matches!(failure.status(), Some(400 | 413 | 415 | 422))
}

/// What to do about an upload the server refused.
fn outcome_of(failure: Failure) -> UploadOutcome {
    if permanent(&failure) {
        return UploadOutcome::Failed(failure.into_error());
    }
    match failure.status() {
        Some(404) => UploadOutcome::Failed(SdkError::Server {
            code: "not_available".to_owned(),
            message: "the server does not take attachments".to_owned(),
            retryable: false,
            retry_after_s: None,
            action_id: None,
        }),
        Some(408 | 429 | 503) => UploadOutcome::Retry {
            retry_after_s: failure.retry_after_s(),
        },
        // A network error, a token refused again (the connection finds out why), a
        // device not ready, or the server's own trouble.
        _ => RETRY,
    }
}

/// Runs `call` with a fresh access token; a token refused as expired is refreshed once.
pub(crate) async fn authorized<T, Fut>(
    credentials: &Credentials,
    mut call: impl FnMut(String) -> Fut,
) -> Result<T, Failure>
where
    Fut: Future<Output = Result<T, Failure>>,
{
    let mut refreshed = false;
    loop {
        // Signed out meanwhile: the connection ends and reports it.
        let session = credentials
            .fresh()
            .await
            .map_err(|_| Failure::local("signed out meanwhile".to_owned()))?;
        match call(session.access_token.clone()).await {
            Err(failure) if failure.token_expired() && !refreshed => {
                refreshed = true;
                let _ = credentials.refresh(&session.access_token).await;
            }
            done => return done,
        }
    }
}

/// What to do about a failed upload, after noting it.
pub(crate) fn failed(failure: Failure) -> UploadOutcome {
    tracing::info!(status = ?failure.status(), code = failure.code(), "upload failed");
    outcome_of(failure)
}

/// [`authorized`], with the failure turned into what the outbox does about it.
pub(crate) async fn with_token<T, Fut>(
    credentials: &Credentials,
    call: impl FnMut(String) -> Fut,
) -> Result<T, UploadOutcome>
where
    Fut: Future<Output = Result<T, Failure>>,
{
    authorized(credentials, call).await.map_err(failed)
}
/// The store failed under an upload: it goes again later.
pub(crate) fn store_failed(error: &SdkError, step: &str) -> UploadOutcome {
    tracing::warn!(
        code = error.code(),
        step,
        "the outbox could not be read or written"
    );
    RETRY
}

/// Uploads the attachments of outbox entry `id` that have no upload yet, recording each
/// one as it finishes.
pub(crate) async fn upload_pending(
    shared: Arc<Shared>,
    credentials: Arc<Credentials>,
    api: AttachmentApi,
    id: ClientMsgId,
) -> UploadOutcome {
    let pending = shared.store().outbox_images(id);
    let pending = match pending {
        Ok(pending) => pending,
        Err(error) => return store_failed(&error, "read"),
    };
    for row in pending.into_iter().filter(|row| row.upload.is_none()) {
        let uploaded = match upload_row(&shared, &credentials, &api, id, &row).await {
            Ok(Some(uploaded)) => uploaded,
            // Taken back meanwhile.
            Ok(None) => return UploadOutcome::Done,
            Err(outcome) => return outcome,
        };
        let recorded = shared
            .store()
            .set_upload(id, row.ordinal, uploaded.id, uploaded.expires_at);
        if let Err(error) = recorded {
            return store_failed(&error, "record");
        }
    }
    UploadOutcome::Done
}

async fn upload_row(
    shared: &Shared,
    credentials: &Credentials,
    api: &AttachmentApi,
    id: ClientMsgId,
    row: &PendingImage,
) -> Result<Option<Uploaded>, UploadOutcome> {
    if row.file {
        return upload_file_row(shared, credentials, api, (id, row.ordinal)).await;
    }
    let held = shared.store().outbox_image_bytes(id, row.ordinal);
    let (media_type, bytes) = match held {
        Ok(Some(held)) => held,
        Ok(None) => return Ok(None),
        Err(error) => return Err(store_failed(&error, "image")),
    };
    let call = |token: String| {
        let (media_type, bytes) = (media_type.clone(), bytes.clone());
        async move { api.upload(&token, &media_type, bytes).await }
    };
    with_token(credentials, call).await.map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_decides_between_failing_the_message_and_trying_again() {
        let failed = |failure| matches!(outcome_of(failure), UploadOutcome::Failed(_));
        assert!(failed(Failure::unreadable("changed")));
        assert!(failed(Failure::with_status(413, "quota_exceeded", None)));
        let UploadOutcome::Failed(error) = outcome_of(Failure::with_status(404, "x", None)) else {
            panic!("a server without attachments fails the message");
        };
        assert_eq!(error.code(), "not_available");
        let UploadOutcome::Retry { retry_after_s } =
            outcome_of(Failure::with_status(429, "rate_limited", Some(7)))
        else {
            panic!("rate limits wait");
        };
        assert_eq!(retry_after_s, Some(7));
        for retried in [
            Failure::local("down".to_owned()),
            Failure::with_status(502, "x", None),
        ] {
            assert!(matches!(
                outcome_of(retried),
                UploadOutcome::Retry {
                    retry_after_s: None
                }
            ));
        }
        assert!(matches!(
            store_failed(&SdkError::Closed, "read"),
            UploadOutcome::Retry { .. }
        ));
    }
}
