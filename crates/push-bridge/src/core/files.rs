//! Files in the core (docs/agent-bridge.md, "Files"): the owner's files, and those of
//! contacts the owner allows, saved in the inbox in the background and handed to the
//! backend as lines of text with their paths; and the backend's `send_file`.
//!
//! A file is never executed or rendered. Logs carry counts and codes only: never a name, a
//! path or a caption.

use std::time::Duration;

use push_sdk::{ClientMsgId, ConversationId, Message, UserId};

use super::acting::find;
use super::placing::ContactDone;
use super::{Arriving, Core, Internal};
use crate::actions::{ActionCode, ActionResult, Target, group_name};
use crate::files::config::FilesConfig;
use crate::files::inbox::Inbox;
use crate::files::load::{self, FileError};
use crate::files::receive::{Destination, Incoming, Received, Refused, Timing, receive};
use crate::files::{self, text};
use crate::messenger::Messenger;

/// The longest the files of one message may take to arrive: the owner's later messages for
/// the backend wait for them.
const RECEIVE_DEADLINE: Duration = Duration::from_secs(30 * 60);

/// Whose files they are, and where their text goes on.
pub(super) enum Whom {
    /// The owner's: download `id` of the messages on their way to the backend.
    Owner { id: u64 },
    Contact {
        user: UserId,
        conversation: ConversationId,
        agent: bool,
    },
}

/// A message's files, received (or refused): what the backend reads, and what the sender
/// is told.
pub(super) struct Arrived {
    whom: Whom,
    text: String,
    told: Vec<String>,
}

/// Where a `send_file` goes: its conversation, how the result names it, and the handle of
/// an agent it is.
struct Addressee {
    conversation: ConversationId,
    label: String,
    agent: Option<String>,
}

impl<M: Messenger> Core<M> {
    /// An owner's message with attachments: its files are saved in the inbox in the
    /// background (the owner's later messages for the backend wait for them), its images go
    /// the way images go.
    pub(super) async fn owner_attachments(&mut self, mut message: Message) {
        let attachments = std::mem::take(&mut message.attachments);
        let (files, images): (Vec<_>, Vec<_>) = attachments.into_iter().partition(files::is_file);
        if files.is_empty() {
            message.attachments = images;
            return self.owner_images(message).await;
        }
        let caption = message.body.take().unwrap_or_default();
        let time = self.clock.now_ms();
        self.control
            .record(|ring| ring.owner_text(time, &text::peek_text(files.len(), &caption)));
        tracing::info!(event = "owner_files", count = files.len());
        let incoming = incoming_of(&message, files);
        let id = self.next_download;
        self.next_download += 1;
        self.arriving
            .push_back(Arriving::Downloading { id, images: 0 });
        self.receive_in_background(incoming, caption, Whom::Owner { id }, "owner".to_owned());
        if !images.is_empty() {
            message.attachments = images;
            self.owner_images(message).await;
        }
    }

    /// A message of an accepted contact in their direct chat that carries files. They reach
    /// the backend only as far as the owner's files policy lets this contact; otherwise the
    /// sender is told, and the caption (if any) goes on with a note.
    pub(super) async fn contact_files(&mut self, mut message: Message, agent: bool) {
        let (user, conversation) = (message.sender_id, message.conversation_id);
        let attachments = std::mem::take(&mut message.attachments);
        let (files, images): (Vec<_>, Vec<_>) = attachments.into_iter().partition(files::is_file);
        let caption =
            crate::images::with_marker(message.body.take().unwrap_or_default(), images.len());
        let peer = self.known_peer(user).cloned();
        if !self.files_allow(peer.as_ref()) {
            tracing::info!(event = "contact_files_dropped", count = files.len());
            self.contact_reply(conversation, text::NOT_FROM_CONTACTS);
            if caption.trim().is_empty() {
                return;
            }
            let note = text::not_taken(files.len());
            let text = crate::images::with_note(&caption, &note);
            return self.contact_text(user, conversation, text, agent).await;
        }
        let from = peer.map_or_else(
            || "a contact".to_owned(),
            |peer| format!("@{}", peer.handle),
        );
        let whom = Whom::Contact {
            user,
            conversation,
            agent,
        };
        self.receive_in_background(incoming_of(&message, files), caption, whom, from);
    }

    /// Saves `incoming` in the inbox in a task; the outcome comes back as
    /// [`ContactDone::Files`].
    fn receive_in_background(&self, incoming: Incoming, caption: String, whom: Whom, from: String) {
        let (messenger, internal) = (self.messenger.clone(), self.internal.clone());
        let (inbox, roots, day) = (self.inbox(), self.options.roots.clone(), self.day());
        tokio::spawn(async move {
            let destination = Destination {
                inbox: &inbox,
                roots: &roots,
                day: &day,
                timing: Timing::default(),
            };
            let work = receive(messenger.as_ref(), incoming, &destination);
            let (text, told) = match tokio::time::timeout(RECEIVE_DEADLINE, work).await {
                Ok(received) => (
                    text::prompt(&from, &caption, &received),
                    text::told(&received, inbox.max_bytes()),
                ),
                Err(_) => {
                    tracing::warn!(event = "files_receive_timed_out");
                    let late = Received {
                        saved: Vec::new(),
                        refused: vec![("a file".to_owned(), Refused::Failed)],
                    };
                    (text::prompt(&from, &caption, &late), text::told(&late, 0))
                }
            };
            let arrived = Arrived { whom, text, told };
            let _ = internal.send(Internal::Contact(ContactDone::Files(arrived)));
        });
    }

    /// A message's files were received: the sender is told what was refused, and what the
    /// backend reads goes on.
    pub(super) async fn files_arrived(&mut self, arrived: Arrived) {
        let Arrived { whom, text, told } = arrived;
        match whom {
            Whom::Owner { id } => {
                told.iter().for_each(|note| self.reply(note));
                self.downloaded(id, text.into()).await;
            }
            Whom::Contact {
                user,
                conversation,
                agent,
            } => {
                told.iter()
                    .for_each(|note| self.contact_reply(conversation, note));
                if !text.trim().is_empty() {
                    self.contact_text(user, conversation, text, agent).await;
                }
            }
        }
    }

    /// The inbox: where `files.inbox` says, else `.push-inbox` in the default folder.
    fn inbox(&self) -> Inbox {
        let default = || FilesConfig::default().setup(&self.options.default_folder);
        let setup = self.options.files.clone().unwrap_or_else(default);
        Inbox::new(setup.inbox, setup.max_bytes)
    }

    /// Today's date, `2026-12-22`, UTC: the inbox's folder for the day.
    fn day(&self) -> String {
        chrono::DateTime::from_timestamp_millis(self.clock.now_ms()).map_or_else(
            || "undated".to_owned(),
            |time| time.format("%Y-%m-%d").to_string(),
        )
    }

    /// `send_file`: the file at `path`, inside the roots, to `to` with `caption`. It is
    /// queued here and uploaded in the background; the server's refusal of it is told to
    /// the owner when it comes.
    pub(super) async fn send_file(
        &mut self,
        path: String,
        caption: Option<String>,
        to: Target,
    ) -> ActionResult {
        let (folder, roots) = (self.folder.clone(), self.options.roots.clone());
        let loaded = tokio::task::spawn_blocking(move || load::load(&path, &folder, &roots)).await;
        let file = match loaded {
            Ok(Ok(file)) => file,
            Ok(Err(error)) => return file_refused(&error),
            Err(_) => return ActionResult::failed("the file cannot be read"),
        };
        let to = match self.addressee(&to).await {
            Ok(to) => to,
            Err(result) => return result,
        };
        if let Some(refused) = self.guard_delivery(to.conversation) {
            return refused;
        }
        let caption = caption.unwrap_or_default();
        match self
            .messenger
            .send_files(to.conversation, vec![file], &caption)
            .await
        {
            Ok(id) => self.file_sent(id, &caption, to),
            Err(error) => ActionResult::from_sdk(&error),
        }
    }

    /// The conversation a `send_file` to `to` uses; opening a direct chat is the owner's
    /// `chats` policy's to allow, as for `send_message`.
    async fn addressee(&self, to: &Target) -> Result<Addressee, ActionResult> {
        let here = |conversation: ConversationId, label: &str| Addressee {
            conversation,
            label: label.to_owned(),
            agent: None,
        };
        match to {
            Target::Owner => Ok(here(self.conversation, "the owner")),
            Target::Group(group) => match self.messenger.is_group_member(*group).await {
                Ok(true) => Ok(here(*group, &group_name(*group))),
                Ok(false) => Err(ActionResult::new(
                    ActionCode::NotFound,
                    format!("not a member of {}", group_name(*group)),
                )),
                Err(error) => Err(ActionResult::from_sdk(&error)),
            },
            Target::Handle(handle) => {
                let peer = find(self.messenger.as_ref(), handle).await?;
                if peer.user_id == self.owner {
                    return Ok(here(self.conversation, "the owner"));
                }
                let opened = self.messenger.open_direct(peer.user_id).await;
                let conversation =
                    opened.map_err(|error| waiting_note(ActionResult::from_sdk(&error)))?;
                let mut found = here(conversation, &format!("@{}", peer.handle));
                found.agent = peer.agent.then_some(peer.handle);
                Ok(found)
            }
        }
    }

    /// The file was queued as message `id`: it is told about if the server refuses it, it
    /// shows in the peek when it is the owner's chat, and an agent's chat counts a turn.
    fn file_sent(&mut self, id: ClientMsgId, caption: &str, to: Addressee) -> ActionResult {
        self.intake.sent_files.insert(id);
        if to.conversation == self.conversation {
            let time = self.clock.now_ms();
            self.control
                .record(|ring| ring.agent_text(time, Some(id), &text::peek_text(1, caption)));
        }
        if let Some(handle) = &to.agent {
            self.agent_turn(to.conversation, handle);
        }
        ActionResult::done(format!("the file was sent to {}", to.label))
            .with_conversation(to.conversation.to_string())
    }

    /// The server refused a file the agent sent: the owner is told, in plain words.
    pub(super) fn file_not_sent(&self, code: &str) {
        tracing::warn!(event = "file_send_refused", code);
        self.reply(&text::not_sent(code));
    }

    /// A message of the agent was stored: a file in it is not told about any more.
    pub(super) fn message_sent(&mut self, message: &Message) {
        self.intake.sent_files.remove(&message.client_msg_id);
        self.cards.sent(message);
    }
}

fn incoming_of(message: &Message, files: Vec<push_sdk::AttachmentInfo>) -> Incoming {
    Incoming {
        message: message.message_id,
        conversation: message.conversation_id,
        seq: message.seq,
        files,
    }
}

/// `send_file`'s refusal of a file.
fn file_refused(error: &FileError) -> ActionResult {
    let code = match error {
        FileError::OutsideRoots => ActionCode::NotAllowed,
        FileError::NotFound => ActionCode::NotFound,
        _ => ActionCode::Failed,
    };
    ActionResult::new(code, error.to_string())
}

/// A chat that waits for the owner's approval does not carry the file along: it is sent
/// again once the chat is open.
fn waiting_note(mut result: ActionResult) -> ActionResult {
    if result.code == ActionCode::WaitingForOwner {
        result.detail =
            "waiting for the owner to approve the chat; send the file again once it is approved"
                .to_owned();
    }
    result
}
