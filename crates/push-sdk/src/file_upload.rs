//! The HTTP side of file uploads (docs/attachments.md): one `POST /v1/attachments` for a
//! small file, a resumable session ([`crate::resumable`]) above [`RESUMABLE_THRESHOLD`]. Every
//! request carries its SHA-256 in `Content-Digest` (RFC 9530); the server refuses bytes that
//! do not match.

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use push_domain::ClientMsgId;
use reqwest::header;

use crate::attachments::{AttachmentApi, Failure, Uploaded, created, upload_time};
use crate::credentials::Credentials;
use crate::engine::Shared;
use crate::files::{FileSource, QueuedFile};
use crate::integrity::digest_header;
use crate::resumable::{Session, discard, upload_resumable};
use crate::upload::{UploadOutcome, authorized, failed, store_failed};

/// Files above this many bytes go up in chunks, resumable.
pub(crate) const RESUMABLE_THRESHOLD: u64 = 8 * 1024 * 1024;

const READ_BLOCK: usize = 1024 * 1024;

/// `attachment; filename="…"; filename*=UTF-8''…`: the name twice, as RFC 6266 and 8187 ask.
pub(crate) fn content_disposition(name: &str) -> String {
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
    pub(crate) async fn digest(&self) -> Result<(Vec<u8>, u64), Failure> {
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
    pub(crate) async fn read(&self, offset: u64, length: u64) -> Result<Vec<u8>, Failure> {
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

impl AttachmentApi {
    /// A request with the access token, to `path` on the gateway's origin.
    pub(crate) fn bearer_request(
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
            .bearer_request(reqwest::Method::POST, "/v1/attachments", token)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_DISPOSITION, content_disposition(&file.name))
            .header("content-digest", digest_header(digest))
            .timeout(upload_time(bytes.len()))
            .body(bytes)
            .send()
            .await
            .map_err(Failure::network)?;
        created(response).await
    }
}

/// Uploads a queued file: whole when small, in chunks when large. A file that changed since it
/// was queued is refused.
async fn upload_queued(
    (api, credentials): (&AttachmentApi, &Credentials),
    file: &QueuedFile,
    remember: crate::resumable::Remember<'_>,
) -> Result<Uploaded, Failure> {
    let (digest, size) = file.source.digest().await?;
    if size != file.size {
        discard((api, credentials), file, remember).await;
        return Err(Failure::unreadable("the file changed"));
    }
    if size > RESUMABLE_THRESHOLD {
        return upload_resumable((api, credentials), file, &digest, remember).await;
    }
    let bytes = file.source.read(0, size).await?;
    let send = |token: String| {
        let (digest, bytes) = (&digest, bytes.clone());
        async move { api.upload_file(&token, file, (digest, bytes)).await }
    };
    authorized(credentials, send).await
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
    let remember = |session: Option<&Session>| {
        let kept = session.map(|session| (session.id.as_str(), session.chunk_size));
        if let Err(error) = shared.store().set_upload_session(id, ordinal, kept) {
            tracing::warn!(code = error.code(), "could not keep an upload session");
        }
    };
    let uploaded = upload_queued((api, credentials), &file, &remember).await;
    uploaded.map(Some).map_err(failed)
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
