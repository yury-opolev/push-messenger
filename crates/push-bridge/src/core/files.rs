//! Files in the core (docs/agent-bridge.md, "Files"): the owner's files, and those of
//! contacts the owner allows, saved in the inbox in the background and handed to the
//! backend as lines of text with their paths; and the backend's `send_file`.
//!
//! A file is never executed or rendered. Logs carry counts and codes only: never a name, a
//! path or a caption.

use std::path::Path;
use std::time::Duration;

use push_sdk::{ConversationId, Message, UserId};

use super::own_agents::session_texts::{ContactText, Origin};
use super::placing::ContactDone;
use super::{Arriving, Core, Input, Internal};
use crate::files::config::{FilesConfig, FilesSetup};
use crate::files::inbox::Inbox;
use crate::files::receive::{Destination, Incoming, Received, Refused, Timing, receive};
use crate::files::{self, text};
use crate::messenger::Messenger;

mod send;
pub(super) use send::Sent;

/// The longest the files of one message may take to arrive: the owner's later messages for
/// the backend wait for them.
const RECEIVE_DEADLINE: Duration = Duration::from_secs(30 * 60);

/// Whose files they are, and where their text goes on.
pub(super) enum Whom {
    /// The owner's: download `id` of the messages on their way to the backend.
    Owner { id: u64, seqs: Vec<i64> },
    Contact {
        user: UserId,
        chat: (ConversationId, Option<i64>),
        agent: bool,
        origin: Origin,
    },
}

/// A message's files, received (or refused): what the backend reads, and what the sender
/// is told.
pub(super) struct Arrived {
    whom: Whom,
    text: String,
    told: Vec<String>,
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
        let seqs = message.seq.into_iter().collect();
        let id = self.next_download;
        self.next_download += 1;
        self.arriving
            .push_back(Arriving::Downloading { id, images: 0 });
        self.receive_in_background(
            incoming,
            caption,
            Whom::Owner { id, seqs },
            "owner".to_owned(),
        );
        if !images.is_empty() {
            message.attachments = images;
            let end = self.arriving.len();
            self.owner_images(message).await;
            if self.arriving.len() > end {
                self.arriving.insert(end, Arriving::Joint);
            }
        }
    }

    /// A message of an accepted contact in their direct chat that carries files. They reach
    /// the backend only as far as the owner's files policy lets this contact; otherwise the
    /// sender is told, and the caption (if any) goes on with a note.
    pub(super) async fn contact_files(&mut self, mut message: Message, agent: bool) {
        let (user, conversation) = (message.sender_id, message.conversation_id);
        let (chat, origin) = ((conversation, message.seq), self.origin_of(&message));
        let attachments = std::mem::take(&mut message.attachments);
        let (files, images): (Vec<_>, Vec<_>) = attachments.into_iter().partition(files::is_file);
        let caption =
            crate::images::with_marker(message.body.take().unwrap_or_default(), images.len());
        let peer = self.known_peer(user).cloned();
        if !self.files_allow(peer.as_ref()) {
            tracing::info!(event = "contact_files_dropped", count = files.len());
            self.contact_reply(conversation, text::NOT_FROM_CONTACTS);
            if caption.trim().is_empty() {
                return self.read(conversation, &message.seq.into_iter().collect::<Vec<_>>());
            }
            let note = text::not_taken(files.len());
            let text = crate::images::with_note(&caption, &note);
            let origin = Some(origin);
            let text = ContactText { text, origin };
            return self.contact_text(user, chat, text, agent).await;
        }
        let from = peer.map_or_else(
            || "a contact".to_owned(),
            |peer| format!("@{}", peer.handle),
        );
        let whom = Whom::Contact {
            user,
            chat,
            agent,
            origin,
        };
        if let Some(seq) = message.seq {
            // It is neither refused nor lost while its files arrive.
            self.reads.hand_over((conversation, seq));
        }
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
            Whom::Owner { id, seqs } => {
                told.iter().for_each(|note| self.reply(note));
                let images = Vec::new();
                self.downloaded(id, Input { text, images, seqs }).await;
            }
            Whom::Contact {
                user,
                chat,
                agent,
                origin,
            } => {
                let mark = chat.1.map(|seq| (chat.0, seq));
                mark.into_iter().for_each(|mark| self.reads.take_back(mark));
                let is_empty = text.trim().is_empty();
                let origin = match is_empty {
                    true => origin,
                    false => self.origin_now(user, origin).await,
                };
                if !is_empty && self.is_left_undecided(user, chat) {
                    // The next start gets the files again, and tells the sender then.
                    return mark.into_iter().for_each(|mark| self.reads.hold(mark));
                }
                told.iter()
                    .for_each(|note| self.contact_reply(chat.0, note));
                if is_empty {
                    self.read(chat.0, &chat.1.into_iter().collect::<Vec<_>>());
                } else {
                    let origin = Some(origin);
                    let text = ContactText { text, origin };
                    self.contact_text(user, chat, text, agent).await;
                }
                self.hold_unless_handed(chat.0, chat.1);
                self.settle_unless_given((user, chat.0), chat.1);
            }
        }
    }

    /// The inbox: where `files.inbox` says, else `.push-inbox` in the default folder.
    fn inbox(&self) -> Inbox {
        let setup = self.files_setup();
        Inbox::new(setup.inbox, setup.max_bytes)
    }

    /// The files settings: the configured ones, else the defaults, staging next to the state
    /// file (outside the roots).
    pub(super) fn files_setup(&self) -> FilesSetup {
        let configured = self.options.files.clone();
        configured.unwrap_or_else(|| {
            let beside = self.state.path().parent().unwrap_or(Path::new("."));
            FilesConfig::default().setup(&self.options.default_folder, &beside.join("send-staging"))
        })
    }

    /// Today's date, `2026-12-22`, UTC: the inbox's folder for the day.
    fn day(&self) -> String {
        chrono::DateTime::from_timestamp_millis(self.clock.now_ms()).map_or_else(
            || "undated".to_owned(),
            |time| time.format("%Y-%m-%d").to_string(),
        )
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
