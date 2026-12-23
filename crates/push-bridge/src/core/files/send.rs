//! `send_file`: the file is checked and copied to the bridge's staging folder, and the
//! addressee found, in a task, so a slow server never holds the core. The core then lets the
//! loop guard decide, queues the copy, and tells the owner when the server refuses it. The
//! staged copy is deleted once the message is stored or refused, and all of them at start-up.

use std::path::{Path, PathBuf};

use push_sdk::{
    ClientMsgId, ConversationId, FileSource, MAX_FILE_BYTES, Message, OutgoingFile, SdkError,
    UserId,
};
use tokio::sync::oneshot;

use super::super::acting::Acted;
use super::super::agent_sends::{Asked, Kind, SentTo};
use super::super::inbound::Early;
use super::super::recipient::find;
use super::super::{Core, Internal};
use crate::actions::{ActionCode, ActionResult, Target, group_name};
use crate::files::load::{self, FileError, Staging};
use crate::files::text;
use crate::messenger::Messenger;
use crate::trail::ActionNote;

/// The file is staged and the addressee found: the loop guard decides next.
pub(in crate::core) struct Ready {
    to: SentTo,
    file: OutgoingFile,
    caption: String,
}

/// The file was queued as message `id`.
pub(in crate::core) struct Sent {
    id: ClientMsgId,
    caption: String,
    to: SentTo,
    staged: PathBuf,
}

/// What a `send_file` needs to know, taken from the core.
struct Job {
    path: String,
    folder: PathBuf,
    roots: Vec<PathBuf>,
    staging: PathBuf,
    max_bytes: u64,
    owner: UserId,
    conversation: ConversationId,
    to: Target,
    caption: String,
}

impl<M: Messenger> Core<M> {
    /// `send_file`: the file at `path`, inside the roots, to `to` with `caption`; the result
    /// comes back through [`Internal::Acted`].
    pub(in crate::core) fn send_file(
        &self,
        path: String,
        caption: Option<String>,
        to: Target,
        (note, reply): Asked,
    ) {
        let job = Job {
            path,
            folder: self.folder.clone(),
            roots: self.options.roots.clone(),
            staging: self.files_setup().staging,
            max_bytes: self.messenger.max_file_bytes().unwrap_or(MAX_FILE_BYTES),
            owner: self.owner,
            conversation: self.conversation,
            to,
            caption: caption.unwrap_or_default(),
        };
        let (messenger, internal) = (self.messenger.clone(), self.internal.clone());
        tokio::spawn(async move {
            let acted = prepare(messenger.as_ref(), job).await;
            let _ = internal.send(Internal::Acted { note, reply, acted });
        });
    }

    /// The loop guard has its say on a staged file; then it is queued in a task.
    pub(in crate::core) fn file_ready(
        &mut self,
        note: ActionNote,
        reply: oneshot::Sender<ActionResult>,
        ready: Ready,
    ) {
        let Ready { to, file, caption } = ready;
        let internal = self.internal.clone();
        if let Some(refused) = self.loop_refusal(to.conversation) {
            discard(&staged_path(&file));
            let acted = Acted::Finished(refused);
            let _ = internal.send(Internal::Acted { note, reply, acted });
            return;
        }
        // Counted now, so that sends racing each other cannot overshoot the guard.
        if to.kind == Kind::Agent {
            self.agent_turn(to.conversation, &to.handle);
        }
        let messenger = self.messenger.clone();
        tokio::spawn(async move {
            let staged = staged_path(&file);
            let queued = messenger.send_files(to.conversation, vec![file], &caption);
            let acted = match queued.await {
                Ok(id) => Acted::FileSent(Sent {
                    id,
                    caption,
                    to,
                    staged,
                }),
                Err(error) => {
                    discard(&staged);
                    Acted::Finished(ActionResult::from_sdk(&error))
                }
            };
            let _ = internal.send(Internal::Acted { note, reply, acted });
        });
    }

    /// The file was queued: it shows in the peek when it is the owner's chat, and the tool is
    /// answered once the server took or refused it.
    pub(in crate::core) fn file_sent(&mut self, sent: Sent, asked: Asked) {
        let Sent {
            id,
            caption,
            to,
            staged,
        } = sent;
        self.intake.sent_files.insert(id, staged);
        if to.conversation == self.conversation {
            let time = self.clock.now_ms();
            self.control
                .record(|ring| ring.agent_text(time, Some(id), &text::peek_text(1, &caption)));
        }
        let done = format!("the file was sent to {}", to.name());
        self.attachment_queued((to, id), true, &done, asked);
    }

    /// The server refused message `id` for good. The copy of a file in it goes, and the owner
    /// is told in plain words; of the limit between agents they get another note. Whether it
    /// was a message of the backend.
    pub(in crate::core) fn send_refused(&mut self, id: ClientMsgId, error: &SdkError) -> bool {
        let is_file = self.discard_sent(id);
        if is_file && error.code() != "rate_limited" {
            self.file_refused_by_server(error.code());
        }
        self.send_decided(id, Some(error)) || is_file
    }

    /// The server stored message `id`. Whether it was a message of the backend.
    pub(in crate::core) fn send_taken(&mut self, id: ClientMsgId) -> bool {
        let is_file = self.discard_sent(id);
        self.send_decided(id, None) || is_file
    }

    /// Deletes the copy of the file in message `id`, if it carries one.
    fn discard_sent(&mut self, id: ClientMsgId) -> bool {
        let staged = self.intake.sent_files.remove(&id);
        staged.inspect(|staged| discard(staged)).is_some()
    }

    /// An outcome that nobody follows may be of a file or an image whose tool is not that
    /// far yet: it is kept for a short while.
    pub(in crate::core) fn keep_early(&mut self, id: ClientMsgId, outcome: Early) {
        self.intake.early(id, outcome, self.clock.now_ms());
    }

    /// The owner is told that the server refused a file the agent sent.
    fn file_refused_by_server(&self, code: &str) {
        tracing::warn!(event = "file_send_refused", code);
        self.reply(&text::not_sent(code));
    }

    /// A message of the agent was stored.
    pub(in crate::core) fn message_sent(&mut self, message: &Message) {
        let id = message.client_msg_id;
        self.contacts.sends.went_through(message.conversation_id);
        if !self.send_taken(id) {
            self.keep_early(id, Early::Stored);
        }
        self.cards.sent(message);
        self.left_told(message);
    }

    /// Deletes the copies an earlier run left: the SDK's outbox is in memory, so none is
    /// waiting to be uploaded.
    pub(in crate::core) fn sweep_staging(&self) {
        let staging = self.files_setup().staging;
        tokio::task::spawn_blocking(move || {
            let _ = std::fs::remove_dir_all(staging);
        });
    }
}

/// Checks and stages the file, and finds the addressee.
async fn prepare<M: Messenger + ?Sized>(messenger: &M, job: Job) -> Acted {
    let Job {
        path,
        folder,
        roots,
        staging,
        max_bytes,
        owner,
        conversation,
        to,
        caption,
    } = job;
    let loaded = tokio::task::spawn_blocking(move || {
        let staging = Staging {
            folder: &staging,
            max_bytes,
        };
        load::load(&path, &folder, &roots, staging)
    })
    .await;
    let file = match loaded {
        Ok(Ok(file)) => file,
        Ok(Err(error)) => return Acted::Finished(file_refused(&error)),
        Err(_) => return Acted::Finished(ActionResult::failed("the file cannot be read")),
    };
    match addressee(messenger, owner, conversation, &to).await {
        Ok(to) => Acted::FileReady(Box::new(Ready { to, file, caption })),
        Err(result) => {
            discard(&staged_path(&file));
            Acted::Finished(result)
        }
    }
}

/// The conversation a `send_file` to `to` uses; opening a direct chat is the owner's `chats`
/// policy's to allow, as for `send_message`.
async fn addressee<M: Messenger + ?Sized>(
    messenger: &M,
    owner: UserId,
    own: ConversationId,
    to: &Target,
) -> Result<SentTo, ActionResult> {
    match to {
        Target::Owner => Ok(SentTo::owner(own)),
        Target::Group(group) => match messenger.is_group_member(*group).await {
            Ok(true) => Ok(SentTo::group(*group)),
            Ok(false) => Err(ActionResult::new(
                ActionCode::NotFound,
                format!("not a member of {}", group_name(*group)),
            )),
            Err(error) => Err(ActionResult::from_sdk(&error)),
        },
        Target::Handle(handle) => {
            let peer = find(messenger, handle).await?;
            if peer.user_id == owner {
                return Ok(SentTo::owner(own));
            }
            let opened = messenger.open_direct(peer.user_id).await;
            let conversation =
                opened.map_err(|error| waiting_note(ActionResult::from_sdk(&error)))?;
            Ok(SentTo::user(conversation, peer.handle, peer.agent))
        }
    }
}

/// The path of a staged file.
fn staged_path(file: &OutgoingFile) -> PathBuf {
    match &file.source {
        FileSource::Path(path) => path.clone(),
        FileSource::Bytes(_) => PathBuf::new(),
    }
}

/// Deletes a staged copy.
fn discard(path: &Path) {
    let _ = std::fs::remove_file(path);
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
