//! Resumable uploads over HTTP (docs/attachments.md), beside `POST /v1/attachments`:
//!
//! - `POST /v1/attachments/uploads` opens a session. `Upload-Length` is the size of the file,
//!   `Content-Digest` its SHA-256, `Content-Disposition` its name. Answers
//!   `201 {"upload_id", "offset", "chunk_size", "expires_at"}` and a `Location`.
//! - `PUT /v1/attachments/uploads/{id}?offset=N` takes the chunk that starts at `N`; its
//!   `Content-Length` is required and its `Content-Digest`, when sent, is checked. Answers `204`
//!   and the new `Upload-Offset`. A chunk that is not the next one is `409 offset_mismatch`
//!   with the current offset, and nothing is stored.
//! - `HEAD /v1/attachments/uploads/{id}` answers `204` with `Upload-Offset` and `Upload-Length`.
//! - `POST /v1/attachments/uploads/{id}/complete` stores the file and answers as
//!   `POST /v1/attachments` does.
//! - `DELETE /v1/attachments/uploads/{id}` deletes the session.
//!
//! A session is its user's alone: any other user is answered `404`.

use axum::routing::{post, put};
use push_proto::id;
use push_proto::internal::v1::{
    ChunkPart, ChunkReply, ChunkStart, UploadSessionRef, UploadSessionReply, UploadStart,
    chunk_part,
};
use push_proto::v1::AttachmentKind;

use super::upload_file::{bad_request, content_length, digest, file_name};
use super::*;
use crate::limits::{Action, Limits, Refused, Subject};

/// The most bytes of one chunk the gateway passes on; message-svc enforces its own, smaller
/// or equal, chunk size.
const MAX_CHUNK_BYTES: u64 = 64 * 1024 * 1024;

/// Adds the routes of resumable uploads to `routes`. The chunk route has no body limit of
/// axum's: it counts the bytes itself.
pub(super) fn mount(routes: Router<Attachments>) -> Router<Attachments> {
    routes
        .route("/v1/attachments/uploads", post(open))
        .route(
            "/v1/attachments/uploads/{id}",
            put(chunk)
                .head(status)
                .delete(abort)
                .layer(DefaultBodyLimit::disable()),
        )
        .route("/v1/attachments/uploads/{id}/complete", post(complete))
}

fn no_such_upload() -> Response {
    refusal(StatusCode::NOT_FOUND, "not_found", "no such upload")
}

/// Who asks about the session `id` of the path, from their token.
async fn asked(
    attachments: &Attachments,
    headers: &HeaderMap,
    id: &str,
) -> Result<(Claims, UploadSessionRef), Box<Response>> {
    let claims = authenticated(&attachments.verifier, headers).await?;
    let session = Uuid::parse_str(id).map_err(|_| Box::new(no_such_upload()))?;
    let reference = UploadSessionRef {
        user_id: id_bytes(claims.user),
        device_id: id_bytes(claims.device),
        issued_at: claims.issued_at,
        session_id: id_bytes(session),
    };
    Ok((claims, reference))
}

/// Counts a request about a session that brings no bytes: to ask where it is is a read, to
/// complete or to delete it is a change.
async fn counted(limits: &Limits, method: &Method, user: Uuid) -> Result<(), Box<Response>> {
    let action = match *method {
        Method::HEAD => Action::Read,
        _ => Action::Change,
    };
    let who = Subject {
        user: Some(user),
        ..Subject::default()
    };
    match limits.pass(action, who).await {
        Err(Refused::Limited { retry_after_s }) => Err(Box::new(retry_later(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many requests about uploads; retry later",
            retry_after_s,
        ))),
        _ => Ok(()),
    }
}

/// [`asked`] and [`counted`].
async fn asked_and_counted(
    attachments: &Attachments,
    (method, headers): (&Method, &HeaderMap),
    id: &str,
) -> Result<(Claims, UploadSessionRef), Box<Response>> {
    let (claims, session) = asked(attachments, headers, id).await?;
    counted(&attachments.limits, method, claims.user).await?;
    Ok((claims, session))
}

/// `Upload-Length`: the size of the whole file.
fn upload_length(headers: &HeaderMap) -> Result<u64, Box<Response>> {
    let length = headers
        .get("upload-length")
        .and_then(|value| value.to_str().ok());
    length
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| bad_request("Upload-Length must be the size of the file in bytes"))
}

/// The start of the file a request declares.
fn session_start(headers: &HeaderMap, claims: &Claims) -> Result<UploadStart, Box<Response>> {
    let declared_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    Ok(UploadStart {
        kind: AttachmentKind::File.into(),
        file_name: file_name(headers)?.unwrap_or_default(),
        content_sha256: digest(headers)?.unwrap_or_default(),
        declared_size: upload_length(headers)?,
        ..UploadStart::image(
            id_bytes(claims.user),
            id_bytes(claims.device),
            claims.issued_at,
            declared_type,
            None,
        )
    })
}

/// `Upload-Offset` and, when known, `Upload-Length`; nothing is cached.
fn upload_headers(offset: u64, length: Option<u64>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("upload-offset", HeaderValue::from(offset));
    if let Some(length) = length {
        headers.insert("upload-length", HeaderValue::from(length));
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers
}

/// The `201` for an opened session.
fn opened(reply: &UploadSessionReply) -> Response {
    let Ok(session) = id(&reply.session_id) else {
        tracing::warn!("message-svc answered a session without a valid id");
        return unavailable();
    };
    let upload_id = session.hyphenated().to_string();
    let body = serde_json::json!({
        "upload_id": upload_id,
        "offset": reply.offset,
        "chunk_size": reply.chunk_size,
        "expires_at": reply.expires_at,
    });
    let headers = upload_headers(reply.offset, Some(reply.declared_size));
    let place = [
        (header::CONTENT_TYPE, "application/json".to_owned()),
        (
            header::LOCATION,
            format!("/v1/attachments/uploads/{upload_id}"),
        ),
    ];
    (StatusCode::CREATED, headers, place, body.to_string()).into_response()
}

/// The HTTP answer to a call message-svc refused: the refusals of sessions, then those of
/// every upload.
fn refused_call(status: &tonic::Status) -> Response {
    let message = error_from_status(status).message;
    match (status.code(), message.as_str()) {
        (Code::NotFound, "expired") => refusal(
            StatusCode::GONE,
            "session_expired",
            "the upload session has expired",
        ),
        (Code::NotFound, _) => no_such_upload(),
        (Code::Aborted, _) => refusal(
            StatusCode::CONFLICT,
            "incomplete",
            "not every byte of the file is uploaded yet",
        ),
        (Code::InvalidArgument, "wrong chunk length") => refusal(
            StatusCode::BAD_REQUEST,
            "bad_chunk_length",
            "the chunk is not the size the session expects at this offset",
        ),
        _ => upload_refused(status),
    }
}

async fn open(State(attachments): State<Attachments>, headers: HeaderMap) -> Response {
    let claims = match authenticated(&attachments.verifier, &headers).await {
        Ok(claims) => claims,
        Err(response) => return *response,
    };
    let start = match session_start(&headers, &claims) {
        Ok(start) => start,
        Err(response) => return *response,
    };
    match attachments.api.sessions.clone().create(call(start)).await {
        Ok(reply) => opened(&reply.into_inner()),
        Err(status) => refused_call(&status),
    }
}

async fn status(
    State(attachments): State<Attachments>,
    Path(id): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let (_, session) = match asked_and_counted(&attachments, (&method, &headers), &id).await {
        Ok(asked) => asked,
        Err(response) => return *response,
    };
    match attachments.api.sessions.clone().status(call(session)).await {
        Ok(reply) => {
            let reply = reply.into_inner();
            let headers = upload_headers(reply.offset, Some(reply.declared_size));
            (StatusCode::NO_CONTENT, headers).into_response()
        }
        Err(status) => refused_call(&status),
    }
}

async fn abort(
    State(attachments): State<Attachments>,
    Path(id): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let (_, session) = match asked_and_counted(&attachments, (&method, &headers), &id).await {
        Ok(asked) => asked,
        Err(response) => return *response,
    };
    match attachments.api.sessions.clone().abort(call(session)).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(status) => refused_call(&status),
    }
}

async fn complete(
    State(attachments): State<Attachments>,
    Path(id): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let (claims, session) = match asked_and_counted(&attachments, (&method, &headers), &id).await {
        Ok(asked) => asked,
        Err(response) => return *response,
    };
    match attachments
        .api
        .sessions
        .clone()
        .complete(call(session))
        .await
    {
        Ok(reply) => upload_file::created(&claims, reply.into_inner()),
        Err(status) => refused_call(&status),
    }
}

/// What a chunk request says: where it starts, how long it is and its digest, if any.
fn chunk_start(
    headers: &HeaderMap,
    query: &HashMap<String, String>,
    session: UploadSessionRef,
) -> Result<ChunkStart, Box<Response>> {
    let offset = query.get("offset").and_then(|offset| offset.parse().ok());
    let offset = offset.ok_or_else(|| bad_request("offset must be a number of bytes"))?;
    let length = content_length(headers)?
        .ok_or_else(|| bad_request("Content-Length is required for a chunk"))?;
    if length > MAX_CHUNK_BYTES {
        return Err(Box::new(too_large()));
    }
    Ok(ChunkStart {
        session: Some(session),
        offset,
        length,
        sha256: digest(headers)?.unwrap_or_default(),
    })
}

fn chunk_bytes(chunk: Vec<u8>) -> ChunkPart {
    ChunkPart {
        part: Some(chunk_part::Part::Chunk(chunk)),
    }
}

/// The answer to a chunk: `204`, or `409` with where the session is when it was not the next.
fn chunk_answer(reply: &ChunkReply) -> Response {
    let headers = upload_headers(reply.offset, None);
    if reply.stored {
        return (StatusCode::NO_CONTENT, headers).into_response();
    }
    let body = serde_json::json!({
        "error": "offset_mismatch",
        "message": "the chunk does not start where the upload is",
        "retryable": false,
        "offset": reply.offset,
    });
    let mut response = json_error(StatusCode::CONFLICT, &body);
    response.headers_mut().extend(headers);
    response
}

async fn chunk(
    State(attachments): State<Attachments>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let (_, session) = match asked(&attachments, &headers, &id).await {
        Ok(asked) => asked,
        Err(response) => return *response,
    };
    let start = match chunk_start(&headers, &query, session) {
        Ok(start) => start,
        Err(response) => return *response,
    };
    let length = start.length;
    let (parts, receiver) = mpsc::channel(4);
    // The channel is empty: the first part always fits.
    let _ = parts.try_send(ChunkPart {
        part: Some(chunk_part::Part::Start(start)),
    });
    let mut api = attachments.api.sessions.clone();
    let time = body_time(length, attachments.upload_min_bytes_per_second);
    let call = api.put_chunk(taking(ReceiverStream::new(receiver), time));
    match driven(call, pump(body, parts, length, chunk_bytes)).await {
        Ok(Ok(reply)) => chunk_answer(&reply.into_inner()),
        Ok(Err(status)) => refused_call(&status),
        Err(response) => *response,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::tests::memory;

    #[tokio::test(start_paused = true)]
    async fn uploads_that_wait_for_a_place_leave_the_changes_alone() {
        let (limits, user) = (memory(), Uuid::now_v7());
        // Four uploads that ask where they are again and again, for longer than a minute.
        for _ in 0..70 {
            for _ in 0..4 * 5 {
                assert!(counted(&limits, &Method::HEAD, user).await.is_ok());
            }
            for method in [Method::POST, Method::DELETE] {
                assert!(counted(&limits, &method, user).await.is_ok());
            }
            tokio::time::advance(Duration::from_secs(1)).await;
        }
    }
}
