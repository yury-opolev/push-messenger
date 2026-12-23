//! `send_file`: the file is checked and copied to the bridge's staging folder, and the
//! addressee found, in a task, so a slow server never holds the core. The core then lets the
//! loop guard decide, queues the copy, and tells the owner when the server refuses it. The
//! staged copy is deleted once the message is stored or refused, and all of them at start-up.

use std::path::{Path, PathBuf};

use push_sdk::{
    ClientMsgId, ConversationId, FileSource, MAX_FILE_BYTES, Message, OutgoingFile, UserId,
};
use tokio::sync::oneshot;

use super::super::acting::Acted;
use super::super::inbound::Early;
use super::super::recipient::find;
use super::super::{Core, Internal};
use crate::actions::{ActionCode, ActionResult, Target, group_name};
use crate::files::load::{self, FileError, Staging};
use crate::files::text;
use crate::messenger::Messenger;
use crate::trail::ActionNote;

/// Where a `send_file` goes: its conversation, how the result names it, and the handle of
/// an agent it is.
pub(in crate::core) struct Addressee {
    conversation: ConversationId,
    label: String,
    agent: Option<String>,
}

/// The file is staged and the addressee found: the loop guard decides next.
pub(in crate::core) struct Ready {
    to: Addressee,
    file: OutgoingFile,
    caption: String,
}

/// The file was queued as message `id`.
pub(in crate::core) struct Sent {
    id: ClientMsgId,
    caption: String,
    to: Addressee,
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
        (note, reply): (ActionNote, oneshot::Sender<ActionResult>),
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
        if let Some(handle) = &to.agent {
            self.agent_turn(to.conversation, handle);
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

    /// The file was queued: it is told about if the server refuses it, it shows in the peek
    /// when it is the owner's chat, and an agent's chat counts a turn.
    pub(in crate::core) fn file_sent(&mut self, sent: Sent) -> ActionResult {
        let Sent {
            id,
            caption,
            to,
            staged,
        } = sent;
        match self.intake.take_early(id) {
            // The outcome came before this note did.
            Some(early) => {
                discard(&staged);
                if let Early::Failed(code) = early {
                    self.file_refused_by_server(&code);
                }
            }
            None => {
                self.intake.sent_files.insert(id, staged);
            }
        }
        if to.conversation == self.conversation {
            let time = self.clock.now_ms();
            self.control
                .record(|ring| ring.agent_text(time, Some(id), &text::peek_text(1, &caption)));
        }
        ActionResult::done(format!("the file was sent to {}", to.label))
            .with_conversation(to.conversation.to_string())
    }

    /// The server refused message `id`: when it carried a file, its copy goes and the owner
    /// is told, in plain words. Whether it did.
    pub(in crate::core) fn file_failed(&mut self, id: ClientMsgId, code: &str) -> bool {
        let Some(staged) = self.intake.sent_files.remove(&id) else {
            self.intake
                .early(id, Early::Failed(code.to_owned()), self.clock.now_ms());
            return false;
        };
        discard(&staged);
        self.file_refused_by_server(code);
        true
    }

    /// The owner is told that the server refused a file the agent sent.
    fn file_refused_by_server(&self, code: &str) {
        tracing::warn!(event = "file_send_refused", code);
        self.reply(&text::not_sent(code));
    }

    /// A message of the agent was stored: the copy of a file in it is not needed any more.
    pub(in crate::core) fn message_sent(&mut self, message: &Message) {
        let id = message.client_msg_id;
        match self.intake.sent_files.remove(&id) {
            Some(staged) => discard(&staged),
            None => self.intake.early(id, Early::Stored, self.clock.now_ms()),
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
) -> Result<Addressee, ActionResult> {
    let here = |conversation: ConversationId, label: &str| Addressee {
        conversation,
        label: label.to_owned(),
        agent: None,
    };
    match to {
        Target::Owner => Ok(here(own, "the owner")),
        Target::Group(group) => match messenger.is_group_member(*group).await {
            Ok(true) => Ok(here(*group, &group_name(*group))),
            Ok(false) => Err(ActionResult::new(
                ActionCode::NotFound,
                format!("not a member of {}", group_name(*group)),
            )),
            Err(error) => Err(ActionResult::from_sdk(&error)),
        },
        Target::Handle(handle) => {
            let peer = find(messenger, handle).await?;
            if peer.user_id == owner {
                return Ok(here(own, "the owner"));
            }
            let opened = messenger.open_direct(peer.user_id).await;
            let conversation =
                opened.map_err(|error| waiting_note(ActionResult::from_sdk(&error)))?;
            let mut found = here(conversation, &format!("@{}", peer.handle));
            found.agent = peer.agent.then_some(peer.handle);
            Ok(found)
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
