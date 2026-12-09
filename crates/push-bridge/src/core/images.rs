//! Images (spec 2026-12-09 image attachments §5): the owner's images to the backend, and
//! the backend's `send_image` to the owner. Logs carry counts and codes only: never an
//! image's bytes, a caption or a path.

use push_sdk::{AttachmentInfo, ClientMsgId, MessageId};

use super::{Core, Input, Internal};
use crate::actions::{ActionCode, ActionResult};
use crate::backend::PromptImage;
use crate::images::{self, ImageError, MAX_IMAGE_BYTES, MAX_INBOUND_IMAGES};
use crate::messenger::Messenger;

impl<M: Messenger> Core<M> {
    /// An owner's message with images: never a command or a card's answer, whatever its
    /// caption. A backend that takes images gets them once downloaded and checked (in
    /// the background, then as any text: a prompt, a steer or queued); any other backend
    /// gets the caption and a note, and nothing is downloaded.
    pub(super) async fn owner_images(&mut self, message: push_sdk::Message) {
        let caption = message.body.unwrap_or_default();
        let count = message.attachments.len();
        let time = self.clock.now_ms();
        self.control
            .record(|ring| ring.owner_text(time, &images::peek_text(count, &caption)));
        tracing::info!(event = "owner_images", count);
        if !self.backend.accepts_images() {
            let text = images::with_note(&caption, &images::not_shown(count));
            return self.deliver(text.into(), 0).await;
        }
        let messenger = self.messenger.clone();
        let internal = self.internal.clone();
        let (id, attachments) = (message.message_id, message.attachments);
        tokio::spawn(async move {
            let input = download(messenger.as_ref(), id, attachments, caption).await;
            let _ = internal.send(Internal::Downloaded { input });
        });
    }

    /// The backend's image was queued as message `id`: it shows in the peek.
    pub(super) fn image_sent(&self, id: ClientMsgId, caption: &str) -> ActionResult {
        let time = self.clock.now_ms();
        self.control
            .record(|ring| ring.agent_text(time, Some(id), &images::peek_text(1, caption)));
        ActionResult::done("the image was sent to the owner")
            .with_conversation(self.conversation.to_string())
    }
}

/// The owner's images, downloaded and checked: at most [`MAX_INBOUND_IMAGES`], each at
/// most [`MAX_IMAGE_BYTES`] and a PNG, JPEG, WebP or GIF by its content (the type sent on
/// is the one sniffed). The caption carries a note for those refused or not loaded.
async fn download<M: Messenger + ?Sized>(
    messenger: &M,
    message: Option<MessageId>,
    attachments: Vec<AttachmentInfo>,
    caption: String,
) -> Input {
    let mut images = Vec::new();
    let (mut failed, mut refused) = (0, 0);
    for (index, attachment) in attachments.into_iter().enumerate() {
        if index >= MAX_INBOUND_IMAGES || attachment.size > MAX_IMAGE_BYTES as u64 {
            refused += 1;
            continue;
        }
        let Some(message) = message else {
            failed += 1;
            continue;
        };
        match messenger.download_attachment(message, attachment.id).await {
            Ok(bytes) => match images::sniffed(&bytes) {
                Some(media_type) => images.push(PromptImage {
                    media_type: media_type.to_owned(),
                    bytes,
                }),
                None => refused += 1,
            },
            Err(error) => {
                tracing::warn!(event = "image_download_failed", code = error.code());
                failed += 1;
            }
        }
    }
    if failed + refused > 0 {
        tracing::info!(event = "owner_images_dropped", failed, refused);
    }
    let mut text = caption;
    if failed > 0 {
        text = images::with_note(&text, &images::not_loaded(failed));
    }
    if refused > 0 {
        text = images::with_note(&text, &images::refused(refused));
    }
    Input { text, images }
}

/// `send_image`'s refusal of a file.
pub(super) fn image_refused(error: &ImageError) -> ActionResult {
    let code = match error {
        ImageError::OutsideRoots => ActionCode::NotAllowed,
        ImageError::NotFound => ActionCode::NotFound,
        _ => ActionCode::Failed,
    };
    ActionResult::new(code, error.to_string())
}
