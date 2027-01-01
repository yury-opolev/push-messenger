//! Resumable uploads (docs/attachments.md): `POST /v1/attachments/uploads` opens a session,
//! chunks go up with `PUT`, `HEAD` says where the server's copy ends, and `complete` stores
//! the file. Every request gets a fresh access token, and a token refused as expired is
//! refreshed and the request sent again: a long upload outlives its token. A chunk that
//! fails is sent again from the offset the server reports. The session id is kept in the
//! outbox row, so a later attempt, or one after a restart, carries on instead of starting
//! over. A session the server no longer knows is replaced; one the server refused for good
//! is deleted.

use reqwest::header;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::attachments::{AttachmentApi, Failure, Uploaded, created, refusal, upload_time};
use crate::credentials::Credentials;
use crate::file_upload::content_disposition;
use crate::files::QueuedFile;
use crate::integrity::digest_header;
use crate::upload::{authorized, permanent};

/// Failed chunk attempts in a row, with no progress, before the upload is given up for now.
const MAX_STALLS: u32 = 5;

/// An open session: where the server's copy ends and the size of the chunks it takes.
pub(crate) struct Session {
    pub id: String,
    pub offset: u64,
    pub chunk_size: u64,
}

/// Keeps (`Some`) or forgets (`None`) the session of the file being uploaded.
pub(crate) type Remember<'a> = &'a (dyn Fn(Option<&Session>) + Sync);

impl AttachmentApi {
    /// `POST /v1/attachments/uploads`.
    async fn open_session(
        &self,
        token: &str,
        file: &QueuedFile,
        digest: &[u8],
    ) -> Result<Session, Failure> {
        #[derive(Deserialize)]
        struct Opened {
            upload_id: String,
            offset: u64,
            chunk_size: u64,
        }
        let response = self
            .bearer_request(reqwest::Method::POST, "/v1/attachments/uploads", token)
            .header(header::CONTENT_DISPOSITION, content_disposition(&file.name))
            .header("content-digest", digest_header(digest))
            .header("upload-length", file.size)
            .send()
            .await
            .map_err(Failure::network)?;
        if response.status() != reqwest::StatusCode::CREATED {
            return Err(refusal(response).await);
        }
        let body = response.bytes().await.map_err(Failure::network)?;
        let opened: Opened = serde_json::from_slice(&body)
            .ok()
            .filter(|opened: &Opened| opened.chunk_size > 0)
            .ok_or_else(|| {
                Failure::local("the gateway opened an upload in an unexpected form".to_owned())
            })?;
        Ok(Session {
            id: opened.upload_id,
            offset: opened.offset,
            chunk_size: opened.chunk_size,
        })
    }

    fn session_path(session: &Session, tail: &str) -> String {
        format!("/v1/attachments/uploads/{}{tail}", session.id)
    }

    /// `PUT …/{id}?offset=` with one chunk.
    async fn put_chunk(
        &self,
        token: &str,
        session: &Session,
        chunk: Vec<u8>,
    ) -> Result<(), Failure> {
        let path = Self::session_path(session, &format!("?offset={}", session.offset));
        let digest = Sha256::digest(&chunk);
        let response = self
            .bearer_request(reqwest::Method::PUT, &path, token)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header("content-digest", digest_header(&digest))
            .timeout(upload_time(chunk.len()))
            .body(chunk)
            .send()
            .await
            .map_err(Failure::network)?;
        if response.status() == reqwest::StatusCode::NO_CONTENT {
            return Ok(());
        }
        Err(refusal(response).await)
    }

    /// `HEAD …/{id}`: where the server's copy ends.
    async fn current_offset(&self, token: &str, session: &Session) -> Result<u64, Failure> {
        let path = Self::session_path(session, "");
        let response = self
            .bearer_request(reqwest::Method::HEAD, &path, token)
            .send()
            .await
            .map_err(Failure::network)?;
        if !response.status().is_success() {
            return Err(refusal(response).await);
        }
        response
            .headers()
            .get("upload-offset")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| Failure::local("the gateway gave no upload offset".to_owned()))
    }

    /// `POST …/{id}/complete`.
    async fn complete(&self, token: &str, session: &Session) -> Result<Uploaded, Failure> {
        let path = Self::session_path(session, "/complete");
        let response = self
            .bearer_request(reqwest::Method::POST, &path, token)
            .send()
            .await
            .map_err(Failure::network)?;
        created(response).await
    }

    /// `DELETE …/{id}`, best effort: a session left open only expires later.
    async fn abort(&self, token: &str, session: &Session) {
        let path = Self::session_path(session, "");
        let request = self.bearer_request(reqwest::Method::DELETE, &path, token);
        let _ = request.send().await;
    }
}

/// A failed request that may succeed again: the connection, the server's trouble, a chunk
/// that arrived damaged, or a chunk that did not start where the server is. Not one over a
/// limit: the outbox tries that again once the time in the answer is over.
fn may_resume(failure: &Failure) -> bool {
    match failure.status() {
        None | Some(408 | 409 | 500..=599) => true,
        Some(400) => failure.code() == "digest_mismatch",
        Some(_) => false,
    }
}

/// The server does not know the session any more: expired, or forgotten.
fn gone(failure: &Failure) -> bool {
    matches!(failure.status(), Some(404 | 410))
}

/// A session the server has forgotten is not the file's fault: the next attempt opens a
/// new one.
fn session_lost(failure: Failure) -> Failure {
    if gone(&failure) {
        Failure::local("the upload session is gone".to_owned())
    } else {
        failure
    }
}

/// Sends a session's chunks, from the offset it reports.
struct Resumable<'a> {
    api: &'a AttachmentApi,
    credentials: &'a Credentials,
    file: &'a QueuedFile,
    session: Session,
}

impl Resumable<'_> {
    async fn run(&mut self) -> Result<Uploaded, Failure> {
        let mut stalls = 0;
        loop {
            match self.step().await {
                Ok(Some(uploaded)) => return Ok(uploaded),
                Ok(None) => stalls = 0,
                Err(failure) if may_resume(&failure) && stalls < MAX_STALLS => {
                    stalls += 1;
                    self.session.offset = self.server_offset().await?;
                }
                Err(failure) => return Err(failure),
            }
        }
    }

    async fn server_offset(&self) -> Result<u64, Failure> {
        let (api, session) = (self.api, &self.session);
        let ask = |token: String| async move { api.current_offset(&token, session).await };
        authorized(self.credentials, ask).await
    }

    /// Sends the next chunk, or completes the file once every chunk is there.
    async fn step(&mut self) -> Result<Option<Uploaded>, Failure> {
        let (api, session) = (self.api, &self.session);
        let left = self.file.size.saturating_sub(session.offset);
        if left == 0 {
            let finish = |token: String| async move { api.complete(&token, session).await };
            return authorized(self.credentials, finish).await.map(Some);
        }
        let length = left.min(session.chunk_size);
        let chunk = self.file.source.read(session.offset, length).await?;
        let send = |token: String| {
            let chunk = chunk.clone();
            async move { api.put_chunk(&token, session, chunk).await }
        };
        authorized(self.credentials, send).await?;
        self.session.offset += length;
        Ok(None)
    }

    /// What the session becomes once the upload ended: forgotten when it is done or the
    /// server lost it, deleted when the server refused the file for good (it holds the
    /// user's quota until it expires), and kept for every refusal the outbox retries: the
    /// next attempt carries on from the server's offset.
    async fn settle(&self, result: &Result<Uploaded, Failure>, remember: Remember<'_>) {
        match result {
            Err(failure) if permanent(failure) => {
                abort_stored(self.api, self.credentials, &self.session).await;
                remember(None);
            }
            Err(failure) if !gone(failure) => {}
            _ => remember(None),
        }
    }
}

/// Deletes a session on the server, best effort, with a fresh token.
pub(crate) async fn abort_stored(
    api: &AttachmentApi,
    credentials: &Credentials,
    session: &Session,
) {
    let delete = |token: String| async move {
        api.abort(&token, session).await;
        Ok::<(), Failure>(())
    };
    let _ = authorized(credentials, delete).await;
}

/// Deletes the session kept for `file`, if any, and forgets it.
pub(crate) async fn discard(
    (api, credentials): (&AttachmentApi, &Credentials),
    file: &QueuedFile,
    remember: Remember<'_>,
) {
    if let Some((id, chunk_size)) = &file.session {
        let session = Session {
            id: id.clone(),
            offset: 0,
            chunk_size: *chunk_size,
        };
        abort_stored(api, credentials, &session).await;
        remember(None);
    }
}
/// The session to upload `file` in: the one kept in the outbox, if the server still has it,
/// else a new one.
async fn session_for(
    (api, credentials): (&AttachmentApi, &Credentials),
    file: &QueuedFile,
    digest: &[u8],
    remember: Remember<'_>,
) -> Result<Session, Failure> {
    if let Some((id, chunk_size)) = &file.session {
        let known = Session {
            id: id.clone(),
            offset: 0,
            chunk_size: *chunk_size,
        };
        let ask = |token: String| {
            let known = &known;
            async move { api.current_offset(&token, known).await }
        };
        match authorized(credentials, ask).await {
            Ok(offset) => return Ok(Session { offset, ..known }),
            Err(failure) if gone(&failure) => remember(None),
            Err(failure) => return Err(failure),
        }
    }
    let open = |token: String| async move { api.open_session(&token, file, digest).await };
    let session = authorized(credentials, open).await?;
    remember(Some(&session));
    Ok(session)
}

/// Uploads `file` (whose SHA-256 is `digest`) in chunks.
pub(crate) async fn upload_resumable(
    (api, credentials): (&AttachmentApi, &Credentials),
    file: &QueuedFile,
    digest: &[u8],
    remember: Remember<'_>,
) -> Result<Uploaded, Failure> {
    let session = session_for((api, credentials), file, digest, remember).await?;
    let mut upload = Resumable {
        api,
        credentials,
        file,
        session,
    };
    let result = upload.run().await;
    upload.settle(&result, remember).await;
    result.map_err(session_lost)
}
