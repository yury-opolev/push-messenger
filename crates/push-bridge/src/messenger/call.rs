//! What [`super::TestMessenger`] recorded: the calls the core made.

use std::path::PathBuf;

use push_sdk::{
    ActivityState, AttachmentId, ClientMsgId, ConversationId, ImageUpload, MessageId, OutgoingFile,
    UserId,
};

/// One call the core made on a [`super::TestMessenger`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    /// The list of the owner's other sessions.
    OtherSessions,
    SendRich {
        conversation: ConversationId,
        id: ClientMsgId,
        body: String,
    },
    EditRich {
        conversation: ConversationId,
        id: ClientMsgId,
        body: String,
    },
    SendText {
        conversation: ConversationId,
        id: ClientMsgId,
        text: String,
    },
    Activity {
        conversation: ConversationId,
        state: ActivityState,
        label: Option<String>,
    },
    /// Signed in again and connected.
    Reconnect,
    Lookup {
        handle: String,
    },
    RequestContact {
        user: UserId,
    },
    OpenDirect {
        peer: UserId,
    },
    CreateGroup {
        title: String,
        members: Vec<UserId>,
    },
    AddMembers {
        group: ConversationId,
        users: Vec<UserId>,
    },
    OutgoingActions,
    /// The profiles of `users` were read.
    Peers {
        users: Vec<UserId>,
    },
    AgentSettings,
    /// The full image of an attachment was fetched.
    DownloadAttachment {
        message: MessageId,
        attachment: AttachmentId,
    },
    SendImages {
        conversation: ConversationId,
        images: Vec<ImageUpload>,
        caption: String,
    },
    /// A file was saved in directory.
    SaveAttachment {
        message: MessageId,
        attachment: AttachmentId,
        directory: PathBuf,
    },
    SendFiles {
        id: ClientMsgId,
        conversation: ConversationId,
        files: Vec<OutgoingFile>,
        caption: String,
    },
}
