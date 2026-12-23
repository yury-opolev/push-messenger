//! Images (spec 2026-12-09 image attachments §5): the owner's images to the backend, and
//! the backend's `send_image` to the owner. Logs carry counts and codes only: never an
//! image's bytes, a caption or a path.

use std::collections::VecDeque;
use std::time::Duration;

use push_sdk::{AttachmentInfo, ClientMsgId};

use super::acting::Acted;
use super::{Core, Input, Internal};
use crate::actions::{ActionCode, ActionResult};
use crate::backend::PromptImage;
use crate::files::receive::{Incoming, Refused, Timing, await_scan};
use crate::images::{self, ImageError, MAX_IMAGE_BYTES, MAX_INBOUND_IMAGES, MAX_QUEUED_IMAGES};
use crate::messenger::Messenger;

/// The longest the owner's images of one message may take to download, besides the wait for
/// their scan: the owner's later messages wait for them.
const DOWNLOAD_TIME: Duration = Duration::from_secs(90);

/// The whole deadline: the download time and the longest wait for a scan.
fn download_deadline() -> Duration {
    DOWNLOAD_TIME + Timing::default().scan_wait
}

/// An owner's message on its way to the agent ([`Core::arriving`]).
pub(super) enum Arriving {
    /// Its images are downloading (download `id`, at most `images` of them).
    Downloading {
        id: u64,
        images: usize,
    },
    Ready(Input),
    /// Holds back the ones before it until the one after it is ready: they are of one
    /// message.
    Joint,
}

impl Arriving {
    /// The images it holds or may hold.
    fn images(&self) -> usize {
        match self {
            Self::Downloading { images, .. } => *images,
            Self::Ready(input) => input.images.len(),
            Self::Joint => 0,
        }
    }

    fn input(self) -> Option<Input> {
        match self {
            Self::Ready(input) => Some(input),
            _ => None,
        }
    }
}

/// How many at the front can go on: all until one that is downloading, but never the first
/// part of a message without the rest.
fn ready_count(arriving: &VecDeque<Arriving>) -> usize {
    let is_loading = |slot: &Arriving| matches!(slot, Arriving::Downloading { .. });
    let count = arriving.iter().position(is_loading);
    let mut count = count.unwrap_or(arriving.len());
    while count > 0 && matches!(arriving[count - 1], Arriving::Joint) {
        count -= 2;
    }
    count
}

/// `inputs` as one: their texts (those that have one) as paragraphs, their images (at most
/// [`MAX_QUEUED_IMAGES`]) in order.
pub(super) fn merged(inputs: Vec<Input>) -> Input {
    let text = inputs
        .iter()
        .map(|input| input.text.as_str())
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let seqs = inputs.iter().flat_map(|input| input.seqs.clone()).collect();
    let images = inputs
        .into_iter()
        .flat_map(|input| input.images)
        .take(MAX_QUEUED_IMAGES)
        .collect();
    Input { text, images, seqs }
}

impl<M: Messenger> Core<M> {
    /// An owner's message with images: never a command or a card's answer, whatever its
    /// caption. A backend that takes images gets them once downloaded and checked (in
    /// the background, for at most [`download_deadline`]; the owner's later messages wait
    /// for it, so they reach the backend in order; beyond [`MAX_QUEUED_IMAGES`] waiting,
    /// a message's images are dropped), then as any text: a prompt, a steer or queued. Any other backend
    /// gets the caption and a note, and nothing is downloaded.
    pub(super) async fn owner_images(&mut self, message: push_sdk::Message) {
        let seqs: Vec<i64> = message.seq.into_iter().collect();
        let caption = message.body.unwrap_or_default();
        let count = message.attachments.len();
        let time = self.clock.now_ms();
        self.control
            .record(|ring| ring.owner_text(time, &images::peek_text(count, &caption)));
        tracing::info!(event = "owner_images", count);
        if !self.backend.accepts_images() {
            let text = images::with_note(&caption, &images::not_shown(count));
            let images = Vec::new();
            return self.send_input(Input { text, images, seqs }).await;
        }
        let waiting: usize = self.arriving.iter().map(Arriving::images).sum();
        if waiting + count.min(MAX_INBOUND_IMAGES) > MAX_QUEUED_IMAGES {
            tracing::info!(event = "arriving_images_dropped", count);
            self.reply(&images::too_many_waiting(count, &self.name));
            if caption.trim().is_empty() {
                return self.owner_read(&seqs);
            }
            let text = images::with_note(&caption, &images::dropped(count));
            let images = Vec::new();
            return self.send_input(Input { text, images, seqs }).await;
        }
        let messenger = self.messenger.clone();
        let internal = self.internal.clone();
        let max_bytes = self.backend.max_image_bytes();
        let id = self.next_download;
        self.next_download += 1;
        self.arriving.push_back(Arriving::Downloading {
            id,
            images: count.min(MAX_INBOUND_IMAGES),
        });
        let incoming = Incoming {
            message: message.message_id,
            conversation: message.conversation_id,
            seq: message.seq,
            files: message.attachments,
        };
        tokio::spawn(async move {
            let fallback = images::with_note(&caption, &images::not_loaded(count));
            let download = download(messenger.as_ref(), incoming, caption, max_bytes);
            let input = match tokio::time::timeout(download_deadline(), download).await {
                Ok(input) => input,
                Err(_) => {
                    tracing::warn!(event = "image_download_timed_out", count);
                    fallback.into()
                }
            };
            let input = Input { seqs, ..input };
            let _ = internal.send(Internal::Downloaded { id, input });
        });
    }

    /// `send_image`: the image at `path` is loaded and queued in the owner's chat in a
    /// task; `noted` is the action's note and the way its result goes back.
    pub(super) fn send_image(
        &self,
        path: String,
        caption: Option<String>,
        (note, reply): (
            crate::trail::ActionNote,
            tokio::sync::oneshot::Sender<ActionResult>,
        ),
    ) {
        let (folder, roots) = (self.folder.clone(), self.options.roots.clone());
        let messenger = self.messenger.clone();
        let internal = self.internal.clone();
        let conversation = self.conversation;
        tokio::spawn(async move {
            let caption = caption.unwrap_or_default();
            let loaded =
                tokio::task::spawn_blocking(move || images::load(&path, &folder, &roots)).await;
            let acted = match loaded {
                Ok(Ok((_, image))) => {
                    match messenger
                        .send_images(conversation, vec![image], &caption)
                        .await
                    {
                        Ok(id) => Acted::ImageSent { id, caption },
                        Err(error) => Acted::Finished(ActionResult::from_sdk(&error)),
                    }
                }
                Ok(Err(error)) => Acted::Finished(image_refused(&error)),
                Err(_) => Acted::Finished(ActionResult::failed("the file cannot be read")),
            };
            let _ = internal.send(Internal::Acted { note, reply, acted });
        });
    }

    /// `input` for the agent: at once, or after the owner's messages ahead of it whose
    /// images are still downloading.
    pub(super) async fn send_input(&mut self, input: Input) {
        if self.arriving.is_empty() {
            self.deliver(input, 0).await;
        } else {
            self.arriving.push_back(Arriving::Ready(input));
        }
    }

    /// Download `id` is done: it and whatever was waiting for it go on, in order, as one
    /// input (delivered back to back, an idle agent could take them in either order).
    pub(super) async fn downloaded(&mut self, id: u64, input: Input) {
        let slot = self
            .arriving
            .iter_mut()
            .find(|slot| matches!(slot, Arriving::Downloading { id: slot, .. } if *slot == id));
        match slot {
            Some(slot) => *slot = Arriving::Ready(input),
            None => return self.deliver(input, 0).await,
        }
        let ready: Vec<Input> = self
            .arriving
            .drain(..ready_count(&self.arriving))
            .filter_map(Arriving::input)
            .collect();
        if !ready.is_empty() {
            self.deliver(merged(ready), 0).await;
        }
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

/// What came of one of the owner's images.
enum Fetched {
    Image(PromptImage),
    Failed,
    Refused,
    Blocked,
}

/// The counts of what was not loaded, for the caption's notes.
#[derive(Default)]
struct Dropped {
    failed: usize,
    refused: usize,
    blocked: usize,
}

/// The owner's images, downloaded and checked: at most [`MAX_INBOUND_IMAGES`], each at
/// most `max_bytes` (the backend's limit, never above [`MAX_IMAGE_BYTES`]) and a PNG,
/// JPEG, WebP or GIF by its content (the type sent on is the one sniffed). An image the
/// server says is larger is not downloaded; one the server's scan has not cleared yet is
/// waited for (see [`await_scan`]) and one it blocked is skipped. The caption carries a
/// note for those refused, blocked or not loaded.
async fn download<M: Messenger + ?Sized>(
    messenger: &M,
    incoming: Incoming,
    caption: String,
    max_bytes: usize,
) -> Input {
    let max_bytes = max_bytes.min(MAX_IMAGE_BYTES);
    let mut images = Vec::new();
    let mut dropped = Dropped::default();
    for (index, attachment) in incoming.files.iter().enumerate() {
        if index >= MAX_INBOUND_IMAGES {
            dropped.refused += 1;
            continue;
        }
        match fetch(messenger, &incoming, attachment, max_bytes).await {
            Fetched::Image(image) => images.push(image),
            Fetched::Failed => dropped.failed += 1,
            Fetched::Refused => dropped.refused += 1,
            Fetched::Blocked => dropped.blocked += 1,
        }
    }
    let text = with_notes(caption, &dropped, max_bytes);
    Input {
        images,
        ..text.into()
    }
}

async fn fetch<M: Messenger + ?Sized>(
    messenger: &M,
    incoming: &Incoming,
    attachment: &AttachmentInfo,
    max_bytes: usize,
) -> Fetched {
    let Some(message) = incoming.message else {
        return Fetched::Failed;
    };
    if attachment.size > max_bytes as u64 {
        return Fetched::Refused;
    }
    match await_scan(messenger, incoming, attachment, Timing::default()).await {
        Ok(()) => {}
        Err(Refused::Quarantined) => return Fetched::Blocked,
        Err(_) => return Fetched::Failed,
    }
    match messenger.download_attachment(message, attachment.id).await {
        Ok(bytes) if bytes.len() > max_bytes => Fetched::Refused,
        Ok(bytes) => match images::sniffed(&bytes) {
            Some(media_type) => Fetched::Image(PromptImage {
                media_type: media_type.to_owned(),
                bytes,
            }),
            None => Fetched::Refused,
        },
        Err(error) => {
            tracing::warn!(event = "image_download_failed", code = error.code());
            Fetched::Failed
        }
    }
}

fn with_notes(caption: String, dropped: &Dropped, max_bytes: usize) -> String {
    let Dropped {
        failed,
        refused,
        blocked,
    } = *dropped;
    if failed + refused + blocked > 0 {
        tracing::info!(event = "owner_images_dropped", failed, refused, blocked);
    }
    let notes = [
        (failed, images::not_loaded(failed)),
        (refused, images::refused(refused, max_bytes)),
        (blocked, images::blocked(blocked)),
    ];
    notes
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .fold(caption, |text, (_, note)| images::with_note(&text, &note))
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
