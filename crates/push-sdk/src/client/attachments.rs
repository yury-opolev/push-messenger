//! Image attachments (docs/attachments.md): messages with images are queued with their
//! images and sent once the outbox has uploaded them; full images come through
//! short-lived links.

use push_domain::{AttachmentId, ClientMsgId, ConversationId, MessageId, validate_text};
use push_proto::v1::{AttachmentLink as LinkRequest, request, response};

use super::requests::unexpected;
use super::{Client, blocking};
use crate::SdkError;
use crate::attachments::{AttachmentLink, ImageUpload, check_images};
use crate::connection::unix_ms;
use crate::engine::attachments_not_available;
use crate::model::{Event, Message};
use crate::store::bytes;

impl Client {
    /// The server's maximum bytes per image on the current connection. Unknown offline,
    /// on older servers, or without the server's attachment capability (regardless of
    /// whether this app opted in).
    pub fn attachment_max_bytes(&self) -> Option<u64> {
        let limit = self
            .inner
            .shared
            .attachment_max_bytes
            .load(std::sync::atomic::Ordering::SeqCst);
        (limit != 0).then_some(limit)
    }

    /// Queues a text message carrying 1 to 4 images (spec 2026-12-09 §4): checked first
    /// (PNG, JPEG, WebP or GIF, at most [`Self::attachment_max_bytes`] each, falling back
    /// to [`crate::MAX_IMAGE_BYTES`] while unknown; the caption may
    /// be empty), then stored in the outbox with the images in one transaction. Once
    /// connected to a server that takes attachments, the outbox uploads each image,
    /// recording every finished upload (a restart never uploads one again), then sends
    /// the message; it is stored once, whatever is retried. A server without attachments
    /// fails it with `not_available` ([`Event::SendFailed`]), as does an image the server
    /// refuses (`too_large`, `unsupported_type`, `too_many_pixels`, …). The local echo is
    /// returned and reported as [`Event::MessageAdded`]; its `attachments` come with the
    /// server's delivery of it. Without [`crate::Config::attachments`] it fails at once
    /// with `not_available`, queuing and uploading nothing.
    pub async fn send_images(
        &self,
        conversation: ConversationId,
        images: Vec<ImageUpload>,
        caption: &str,
    ) -> Result<Message, SdkError> {
        if !self.inner.attachments_enabled {
            return Err(attachments_not_available());
        }
        check_images(
            &images,
            self.attachment_max_bytes()
                .unwrap_or(crate::MAX_IMAGE_BYTES as u64),
        )?;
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
                    store.queue_images(
                        conversation,
                        ClientMsgId::new(),
                        &caption,
                        &images,
                        unix_ms() * 1000,
                    )
                })
                .await
            })
            .await?;
        self.inner.shared.emit(Event::MessageAdded(message.clone()));
        self.wake();
        Ok(message)
    }

    /// A short-lived link to the full image of `attachment` on `message` (one the user
    /// can read), as an absolute URL on the gateway's origin. Anyone holding it can fetch
    /// the image until it expires (5 minutes by default): never log or share it. Ask
    /// again once it expired or a download answers 403.
    pub async fn attachment_link(
        &self,
        message: MessageId,
        attachment: AttachmentId,
    ) -> Result<AttachmentLink, SdkError> {
        let body = request::Body::AttachmentLink(LinkRequest {
            message_id: bytes(message.0),
            attachment_id: bytes(attachment.0),
        });
        let response::Body::AttachmentLink(link) = self.request(body).await? else {
            return Err(unexpected());
        };
        if !link.url.starts_with('/') {
            return Err(unexpected());
        }
        Ok(AttachmentLink {
            url: self.inner.attachments.absolute(&link.url),
            expires_at: link.expires_at,
        })
    }

    /// The full image of `attachment` on `message`: through a new link, renewed once if
    /// the download is refused with 403 (the link expired, or the key that signed it was
    /// rotated). When the store holds the attachment's metadata, the bytes must match its
    /// size and SHA-256. A 404 (`not_found`) means the image is gone: its message was
    /// deleted.
    pub async fn download_attachment(
        &self,
        message: MessageId,
        attachment: AttachmentId,
    ) -> Result<Vec<u8>, SdkError> {
        let known = self.inner.shared.store().attachment(message, attachment)?;
        let mut renewed = false;
        loop {
            let link = self.attachment_link(message, attachment).await?;
            let api = self.inner.attachments.clone();
            let max = known.as_ref().map(|known| known.size);
            let fetched = self
                .run(async move { Ok(api.download(&link.url, max).await) })
                .await?;
            match fetched {
                Ok(image) => {
                    if let Some(known) = &known {
                        use sha2::Digest;
                        if sha2::Sha256::digest(&image).as_slice() != known.sha256.as_slice() {
                            return Err(SdkError::Network(
                                "the image does not match its SHA-256".to_owned(),
                            ));
                        }
                    }
                    return Ok(image);
                }
                Err(failure) if failure.status() == Some(403) && !renewed => renewed = true,
                Err(failure) => return Err(failure.into_error()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use push_domain::{ConversationId, UserId};
    use uuid::Uuid;

    use crate::attachments::{ImageUpload, MAX_IMAGE_BYTES};
    use crate::model::{Event, Message, MessageKind, MessageStatus};
    use crate::testing::{AutoGateway, FAKE_THUMBNAIL, FakeAuth};
    use crate::{Client, Config, Events, MemorySecretStore, Platform, SdkError};

    const WITHIN: Duration = Duration::from_secs(10);

    fn png(marker: u8) -> ImageUpload {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend(std::iter::repeat_n(marker, 64));
        ImageUpload {
            bytes,
            media_type: "image/png".to_owned(),
        }
    }

    /// A signed-in client of [`AutoGateway`], on a database that outlives it.
    struct Auto {
        client: Client,
        events: Events,
        auth: FakeAuth,
        gateway: AutoGateway,
        secrets: Arc<MemorySecretStore>,
        database: String,
        _keep: rusqlite::Connection,
    }

    impl Auto {
        async fn start() -> Self {
            let auth = FakeAuth::start().await;
            let gateway = AutoGateway::start(auth.identity.clone()).await;
            let database = format!("file:images-{}?mode=memory&cache=shared", Uuid::now_v7());
            let keep = rusqlite::Connection::open(&database).unwrap();
            let secrets = Arc::new(MemorySecretStore::new());
            let (client, events) = Self::open(&auth, &gateway, &database, &secrets);
            client
                .sign_in("a@example.com", "password", "phone", Platform::Ios)
                .await
                .unwrap();
            Self {
                client,
                events,
                auth,
                gateway,
                secrets,
                database,
                _keep: keep,
            }
        }

        fn open(
            auth: &FakeAuth,
            gateway: &AutoGateway,
            database: &str,
            secrets: &Arc<MemorySecretStore>,
        ) -> (Client, Events) {
            Self::open_with(auth, gateway, database, secrets, true)
        }

        fn open_with(
            auth: &FakeAuth,
            gateway: &AutoGateway,
            database: &str,
            secrets: &Arc<MemorySecretStore>,
            attachments: bool,
        ) -> (Client, Events) {
            let config = Config {
                request_timeout: Duration::from_secs(5),
                attachments,
                ..Config::new(&auth.url, &gateway.url, database)
            };
            Client::open(config, secrets.clone()).unwrap()
        }

        /// Drops the client as a crash would, and opens it again on the same database.
        fn restart(&mut self) {
            let (client, events) =
                Self::open(&self.auth, &self.gateway, &self.database, &self.secrets);
            drop(std::mem::replace(&mut self.client, client));
            self.events = events;
        }

        /// Connects and opens a direct conversation with someone.
        async fn conversation(&self) -> ConversationId {
            self.client.connect().unwrap();
            self.client.open_direct(UserId::new()).await.unwrap().id
        }

        async fn event(&mut self, wanted: impl Fn(&Event) -> bool) -> Event {
            loop {
                let event = tokio::time::timeout(WITHIN, self.events.next())
                    .await
                    .expect("the event within 10 s")
                    .expect("the client is open");
                if wanted(&event) {
                    return event;
                }
            }
        }

        async fn sent(&mut self, queued: &Message) -> Message {
            let id = queued.client_msg_id;
            match self
                .event(
                    |event| matches!(event, Event::MessageSent(sent) if sent.client_msg_id == id),
                )
                .await
            {
                Event::MessageSent(sent) => sent,
                _ => unreachable!(),
            }
        }
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = tokio::time::Instant::now() + WITHIN;
        while !done() {
            assert!(tokio::time::Instant::now() < deadline, "{what} within 10 s");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn invalid<T: std::fmt::Debug>(result: Result<T, SdkError>) -> bool {
        matches!(result, Err(SdkError::Invalid(_)))
    }

    #[tokio::test]
    async fn images_are_checked_before_anything_is_queued() {
        let f = Auto::start().await;
        let conversation = f.conversation().await;
        let send = |images: Vec<ImageUpload>, caption: &'static str| {
            let client = f.client.clone();
            async move { client.send_images(conversation, images, caption).await }
        };
        assert!(invalid(send(Vec::new(), "none").await));
        assert!(invalid(send((0..5).map(png).collect(), "five").await));
        let svg = ImageUpload {
            bytes: b"<svg/>".to_vec(),
            media_type: "image/svg+xml".to_owned(),
        };
        assert!(invalid(send(vec![svg], "").await));
        let huge = ImageUpload {
            bytes: vec![0; MAX_IMAGE_BYTES + 1],
            media_type: "image/jpeg".to_owned(),
        };
        assert!(invalid(send(vec![huge], "").await));
        let empty = ImageUpload {
            bytes: Vec::new(),
            media_type: "image/gif".to_owned(),
        };
        assert!(invalid(send(vec![empty], "").await));
        assert!(invalid(
            f.client
                .send_images(ConversationId::new(), vec![png(1)], "")
                .await
        ));
        assert!(
            f.client
                .messages(conversation, None, 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(f.gateway.attachments.uploads.load(Ordering::SeqCst), 0);

        // Four images of the four types, no caption: queued.
        let four = ["image/png", "image/jpeg", "image/webp", "image/gif"]
            .into_iter()
            .enumerate()
            .map(|(n, media_type)| ImageUpload {
                media_type: media_type.to_owned(),
                ..png(u8::try_from(n).unwrap())
            })
            .collect();
        let queued = send(four, "").await.unwrap();
        assert_eq!(
            (queued.kind, queued.body.as_deref(), queued.status),
            (MessageKind::Text, Some(""), MessageStatus::Pending)
        );
    }

    #[tokio::test]
    async fn images_are_uploaded_then_sent_and_come_back_with_thumbnails() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let images = vec![png(1), png(2)];
        let queued = f
            .client
            .send_images(conversation, images.clone(), "look")
            .await
            .unwrap();
        f.sent(&queued).await;
        assert_eq!(f.gateway.attachments.uploads.load(Ordering::SeqCst), 2);
        assert_eq!(f.gateway.stored_sends(), 1);

        // The peer's echo carries the same images, with their thumbnails.
        let me = f.auth.user;
        let Event::MessageAdded(echo) = f
            .event(|event| matches!(event, Event::MessageAdded(m) if m.sender_id != me))
            .await
        else {
            unreachable!();
        };
        assert_eq!(echo.body.as_deref(), Some("look"));
        assert_eq!(echo.attachments.len(), 2);
        assert_eq!(echo.attachments[0].thumbnail, FAKE_THUMBNAIL);
        assert_eq!(echo.attachments[1].media_type, "image/png");
        assert_eq!(echo.attachments[1].size, images[1].bytes.len() as u64);
        assert_eq!(echo.attachments[0].sha256.len(), 32);

        // The user's own message gets them from its delivery.
        until("the own message's attachments", || {
            f.client
                .messages(conversation, None, 10)
                .unwrap()
                .iter()
                .any(|m| m.client_msg_id == queued.client_msg_id && m.attachments.len() == 2)
        })
        .await;
    }

    #[tokio::test]
    async fn an_upload_finished_before_a_restart_is_never_repeated() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        f.gateway
            .attachments
            .lose_sends_next
            .store(1, Ordering::SeqCst);
        let queued = f
            .client
            .send_images(conversation, vec![png(1), png(2)], "")
            .await
            .unwrap();
        until("the lost send", || {
            f.gateway.attachments.lose_sends_next.load(Ordering::SeqCst) == 0
        })
        .await;
        assert_eq!(f.gateway.attachments.uploads.load(Ordering::SeqCst), 2);

        f.restart();
        f.client.connect().unwrap();
        f.sent(&queued).await;
        assert_eq!(f.gateway.attachments.uploads.load(Ordering::SeqCst), 2);
        assert_eq!(f.gateway.stored_sends(), 1);
    }

    #[tokio::test]
    async fn a_send_acknowledged_after_a_crash_is_stored_once() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        f.gateway
            .attachments
            .drop_acks_next
            .store(1, Ordering::SeqCst);
        let queued = f
            .client
            .send_images(conversation, vec![png(1)], "once")
            .await
            .unwrap();
        until("the stored send", || f.gateway.stored_sends() == 1).await;

        f.restart();
        f.client.connect().unwrap();
        f.sent(&queued).await;
        assert_eq!(f.gateway.stored_sends(), 1);
        assert_eq!(f.gateway.attachments.uploads.load(Ordering::SeqCst), 1);
        let held = f.client.messages(conversation, None, 10).unwrap();
        assert_eq!(
            held.iter().filter(|m| m.sender_id == f.auth.user).count(),
            1
        );
    }

    #[tokio::test]
    async fn only_repairable_attachment_refusals_reupload_with_the_same_id() {
        use push_proto::v1::ErrorCode;
        for (code, diagnostic, repair) in [
            (35, "diagnostic wording may change", true),
            (2, "expired", true),
            (2, "unknown attachment", true),
            (2, "expired or unknown attachment", true),
            (2, "invalid input: expired", true),
            (2, "invalid input: unknown attachment", true),
            (2, "invalid input: expired or unknown attachment", true),
            (2, "invalid input: not your upload", false),
            (2, "invalid input: already used", false),
            (2, "not your upload", false),
            (2, "already used", false),
            (2, "unrelated invalid field", false),
        ] {
            let mut f = Auto::start().await;
            let conversation = f.conversation().await;
            f.gateway
                .attachments
                .send_failures
                .lock()
                .unwrap()
                .push_back((
                    ErrorCode::try_from(code).unwrap_or_default(),
                    diagnostic.to_owned(),
                ));
            let queued = f
                .client
                .send_images(conversation, vec![png(1)], "")
                .await
                .unwrap();
            if repair {
                f.sent(&queued).await;
                assert_eq!(f.gateway.stored_sends(), 1);
                assert_eq!(f.gateway.attachments.uploads.load(Ordering::SeqCst), 2);
            } else {
                let id = queued.client_msg_id;
                f.event(|event| matches!(event, Event::SendFailed { client_msg_id, .. } if *client_msg_id == id)).await;
                assert_eq!(f.gateway.stored_sends(), 0);
                assert_eq!(f.gateway.attachments.uploads.load(Ordering::SeqCst), 1);
            }
        }
    }

    #[tokio::test]
    async fn an_expired_upload_is_uploaded_again_and_sent_once() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        f.gateway
            .attachments
            .expire_sends_next
            .store(1, Ordering::SeqCst);
        let queued = f
            .client
            .send_images(conversation, vec![png(1)], "")
            .await
            .unwrap();
        f.sent(&queued).await;
        assert_eq!(f.gateway.attachments.uploads.load(Ordering::SeqCst), 2);
        assert_eq!(f.gateway.stored_sends(), 1);
    }

    #[tokio::test]
    async fn uploads_are_retried_while_unavailable_and_a_refused_image_fails_the_message() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        f.gateway
            .attachments
            .upload_failures
            .lock()
            .unwrap()
            .extend([
                (503, "unavailable".to_owned()),
                (429, "rate_limited".to_owned()),
            ]);
        let queued = f
            .client
            .send_images(conversation, vec![png(1)], "")
            .await
            .unwrap();
        f.sent(&queued).await;
        assert_eq!(f.gateway.attachments.uploads.load(Ordering::SeqCst), 1);

        f.gateway
            .attachments
            .upload_failures
            .lock()
            .unwrap()
            .push_back((415, "unsupported_type".to_owned()));
        let refused = f
            .client
            .send_images(conversation, vec![png(2)], "")
            .await
            .unwrap();
        let id = refused.client_msg_id;
        let Event::SendFailed { error, .. } = f
            .event(|event| matches!(event, Event::SendFailed { client_msg_id, .. } if *client_msg_id == id))
            .await
        else {
            unreachable!();
        };
        assert_eq!(error.code(), "unsupported_type");
        assert!(!error.is_retryable());
        let held = f.client.messages(conversation, None, 10).unwrap();
        assert!(
            held.iter().all(|m| m.client_msg_id != id),
            "the echo is gone"
        );
        assert_eq!(f.gateway.stored_sends(), 1);
    }

    #[tokio::test]
    async fn without_attachments_on_the_server_the_message_fails_without_uploading() {
        let mut f = Auto::start().await;
        f.gateway.attachments.disabled.store(true, Ordering::SeqCst);
        let conversation = f.conversation().await;
        let queued = f
            .client
            .send_images(conversation, vec![png(1)], "")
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
        assert_eq!(f.gateway.attachments.uploads.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn without_opting_in_sending_images_fails_at_once_without_uploading() {
        let f = Auto::start().await;
        let elsewhere = format!("file:images-{}?mode=memory&cache=shared", Uuid::now_v7());
        let (client, _events) = Auto::open_with(&f.auth, &f.gateway, &elsewhere, &f.secrets, false);
        client.connect().unwrap();
        let conversation = client.open_direct(UserId::new()).await.unwrap().id;
        let error = client
            .send_images(conversation, vec![png(1)], "")
            .await
            .unwrap_err();
        assert_eq!(error.code(), "not_available");
        assert!(!error.is_retryable());
        assert!(client.messages(conversation, None, 10).unwrap().is_empty());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(f.gateway.attachments.uploads.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn an_upload_refused_as_token_expired_refreshes_once_and_stores_one_upload() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let refreshes = f.auth.refreshes.load(Ordering::SeqCst);
        f.gateway
            .attachments
            .upload_failures
            .lock()
            .unwrap()
            .push_back((401, "token_expired".to_owned()));
        let queued = f
            .client
            .send_images(conversation, vec![png(1)], "")
            .await
            .unwrap();
        f.sent(&queued).await;
        assert_eq!(f.auth.refreshes.load(Ordering::SeqCst), refreshes + 1);
        assert_eq!(f.gateway.attachments.uploads.load(Ordering::SeqCst), 1);
        assert_eq!(f.gateway.stored_sends(), 1);
    }

    #[tokio::test]
    async fn a_download_that_does_not_match_its_sha256_is_refused() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let queued = f
            .client
            .send_images(conversation, vec![png(3)], "")
            .await
            .unwrap();
        let message = f.sent(&queued).await.message_id.unwrap();
        until("the own message's attachments", || {
            f.client
                .messages(conversation, None, 10)
                .unwrap()
                .iter()
                .any(|m| m.message_id == Some(message) && !m.attachments.is_empty())
        })
        .await;
        let attachment = f
            .client
            .messages(conversation, None, 10)
            .unwrap()
            .into_iter()
            .find(|m| m.message_id == Some(message))
            .unwrap()
            .attachments[0]
            .id;

        f.gateway
            .attachments
            .corrupt_downloads_next
            .store(1, Ordering::SeqCst);
        let refused = f
            .client
            .download_attachment(message, attachment)
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("SHA-256"), "{refused}");
        assert_eq!(
            f.gateway
                .attachments
                .corrupt_downloads_next
                .load(Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn history_brings_attachments_and_the_store_keeps_them() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let queued = f
            .client
            .send_images(conversation, vec![png(7)], "kept")
            .await
            .unwrap();
        f.sent(&queued).await;
        let me = f.auth.user;
        f.event(|event| matches!(event, Event::MessageAdded(m) if m.sender_id != me))
            .await;

        // Another device of the user's, with an empty database.
        let elsewhere = format!("file:images-{}?mode=memory&cache=shared", Uuid::now_v7());
        let (other, _events) = Auto::open(&f.auth, &f.gateway, &elsewhere, &f.secrets);
        other.connect().unwrap();
        let history = other.fetch_history(conversation, None, 50).await.unwrap();
        assert_eq!(history.len(), 2);
        for message in &history {
            assert_eq!(message.attachments.len(), 1, "{message:?}");
            assert_eq!(message.attachments[0].thumbnail, FAKE_THUMBNAIL);
            assert_eq!(
                (message.attachments[0].width, message.attachments[0].height),
                (1, 1)
            );
        }
        drop(other);

        f.restart();
        let held = f.client.messages(conversation, None, 10).unwrap();
        assert_eq!(held.len(), 2);
        assert!(
            held.iter()
                .all(|m| m.attachments.len() == 1 && m.attachments[0].thumbnail == FAKE_THUMBNAIL)
        );
    }

    #[tokio::test]
    async fn an_image_downloads_through_an_absolute_link_renewed_once_on_403() {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let image = png(9);
        let queued = f
            .client
            .send_images(conversation, vec![image.clone()], "")
            .await
            .unwrap();
        let sent = f.sent(&queued).await;
        let message = sent.message_id.unwrap();
        until("the own message's attachments", || {
            f.client
                .messages(conversation, None, 10)
                .unwrap()
                .iter()
                .any(|m| m.message_id == Some(message) && !m.attachments.is_empty())
        })
        .await;
        let held = f.client.messages(conversation, None, 10).unwrap();
        let attachment = held
            .iter()
            .find(|m| m.message_id == Some(message))
            .unwrap()
            .attachments[0]
            .id;

        let link = f.client.attachment_link(message, attachment).await.unwrap();
        let origin = f
            .gateway
            .url
            .replace("ws://", "http://")
            .replace("/v1/socket", "");
        assert!(
            link.url
                .starts_with(&format!("{origin}/v1/attachments/{attachment}?")),
            "{}",
            link.url
        );
        assert!(link.expires_at > 0);
        assert!(
            !format!("{link:?}").contains("sig="),
            "Debug hides the link"
        );

        assert_eq!(
            f.client
                .download_attachment(message, attachment)
                .await
                .unwrap(),
            image.bytes
        );
        let links = f.gateway.attachments.links.load(Ordering::SeqCst);
        f.gateway
            .attachments
            .forbid_downloads_next
            .store(1, Ordering::SeqCst);
        assert_eq!(
            f.client
                .download_attachment(message, attachment)
                .await
                .unwrap(),
            image.bytes
        );
        assert_eq!(
            f.gateway.attachments.links.load(Ordering::SeqCst),
            links + 2
        );

        f.gateway
            .attachments
            .forbid_downloads_next
            .store(2, Ordering::SeqCst);
        let refused = f
            .client
            .download_attachment(message, attachment)
            .await
            .unwrap_err();
        assert_eq!(refused.code(), "forbidden");
        assert_eq!(f.gateway.attachments.downloads.load(Ordering::SeqCst), 2);
    }
}
