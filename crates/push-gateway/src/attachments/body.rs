//! The body of an upload on its way to message-svc: streamed in parts as it arrives, counted
//! against a limit, with the call it feeds run beside it.

use std::future::Future;

use axum::body::Body;
use axum::http::StatusCode;
use axum::response::Response;
use push_proto::internal::v1::{UploadPart, upload_part};
use tokio::sync::mpsc;
use tokio_stream::StreamExt as _;

use super::{refusal, too_large};

/// The bytes of one chunk sent to message-svc.
const CHUNK: usize = 64 * 1024;

/// Why streaming the request body stopped.
pub(super) enum Pumped {
    /// The body is over the limit.
    TooLarge,
    /// The client's body failed (it went away, or sent a broken encoding).
    Broken,
}

/// Runs `call` while `pump` feeds it the body: the call's answer, or the response that
/// refuses the body. Dropping the call on a refused body cancels it: message-svc stores
/// nothing.
pub(super) async fn driven<R>(
    call: impl Future<Output = Result<R, tonic::Status>>,
    pump: impl Future<Output = Result<(), Pumped>>,
) -> Result<Result<R, tonic::Status>, Box<Response>> {
    tokio::pin!(call, pump);
    let mut pumping = true;
    loop {
        tokio::select! {
            answer = &mut call => return Ok(answer),
            pumped = &mut pump, if pumping => match pumped {
                Ok(()) => pumping = false,
                Err(Pumped::TooLarge) => return Err(Box::new(too_large())),
                Err(Pumped::Broken) => {
                    let broken = "the request body broke off";
                    return Err(Box::new(refusal(StatusCode::BAD_REQUEST, "bad_request", broken)));
                }
            },
        }
    }
}

/// Streams the request body into `parts` in chunks of at most [`CHUNK`], each made a part by
/// `wrap`, counting bytes; stops past `max_bytes`. Ends the stream (drops `parts`) when the
/// body ends.
pub(super) async fn pump<T>(
    body: Body,
    parts: mpsc::Sender<T>,
    max_bytes: u64,
    wrap: fn(Vec<u8>) -> T,
) -> Result<(), Pumped> {
    let mut stream = body.into_data_stream();
    let mut received: u64 = 0;
    while let Some(data) = stream.next().await {
        let data = data.map_err(|_| Pumped::Broken)?;
        received += data.len() as u64;
        if received > max_bytes {
            return Err(Pumped::TooLarge);
        }
        for chunk in data.chunks(CHUNK) {
            // message-svc already answered (a refusal): the call's answer says why.
            if parts.send(wrap(chunk.to_vec())).await.is_err() {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// A chunk of the body of an image or a file upload.
pub(super) fn upload_chunk(chunk: Vec<u8>) -> UploadPart {
    UploadPart {
        part: Some(upload_part::Part::Chunk(chunk)),
    }
}
