//! The HTTP side of file uploads (docs/attachments.md): one `POST /v1/attachments` for a
//! small file, a resumable session above [`RESUMABLE_THRESHOLD`]. Every request carries
//! its SHA-256 in `Content-Digest` (RFC 9530); the server refuses bytes that do not match.
//! A chunk that fails is sent again from the offset the server reports.

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::attachments::{AttachmentApi, Failure, Uploaded, created, refusal};
use crate::credentials::Credentials;
use crate::engine::Shared;
use crate::files::{FileSource, QueuedFile};
use crate::integrity::digest_header;
use crate::upload::{UploadOutcome, store_failed, with_token};
use push_domain::ClientMsgId;
use reqwest::header;
use serde::Deserialize;

/// Files above this many bytes go up in chunks, resumable.
pub(crate) const RESUMABLE_THRESHOLD: u64 = 8 * 1024 * 1024;

/// Failed chunk attempts in a row, with no progress, before the upload is given up for now.
const MAX_STALLS: u32 = 5;

const READ_BLOCK: usize = 1024 * 1024;

/// `attachment; filename="…"; filename*=UTF-8''…`: the name twice, as RFC 6266 and 8187 ask.
fn content_disposition(name: &str) -> String {
    let plain: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && !matches!(c, '"' | '\\') || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("attachment; filename=\"{plain}\"; filename*=UTF-8''{encoded}")
}

fn unreadable(error: &std::io::Error) -> Failure {
    tracing::info!(kind = ?error.kind(), "a file to upload could not be read");
    Failure::unreadable("the file cannot be read")
}

impl FileSource {
    /// The SHA-256 and the size of the bytes now.
    async fn digest(&self) -> Result<(Vec<u8>, u64), Failure> {
        match self {
            Self::Bytes(bytes) => Ok((Sha256::digest(bytes).to_vec(), bytes.len() as u64)),
            Self::Path(path) => {
                let mut file = tokio::fs::File::open(path)
                    .await
                    .map_err(|e| unreadable(&e))?;
                let (mut hasher, mut size) = (Sha256::new(), 0u64);
                let mut block = vec![0; READ_BLOCK];
                loop {
                    let read = file.read(&mut block).await.map_err(|e| unreadable(&e))?;
                    if read == 0 {
                        return Ok((hasher.finalize().to_vec(), size));
                    }
                    hasher.update(&block[..read]);
                    size += read as u64;
                }
            }
        }
    }

    /// `length` bytes from `offset`.
    async fn read(&self, offset: u64, length: u64) -> Result<Vec<u8>, Failure> {
        let length = usize::try_from(length).map_err(|_| Failure::unreadable("a chunk too big"))?;
        match self {
            Self::Bytes(bytes) => {
                let start = usize::try_from(offset).unwrap_or(usize::MAX);
                bytes
                    .get(start..start.saturating_add(length))
                    .map(<[u8]>::to_vec)
                    .ok_or_else(|| Failure::unreadable("the file changed"))
            }
            Self::Path(path) => {
                let mut file = tokio::fs::File::open(path)
                    .await
                    .map_err(|e| unreadable(&e))?;
                file.seek(std::io::SeekFrom::Start(offset))
                    .await
                    .map_err(|e| unreadable(&e))?;
                let mut chunk = vec![0; length];
                file.read_exact(&mut chunk)
                    .await
                    .map_err(|e| unreadable(&e))?;
                Ok(chunk)
            }
        }
    }
}

/// An open resumable session.
struct Session {
    id: String,
    offset: u64,
    chunk_size: u64,
}

impl AttachmentApi {
    fn authorized(
        &self,
        method: reqwest::Method,
        path: &str,
        token: &str,
    ) -> reqwest::RequestBuilder {
        self.request(method, &self.absolute(path))
            .bearer_auth(token)
    }

    /// `POST /v1/attachments` with a file's bytes.
    async fn upload_file(
        &self,
        token: &str,
        file: &QueuedFile,
        (digest, bytes): (&[u8], Vec<u8>),
    ) -> Result<Uploaded, Failure> {
        let response = self
            .authorized(reqwest::Method::POST, "/v1/attachments", token)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_DISPOSITION, content_disposition(&file.name))
            .header("content-digest", digest_header(digest))
            .body(bytes)
            .send()
            .await
            .map_err(Failure::network)?;
        created(response).await
    }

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
            .authorized(reqwest::Method::POST, "/v1/attachments/uploads", token)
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
            .authorized(reqwest::Method::PUT, &path, token)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header("content-digest", digest_header(&digest))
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
            .authorized(reqwest::Method::HEAD, &path, token)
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
            .authorized(reqwest::Method::POST, &path, token)
            .send()
            .await
            .map_err(Failure::network)?;
        created(response).await
    }

    /// `DELETE …/{id}`, best effort: a session left open only expires later.
    async fn abort(&self, token: &str, session: &Session) {
        let path = Self::session_path(session, "");
        let _ = self
            .authorized(reqwest::Method::DELETE, &path, token)
            .send()
            .await;
    }
}

/// A failed chunk that may succeed again: the connection, the server's trouble, a chunk
/// that arrived damaged, or a chunk that did not start where the server is.
fn may_resume(failure: &Failure) -> bool {
    match failure.status() {
        None | Some(408 | 409 | 429 | 500..=599) => true,
        Some(400) => failure.code() == "digest_mismatch",
        Some(_) => false,
    }
}

/// A session the server has forgotten is not the file's fault: the next attempt opens a
/// new one.
fn session_lost(failure: Failure) -> Failure {
    match failure.status() {
        Some(404 | 410) => Failure::local("the upload session is gone".to_owned()),
        _ => failure,
    }
}

/// Sends a session's chunks, from the offset it reports.
struct Resumable<'a> {
    api: &'a AttachmentApi,
    token: &'a str,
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
                    self.session.offset =
                        self.api.current_offset(self.token, &self.session).await?;
                }
                Err(failure) => return Err(failure),
            }
        }
    }

    /// Sends the next chunk, or completes the file once every chunk is there.
    async fn step(&mut self) -> Result<Option<Uploaded>, Failure> {
        let left = self.file.size.saturating_sub(self.session.offset);
        if left == 0 {
            return self.api.complete(self.token, &self.session).await.map(Some);
        }
        let length = left.min(self.session.chunk_size);
        let chunk = self.file.source.read(self.session.offset, length).await?;
        self.api.put_chunk(self.token, &self.session, chunk).await?;
        self.session.offset += length;
        Ok(None)
    }
}

/// Uploads a queued file: whole when small, in chunks when large. A file that changed since it
/// was queued is refused, and a failed session is deleted.
async fn upload_queued(
    api: &AttachmentApi,
    token: &str,
    file: &QueuedFile,
) -> Result<Uploaded, Failure> {
    let (digest, size) = file.source.digest().await?;
    if size != file.size {
        return Err(Failure::unreadable("the file changed"));
    }
    if size <= RESUMABLE_THRESHOLD {
        let bytes = file.source.read(0, size).await?;
        return api.upload_file(token, file, (&digest, bytes)).await;
    }
    let session = api.open_session(token, file, &digest).await?;
    let mut upload = Resumable {
        api,
        token,
        file,
        session,
    };
    let uploaded = upload.run().await.map_err(session_lost);
    if uploaded.is_err() {
        api.abort(token, &upload.session).await;
    }
    uploaded
}

/// Uploads file `(id, ordinal)` of the outbox; `None` when the row is gone.
pub(crate) async fn upload_file_row(
    shared: &Shared,
    credentials: &Credentials,
    api: &AttachmentApi,
    (id, ordinal): (ClientMsgId, u32),
) -> Result<Option<Uploaded>, UploadOutcome> {
    let held = shared.store().outbox_file(id, ordinal);
    let file = match held {
        Ok(Some(file)) => file,
        Ok(None) => return Ok(None),
        Err(error) => return Err(store_failed(&error, "file")),
    };
    let call = |token: String| {
        let file = &file;
        async move { upload_queued(api, &token, file).await }
    };
    with_token(credentials, call).await.map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_goes_out_twice_plain_and_encoded() {
        assert_eq!(
            content_disposition("report.pdf"),
            "attachment; filename=\"report.pdf\"; filename*=UTF-8''report.pdf"
        );
        assert_eq!(
            content_disposition("é \"q\".txt"),
            "attachment; filename=\"_ _q_.txt\"; filename*=UTF-8''%C3%A9%20%22q%22.txt"
        );
    }
}
