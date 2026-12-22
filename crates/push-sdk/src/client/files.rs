//! Files (docs/attachments.md): a message with files is queued with them and sent once the
//! outbox has uploaded them (whole when small, in resumable chunks when large); a received
//! file is downloaded into memory or into a directory, checked against its SHA-256.

use std::future::Future;
use std::path::{Path, PathBuf};

use push_domain::{AttachmentId, ClientMsgId, ConversationId, MessageId, validate_text};

use super::{Client, blocking};
use crate::SdkError;
use crate::attachments::AttachmentInfo;
use crate::connection::unix_ms;
use crate::download::{Destination, Fetch, Known, fetch_file};
use crate::engine::attachments_not_available;
use crate::file_name::{disk_name, download_file_name};
use crate::file_types::stored_extension;
use crate::files::{MAX_FILE_BYTES, OutgoingFile, check_files};
use crate::model::{Event, Message};
use crate::resumable::{Session, abort_stored};
use crate::store::Store;

/// The name a received attachment is saved under: its cleaned name (`image` for an image),
/// ending in the extension of the type the server stored, as its own download name does.
fn save_name(info: &AttachmentInfo) -> String {
    let name = if info.file_name.is_empty() {
        "image"
    } else {
        &info.file_name
    };
    download_file_name(name, &stored_extension(&info.media_type, name))
}

impl Client {
    /// The server's maximum bytes per file on the current connection. Unknown offline, on
    /// older servers, or without the server's file capability (regardless of whether this
    /// app opted in with [`crate::Config::files`]).
    pub fn attachment_max_file_bytes(&self) -> Option<u64> {
        self.inner.shared.files.max_bytes()
    }

    /// The bytes of file storage the user has left, when the current connection's server
    /// offers files and sets a quota. `None` is unknown or unlimited: a limit is never
    /// invented for one the server did not state.
    pub fn attachment_quota_remaining(&self) -> Option<u64> {
        self.inner.shared.files.quota_remaining()
    }

    /// Queues a text message carrying 1 or more files (`caption` may be empty): checked
    /// first (each file has a name and 1 to [`Self::attachment_max_file_bytes`] bytes,
    /// falling back to [`crate::MAX_FILE_BYTES`] while unknown), then stored in the outbox
    /// with the files in one transaction. A file read from disk is read again when it is
    /// uploaded, so it must still be there, unchanged. Once connected to a server that
    /// takes files, the outbox uploads each one with its SHA-256 (in chunks, resumable,
    /// above 8 MiB), recording every finished upload, then sends the message once. A server
    /// without files fails it with `not_available` ([`Event::SendFailed`]), as does a file
    /// it refuses (`quota_exceeded`, `type_not_allowed`, `blocked_content`, …). Without
    /// [`crate::Config::files`] it fails at once with `not_available`, queuing and
    /// uploading nothing.
    pub async fn send_files(
        &self,
        conversation: ConversationId,
        files: Vec<OutgoingFile>,
        caption: &str,
    ) -> Result<Message, SdkError> {
        if !self.inner.features.files {
            return Err(attachments_not_available());
        }
        let limit = self.attachment_max_file_bytes().unwrap_or(MAX_FILE_BYTES);
        let files = check_files(files, limit)?;
        self.queue_attachments(conversation, caption, move |store, id, caption, now_us| {
            store.queue_files(conversation, id, caption, &files, now_us)
        })
        .await
    }

    /// Saves the file or image of `attachment` on `message` in `directory`, which must
    /// exist, under its cleaned name (a name that is taken gets a number: nothing is
    /// overwritten). Returns the path. The bytes are checked as with
    /// [`Self::download_attachment`] and written to the directory only when they pass.
    pub async fn save_attachment(
        &self,
        message: MessageId,
        attachment: AttachmentId,
        directory: &Path,
    ) -> Result<PathBuf, SdkError> {
        let known = self.inner.shared.store().attachment(message, attachment)?;
        let name = known.as_ref().map_or_else(|| disk_name(""), save_name);
        let destination = Destination {
            directory: directory.to_owned(),
            name,
        };
        let fetch = move |api, url, known| fetch_file(api, url, known, destination.clone());
        self.download_with(message, attachment, fetch).await
    }

    /// Takes back an unsent message (see [`Store::drop_unsent`]) and deletes, in the
    /// background, the upload sessions its files left open on the server.
    pub(super) fn drop_unsent(&self, id: ClientMsgId) -> Result<bool, SdkError> {
        let sessions = self.inner.shared.store().upload_sessions(id)?;
        let dropped = self.inner.shared.store().drop_unsent(id)?;
        if dropped && !sessions.is_empty() {
            let (api, credentials) = (
                self.inner.attachments.clone(),
                self.inner.credentials.clone(),
            );
            let _ = self.spawn(async move {
                for (id, chunk_size) in sessions {
                    let session = Session {
                        id,
                        offset: 0,
                        chunk_size,
                    };
                    abort_stored(&api, &credentials, &session).await;
                }
            });
        }
        Ok(dropped)
    }

    /// Queues what `queue` builds from the caption and a new message id, as one
    /// transaction with the local echo; the echo is reported and the outbox woken.
    pub(super) async fn queue_attachments(
        &self,
        conversation: ConversationId,
        caption: &str,
        queue: impl FnOnce(&mut Store, ClientMsgId, &str, i64) -> Result<Message, SdkError>
        + Send
        + 'static,
    ) -> Result<Message, SdkError> {
        if !caption.is_empty() {
            validate_text(caption.as_bytes())
                .map_err(|error| SdkError::Invalid(error.to_string()))?;
        }
        self.me()?;
        if self
            .inner
            .shared
            .store()
            .conversation(conversation)?
            .is_none()
        {
            return Err(SdkError::Invalid("no such conversation".to_owned()));
        }
        let (shared, caption) = (self.inner.shared.clone(), caption.to_owned());
        let message = self
            .run(async move {
                blocking(&shared, move |store| {
                    queue(store, ClientMsgId::new(), &caption, unix_ms() * 1000)
                })
                .await
            })
            .await?;
        self.inner.shared.emit(Event::MessageAdded(message.clone()));
        self.wake();
        Ok(message)
    }

    /// Downloads an attachment with `fetch` through a new link, renewed once when the
    /// download is refused with 403 (the link expired, or the key that signed it was
    /// rotated; a blocked file is refused with 403 too, and not retried).
    pub(super) async fn download_with<T, Fut>(
        &self,
        message: MessageId,
        attachment: AttachmentId,
        fetch: impl Fn(crate::attachments::AttachmentApi, String, Known) -> Fut,
    ) -> Result<T, SdkError>
    where
        T: Send + 'static,
        Fut: Future<Output = Result<T, Fetch>> + Send + 'static,
    {
        let held = self.inner.shared.store().attachment(message, attachment)?;
        let known = Known {
            size: held.as_ref().map(|held| held.size),
            sha256: held.map(|held| held.sha256),
        };
        let mut renewed = false;
        loop {
            let link = self.attachment_link(message, attachment).await?;
            let api = self.inner.attachments.clone();
            let download = fetch(api, link.url, known.clone());
            match self.run(async move { Ok(download.await) }).await? {
                Ok(downloaded) => return Ok(downloaded),
                Err(Fetch::Failed(error)) => return Err(error),
                Err(Fetch::Refused(failure))
                    if failure.status() == Some(403)
                        && failure.code() != "blocked_content"
                        && !renewed =>
                {
                    renewed = true;
                }
                Err(Fetch::Refused(failure)) => return Err(failure.into_error()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use sha2::{Digest, Sha256};
    use uuid::Uuid;

    use super::*;
    use crate::SdkError;
    use crate::client::attachments::tests::{Auto, until};
    use crate::files::{AttachmentKind, FileSource, ScanState};

    fn bytes_file(name: &str, bytes: Vec<u8>) -> OutgoingFile {
        OutgoingFile {
            name: name.to_owned(),
            source: FileSource::Bytes(bytes),
        }
    }

    /// Bytes that differ from block to block, so a chunk in the wrong place is noticed.
    fn pattern(length: usize) -> Vec<u8> {
        (0..length)
            .map(|at| ((at * 31 + at / 4093) % 251) as u8)
            .collect()
    }

    fn scratch_directory() -> PathBuf {
        let directory = std::env::temp_dir().join(format!("push-sdk-{}", Uuid::now_v7()));
        std::fs::create_dir(&directory).unwrap();
        directory
    }

    /// Sends `files`, waits until the message is sent and its attachments are held.
    async fn sent_with_files(
        f: &mut Auto,
        conversation: ConversationId,
        files: Vec<OutgoingFile>,
    ) -> (MessageId, Vec<AttachmentInfo>) {
        let queued = f
            .client
            .send_files(conversation, files, "see")
            .await
            .unwrap();
        let message = f.sent(&queued).await.message_id.unwrap();
        until("the attachments of the own message", || {
            f.client
                .messages(conversation, None, 10)
                .unwrap()
                .iter()
                .any(|m| m.message_id == Some(message) && !m.attachments.is_empty())
        })
        .await;
        let held = f.client.messages(conversation, None, 10).unwrap();
        let own = held.into_iter().find(|m| m.message_id == Some(message));
        (message, own.unwrap().attachments)
    }

    #[tokio::test]
    async fn files_are_checked_before_anything_is_queued() {
        let f = Auto::start().await;
        let conversation = f.conversation().await;
        let send = |files: Vec<OutgoingFile>| {
            let client = f.client.clone();
            async move { client.send_files(conversation, files, "").await }
        };
        let invalid =
            |result: Result<Message, SdkError>| matches!(result, Err(SdkError::Invalid(_)));
        assert!(invalid(send(Vec::new()).await));
        assert!(invalid(send(vec![bytes_file("empty", Vec::new())]).await));
        assert!(invalid(send(vec![bytes_file("  ", vec![1])]).await));
        let huge = vec![0; usize::try_from(MAX_FILE_BYTES).unwrap() + 1];
        assert!(invalid(send(vec![bytes_file("huge", huge)]).await));
        let missing = OutgoingFile {
            name: "gone".to_owned(),
            source: FileSource::Path(PathBuf::from("no/such/file")),
        };
        assert!(invalid(send(vec![missing]).await));
        let unknown = f
            .client
            .send_files(ConversationId::new(), vec![bytes_file("a", vec![1])], "")
            .await;
        assert!(invalid(unknown));
        let too_long = "x".repeat(70_000);
        let caption = f
            .client
            .send_files(conversation, vec![bytes_file("a", vec![1])], &too_long)
            .await;
        assert!(invalid(caption));
        assert_eq!(f.gateway.attachments.files.files.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_small_file_goes_up_with_its_digest_and_comes_back_as_a_file() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let content = pattern(5_000);
        let file = bytes_file("../Quarterly report é.pdf", content.clone());
        let (message, attachments) = sent_with_files(&mut f, conversation, vec![file]).await;

        let files = &f.gateway.attachments.files;
        assert_eq!(files.files.load(Ordering::SeqCst), 1);
        assert_eq!(
            files.sessions.load(Ordering::SeqCst),
            0,
            "small: one request"
        );
        let (digest, disposition) = files.last_headers.lock().unwrap().clone().unwrap();
        let expected = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            Sha256::digest(&content),
        );
        assert_eq!(digest, format!("sha-256=:{expected}:"));
        assert!(disposition.contains("filename*=UTF-8''Quarterly%20report%20%C3%A9.pdf"));

        let info = &attachments[0];
        assert_eq!(info.kind, AttachmentKind::File);
        assert_eq!(info.file_name, "Quarterly report é.pdf");
        assert_eq!((info.size, info.scan_state), (5_000, ScanState::None));
        assert!(info.thumbnail.is_empty());
        let downloaded = f
            .client
            .download_attachment(message, info.id)
            .await
            .unwrap();
        assert_eq!(downloaded, content);
    }

    #[tokio::test]
    async fn a_large_file_resumes_from_the_servers_offset_after_a_dropped_answer() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let files = &f.gateway.attachments.files;
        files.chunk_size.store(4 * 1024 * 1024, Ordering::SeqCst);
        files.drop_chunk_answers_next.store(2, Ordering::SeqCst);
        let content = pattern(9 * 1024 * 1024 + 123);
        let file = bytes_file("video.mp4", content.clone());
        let (message, attachments) = sent_with_files(&mut f, conversation, vec![file]).await;

        let files = &f.gateway.attachments.files;
        assert_eq!(
            files.sessions.load(Ordering::SeqCst),
            1,
            "one session, resumed"
        );
        assert_eq!(
            files.chunks.load(Ordering::SeqCst),
            3,
            "no chunk is sent twice"
        );
        assert_eq!(files.files.load(Ordering::SeqCst), 1);
        assert_eq!(f.gateway.stored_sends(), 1);
        let info = &attachments[0];
        assert_eq!(info.sha256, Sha256::digest(&content).to_vec());
        let saved = f
            .client
            .download_attachment(message, info.id)
            .await
            .unwrap();
        assert_eq!(saved, content, "the whole file, in order");
    }

    #[tokio::test]
    async fn a_file_on_disk_is_read_when_it_is_uploaded_and_a_changed_one_fails_the_send() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let directory = scratch_directory();
        let path = directory.join("notes.txt");
        std::fs::write(&path, pattern(3_000)).unwrap();
        let on_disk = OutgoingFile {
            name: "notes.txt".to_owned(),
            source: FileSource::Path(path.clone()),
        };
        let (message, attachments) = sent_with_files(&mut f, conversation, vec![on_disk]).await;
        let held = f
            .client
            .download_attachment(message, attachments[0].id)
            .await
            .unwrap();
        assert_eq!(held, pattern(3_000));

        // Disconnected, the file changes before it is uploaded.
        f.client.disconnect().unwrap();
        let changing = directory.join("changing.txt");
        std::fs::write(&changing, pattern(100)).unwrap();
        let file = OutgoingFile {
            name: "changing.txt".to_owned(),
            source: FileSource::Path(changing.clone()),
        };
        let queued = f
            .client
            .send_files(conversation, vec![file], "")
            .await
            .unwrap();
        std::fs::write(&changing, pattern(101)).unwrap();
        f.client.connect().unwrap();
        let id = queued.client_msg_id;
        let Event::SendFailed { error, .. } = f
            .event(|event| matches!(event, Event::SendFailed { client_msg_id, .. } if *client_msg_id == id))
            .await
        else {
            unreachable!();
        };
        assert_eq!(error.code(), "file_unreadable");
        assert_eq!(f.gateway.attachments.files.files.load(Ordering::SeqCst), 1);
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[tokio::test]
    async fn a_tampered_download_never_reaches_the_app() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let content = pattern(2_000);
        let file = bytes_file("contract.pdf", content.clone());
        let (message, attachments) = sent_with_files(&mut f, conversation, vec![file]).await;
        let attachment = attachments[0].id;
        let corrupt = &f.gateway.attachments.corrupt_downloads_next;

        // The message's SHA-256 catches it.
        corrupt.store(1, Ordering::SeqCst);
        let refused = f.client.download_attachment(message, attachment).await;
        assert!(
            matches!(refused, Err(SdkError::Integrity(_))),
            "{refused:?}"
        );
        assert_eq!(refused.unwrap_err().code(), "integrity_error");

        // So does the response's own digest, where the message's is not held: a device that
        // has not synced the message yet.
        let elsewhere = format!("file:files-{}?mode=memory&cache=shared", Uuid::now_v7());
        let (other, _events) = Auto::open(&f.auth, &f.gateway, &elsewhere, &f.secrets);
        other.connect().unwrap();
        corrupt.store(1, Ordering::SeqCst);
        let blind = other.download_attachment(message, attachment).await;
        let error = blind.unwrap_err();
        assert!(error.to_string().contains("Content-Digest"), "{error}");
        assert_eq!(
            other
                .download_attachment(message, attachment)
                .await
                .unwrap(),
            content
        );

        // Saving leaves nothing behind.
        let directory = scratch_directory();
        corrupt.store(1, Ordering::SeqCst);
        let refused = f
            .client
            .save_attachment(message, attachment, &directory)
            .await;
        assert_eq!(refused.unwrap_err().code(), "integrity_error");
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_saved_name_ends_in_the_extension_of_the_stored_type_not_the_senders() {
        let saved = |media_type: &str, name: &str| {
            save_name(&AttachmentInfo {
                media_type: media_type.to_owned(),
                file_name: name.to_owned(),
                ..AttachmentInfo::default()
            })
        };
        assert_eq!(saved("application/zip", "report.docm"), "report.docm.zip");
        assert_eq!(saved("application/xml", "run.jnlp"), "run.jnlp.xml");
        assert_eq!(saved("text/plain", "invoice.hta"), "invoice.hta.txt");
        assert_eq!(saved("application/pdf", "a.pdf"), "a.pdf");
        assert_eq!(saved("image/png", ""), "image.png");
        assert_eq!(
            saved("application/octet-stream", "blob.exe"),
            "blob.exe.bin"
        );
    }

    #[tokio::test]
    async fn a_saved_file_has_a_safe_name_and_never_overwrites_another() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let content = pattern(777);
        let (message, attachments) = sent_with_files(
            &mut f,
            conversation,
            vec![bytes_file("..\\..\\evil\u{202e}.pdf", content.clone())],
        )
        .await;
        let directory = scratch_directory();
        let first = f
            .client
            .save_attachment(message, attachments[0].id, &directory)
            .await
            .unwrap();
        let second = f
            .client
            .save_attachment(message, attachments[0].id, &directory)
            .await
            .unwrap();
        assert_eq!(first.parent(), Some(directory.as_path()));
        assert_eq!(first.file_name().unwrap(), "evil.pdf.bin");
        assert_eq!(second.file_name().unwrap(), "evil.pdf (1).bin");
        assert_eq!(std::fs::read(&first).unwrap(), content);
        assert_eq!(std::fs::read(&second).unwrap(), content);
        assert_eq!(
            std::fs::read_dir(&directory).unwrap().count(),
            2,
            "no .part left"
        );
        let missing = directory.join("no-such-folder");
        let failed = f
            .client
            .save_attachment(message, attachments[0].id, &missing)
            .await;
        assert_eq!(failed.unwrap_err().code(), "storage");
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[tokio::test]
    async fn the_file_limits_are_known_only_with_the_file_capability() {
        let f = Auto::start().await;
        assert_eq!(f.client.attachment_max_file_bytes(), None, "offline");
        let files = &f.gateway.attachments.files;
        files.max_bytes.store(1_000, Ordering::SeqCst);
        *files.quota_remaining.lock().unwrap() = Some(0);
        let conversation = f.conversation().await;
        until("the limits", || {
            f.client.attachment_max_file_bytes().is_some()
        })
        .await;
        assert_eq!(f.client.attachment_max_file_bytes(), Some(1_000));
        assert_eq!(f.client.attachment_quota_remaining(), Some(0));
        let over = f
            .client
            .send_files(conversation, vec![bytes_file("big", vec![1; 1_001])], "")
            .await;
        assert!(
            matches!(over, Err(SdkError::Invalid(_))),
            "the advertised limit applies"
        );

        let elsewhere = format!("file:files-{}?mode=memory&cache=shared", Uuid::now_v7());
        let (without, _events) =
            Auto::open_with(&f.auth, &f.gateway, &elsewhere, &f.secrets, false);
        without.connect().unwrap();
        without
            .open_direct(push_domain::UserId::new())
            .await
            .unwrap();
        assert_eq!(
            without.attachment_max_file_bytes(),
            None,
            "not advertised, not offered"
        );
        assert_eq!(without.attachment_quota_remaining(), None);
        let refused = without
            .send_files(conversation, vec![bytes_file("a", vec![1])], "")
            .await;
        assert_eq!(refused.unwrap_err().code(), "not_available");
    }

    #[tokio::test]
    async fn a_server_without_files_fails_the_message_without_uploading() {
        let mut f = Auto::start().await;
        f.gateway
            .attachments
            .files
            .disabled
            .store(true, Ordering::SeqCst);
        let conversation = f.conversation().await;
        let queued = f
            .client
            .send_files(conversation, vec![bytes_file("a.txt", vec![1])], "")
            .await
            .unwrap();
        let id = queued.client_msg_id;
        let Event::SendFailed { error, .. } = f
            .event(|event| matches!(event, Event::SendFailed { client_msg_id, .. } if *client_msg_id == id))
            .await
        else {
            unreachable!();
        };
        assert_eq!(error.code(), "not_available");
        assert_eq!(f.gateway.attachments.files.files.load(Ordering::SeqCst), 0);
        assert_eq!(f.client.attachment_max_file_bytes(), None);
    }

    #[tokio::test]
    async fn a_refused_file_fails_the_message_with_the_servers_code() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        f.gateway
            .attachments
            .upload_failures
            .lock()
            .unwrap()
            .push_back((413, "quota_exceeded".to_owned()));
        let queued = f
            .client
            .send_files(conversation, vec![bytes_file("a.zip", vec![1; 10])], "")
            .await
            .unwrap();
        let id = queued.client_msg_id;
        let Event::SendFailed { error, .. } = f
            .event(|event| matches!(event, Event::SendFailed { client_msg_id, .. } if *client_msg_id == id))
            .await
        else {
            unreachable!();
        };
        assert_eq!(error.code(), "quota_exceeded");
        assert!(!error.is_retryable());
    }

    async fn until_count(what: &str, counter: &std::sync::atomic::AtomicUsize, wanted: usize) {
        until(what, || counter.load(Ordering::SeqCst) >= wanted).await;
    }

    fn large() -> Vec<u8> {
        pattern(9 * 1024 * 1024 + 123)
    }

    #[tokio::test]
    async fn a_token_that_expires_mid_upload_is_refreshed_and_the_same_session_goes_on() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let refreshes = f.auth.refreshes.load(Ordering::SeqCst);
        let files = &f.gateway.attachments.files;
        files.chunk_size.store(4 * 1024 * 1024, Ordering::SeqCst);
        files.expire_token_next.store(1, Ordering::SeqCst);
        let content = large();
        let file = bytes_file("movie.mkv", content.clone());
        let (message, attachments) = sent_with_files(&mut f, conversation, vec![file]).await;

        let files = &f.gateway.attachments.files;
        assert_eq!(files.sessions.load(Ordering::SeqCst), 1, "no new session");
        assert_eq!(
            files.chunks.load(Ordering::SeqCst),
            4,
            "3 chunks and the refused one"
        );
        assert_eq!(f.auth.refreshes.load(Ordering::SeqCst), refreshes + 1);
        assert_eq!(files.aborts.load(Ordering::SeqCst), 0);
        let saved = f
            .client
            .download_attachment(message, attachments[0].id)
            .await;
        assert_eq!(saved.unwrap(), content);
    }

    #[tokio::test]
    async fn a_restart_resumes_the_stored_session_instead_of_starting_over() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let files = &f.gateway.attachments.files;
        files.chunk_size.store(4 * 1024 * 1024, Ordering::SeqCst);
        files.fail_chunks_next.store(1000, Ordering::SeqCst);
        let content = large();
        let file = bytes_file("movie.mkv", content.clone());
        let queued = f
            .client
            .send_files(conversation, vec![file], "")
            .await
            .unwrap();
        until_count("an attempt that ends", &files.chunks, 6).await;
        assert_eq!(files.sessions.load(Ordering::SeqCst), 1);

        files.fail_chunks_next.store(0, Ordering::SeqCst);
        f.restart();
        f.client.connect().unwrap();
        let message = f.sent(&queued).await.message_id.unwrap();
        let files = &f.gateway.attachments.files;
        assert_eq!(
            files.sessions.load(Ordering::SeqCst),
            1,
            "the session was resumed"
        );
        assert_eq!(files.files.load(Ordering::SeqCst), 1);
        assert_eq!(f.gateway.stored_sends(), 1);
        until("the attachments", || {
            f.client
                .messages(conversation, None, 10)
                .unwrap()
                .iter()
                .any(|m| m.message_id == Some(message) && !m.attachments.is_empty())
        })
        .await;
    }

    #[tokio::test]
    async fn a_session_the_server_forgot_is_replaced_by_a_new_one() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let files = &f.gateway.attachments.files;
        files.chunk_size.store(4 * 1024 * 1024, Ordering::SeqCst);
        files.fail_chunks_next.store(1000, Ordering::SeqCst);
        let file = bytes_file("movie.mkv", large());
        let queued = f
            .client
            .send_files(conversation, vec![file], "")
            .await
            .unwrap();
        until_count("an attempt that ends", &files.chunks, 6).await;
        files.forget_sessions();
        files.fail_chunks_next.store(0, Ordering::SeqCst);
        f.sent(&queued).await;
        let files = &f.gateway.attachments.files;
        assert_eq!(files.sessions.load(Ordering::SeqCst), 2);
        assert_eq!(files.files.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_chunk_the_server_refuses_for_good_deletes_the_session_and_fails_the_message() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let files = &f.gateway.attachments.files;
        files.chunk_size.store(4 * 1024 * 1024, Ordering::SeqCst);
        files.reject_chunks_next.store(1, Ordering::SeqCst);
        let file = bytes_file("movie.mkv", large());
        let queued = f
            .client
            .send_files(conversation, vec![file], "")
            .await
            .unwrap();
        let id = queued.client_msg_id;
        let Event::SendFailed { error, .. } = f
            .event(|event| matches!(event, Event::SendFailed { client_msg_id, .. } if *client_msg_id == id))
            .await
        else {
            unreachable!();
        };
        assert_eq!(error.code(), "quota_exceeded");
        let files = &f.gateway.attachments.files;
        until_count("the session is deleted", &files.aborts, 1).await;
        assert_eq!(files.sessions.load(Ordering::SeqCst), 1);
        assert_eq!(files.files.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_retryable_refusal_keeps_the_session_and_the_next_attempt_resumes_it() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let files = &f.gateway.attachments.files;
        files.chunk_size.store(4 * 1024 * 1024, Ordering::SeqCst);
        files.forbid_chunks_next.store(1000, Ordering::SeqCst);
        let file = bytes_file("movie.mkv", large());
        let queued = f
            .client
            .send_files(conversation, vec![file], "")
            .await
            .unwrap();
        until_count("a refused chunk", &files.chunks, 2).await;
        files.forbid_chunks_next.store(0, Ordering::SeqCst);
        f.sent(&queued).await;
        let files = &f.gateway.attachments.files;
        assert_eq!(files.aborts.load(Ordering::SeqCst), 0, "nothing is deleted");
        assert_eq!(
            files.sessions.load(Ordering::SeqCst),
            1,
            "the session was resumed"
        );
        assert_eq!(files.files.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cancelling_a_message_deletes_the_session_its_upload_left_open() {
        let f = Auto::start().await;
        let conversation = f.conversation().await;
        let files = &f.gateway.attachments.files;
        files.chunk_size.store(4 * 1024 * 1024, Ordering::SeqCst);
        files.fail_chunks_next.store(1000, Ordering::SeqCst);
        let file = bytes_file("movie.mkv", large());
        let queued = f
            .client
            .send_files(conversation, vec![file], "")
            .await
            .unwrap();
        until_count("an attempt that ends", &files.chunks, 6).await;
        let cancelled = f.client.cancel(conversation, queued.client_msg_id).unwrap();
        assert!(cancelled);
        until_count("the session is deleted", &files.aborts, 1).await;
        assert_eq!(files.files.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_file_that_changed_size_fails_the_send_and_deletes_the_session() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let directory = scratch_directory();
        let path = directory.join("movie.mkv");
        std::fs::write(&path, large()).unwrap();
        let files = &f.gateway.attachments.files;
        files.chunk_size.store(4 * 1024 * 1024, Ordering::SeqCst);
        files.fail_chunks_next.store(1000, Ordering::SeqCst);
        let file = OutgoingFile {
            name: "movie.mkv".to_owned(),
            source: FileSource::Path(path.clone()),
        };
        let queued = f
            .client
            .send_files(conversation, vec![file], "")
            .await
            .unwrap();
        until_count("an attempt that ends", &files.chunks, 6).await;
        std::fs::write(&path, pattern(9 * 1024 * 1024 + 124)).unwrap();
        let id = queued.client_msg_id;
        let Event::SendFailed { error, .. } = f
            .event(|event| matches!(event, Event::SendFailed { client_msg_id, .. } if *client_msg_id == id))
            .await
        else {
            unreachable!();
        };
        assert_eq!(error.code(), "file_unreadable");
        let files = &f.gateway.attachments.files;
        until_count("the session is deleted", &files.aborts, 1).await;
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
