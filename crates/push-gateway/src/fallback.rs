//! The fallbacks for clients without a capability. Without `CAPABILITY_ATTACHMENTS` (image
//! attachments design §1), a `Deliver` with attachments loses them, and its body says what
//! it had instead. Without `CAPABILITY_AUDIT_DISCLOSURE` (docs/audit-trail.md), an
//! `audit_recording` system entry becomes a plain text, so every client shows it.

use push_proto::v1::frame::Body;
use push_proto::v1::{
    AttachmentKind, CallMedia, ContentType, Deliver, Error, ErrorCode, Send as SendFrame, response,
};
use push_proto::{attachments_fallback_text, id_bytes};
use serde::Deserialize;
use uuid::Uuid;

/// What a connection's client shows, as its Identify listed it. A feature it does not show
/// reaches it through the fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    pub attachments: bool,
    /// Files are shown as cards; without it, a file reaches the client as text.
    pub files: bool,
    pub audit: bool,
    /// Without it, the client gets every frame as it was before reactions.
    pub reactions: bool,
    /// The same for which reactions the person has seen.
    pub reactions_seen: bool,
    /// Without it, every call is an audio call for the client.
    pub video: bool,
    /// Without it, a refused contact request gets an older error.
    pub contact_refusals: bool,
    /// It wants to hear when the person's computers change.
    pub computers: bool,
}

impl Shown {
    /// The refusal of `send` when it carries attachments and this connection does not show
    /// them: message-svc may not serve them either (an older replica during a rolling upgrade).
    /// Files are checked by message-svc, which is told whether the connection shows them.
    pub fn refuse(self, send: &SendFrame) -> Option<Error> {
        if self.attachments || send.attachments.is_empty() {
            return None;
        }
        Some(Error {
            code: ErrorCode::NotAvailable.into(),
            message: "attachments are not available on this connection".to_owned(),
            retryable: false,
            client_msg_id: Some(send.client_msg_id.clone()),
            ..Default::default()
        })
    }

    /// Whether `body` goes to this client at all.
    pub fn takes(self, body: &Body) -> bool {
        match body {
            Body::ReactionEvent(_) => self.reactions,
            Body::ReactionsSeen(_) => self.reactions_seen,
            Body::PeerCallCamera(_) => self.video,
            Body::ComputersEvent(_) => self.computers,
            _ => true,
        }
    }

    /// `body` as this client may see it.
    pub fn apply(self, mut body: Body) -> Body {
        match &mut body {
            Body::Deliver(deliver) => self.rewrite(deliver),
            Body::Response(response) => self.rewrite_answer(response.body.as_mut()),
            Body::CallIncoming(incoming) if !self.video => {
                incoming.media = vec![CallMedia::Audio.into()];
                incoming.takes_video = false;
            }
            Body::CallAccepted(accepted) => accepted.takes_video &= self.video,
            _ => {}
        }
        body
    }

    fn rewrite_answer(self, answer: Option<&mut response::Body>) {
        match answer {
            Some(response::Body::History(history)) => {
                history.reaction_rev = history.reaction_rev.filter(|_| self.reactions);
                history
                    .entries
                    .iter_mut()
                    .for_each(|entry| self.rewrite(entry));
            }
            Some(response::Body::Conversations(list)) if !self.reactions_seen => {
                for one in &mut list.conversations {
                    one.unseen_reaction = None;
                    one.unseen_reactions = 0;
                }
            }
            _ => {}
        }
    }

    fn rewrite(self, deliver: &mut Deliver) {
        if !self.attachments {
            rewrite_deliver(deliver);
        } else if !self.files {
            rewrite_files(deliver);
        }
        if !self.audit {
            rewrite_audit(deliver);
        }
        if !self.reactions {
            deliver.reactions.clear();
        }
    }
}

/// The part of an `audit_recording` system entry body that the text needs.
#[derive(Deserialize)]
struct AuditRecording {
    v: u32,
    #[serde(rename = "type")]
    kind: String,
    recorded: bool,
    retention_days: u32,
}

/// Turns an `audit_recording` system entry into a text entry that says the same, sent by
/// the nil id rather than the member whose change caused it. Any other entry is left as
/// it is.
pub fn rewrite_audit(deliver: &mut Deliver) {
    if deliver.content_type() != ContentType::SystemEvent {
        return;
    }
    let Some(body) = deliver.body.as_deref() else {
        return;
    };
    let Ok(event) = serde_json::from_slice::<AuditRecording>(body) else {
        return;
    };
    if event.v != 1 || event.kind != "audit_recording" {
        return;
    }
    deliver.set_content_type(ContentType::Text);
    deliver.body = Some(audit_text(event.recorded, event.retention_days).into_bytes());
    // From no member: an old client must not take the notice as a member's message.
    deliver.sender_id = id_bytes(Uuid::nil());
}

/// What an old client shows for a change of a conversation's recording state.
pub fn audit_text(recorded: bool, retention_days: u32) -> String {
    if recorded {
        format!("This conversation is recorded for audit. Retention: {retention_days} days.")
    } else {
        "This conversation is no longer recorded for audit.".to_owned()
    }
}

/// Clears the attachments of `deliver` and, unless the message is deleted (no body),
/// sets its body to [`attachments_fallback_text`]: `[image]` (or `[n images]`), one
/// `[file: name, size]` per file, then the caption when there is one. A `Deliver` without
/// attachments is left as it is.
pub fn rewrite_deliver(deliver: &mut Deliver) {
    if deliver.attachments.is_empty() {
        return;
    }
    let attachments = std::mem::take(&mut deliver.attachments);
    if let Some(caption) = deliver.body.as_mut() {
        *caption = attachments_fallback_text(&attachments, caption);
    }
}

/// Moves the files of `deliver` into its body as `[file: name, size]` labels before the
/// caption, for a client that shows images but not files. The images stay attachments.
pub fn rewrite_files(deliver: &mut Deliver) {
    let (files, images): (Vec<_>, Vec<_>) = std::mem::take(&mut deliver.attachments)
        .into_iter()
        .partition(|attachment| attachment.kind() == AttachmentKind::File);
    deliver.attachments = images;
    if files.is_empty() {
        return;
    }
    if let Some(caption) = deliver.body.as_mut() {
        *caption = attachments_fallback_text(&files, caption);
    }
}

#[cfg(test)]
mod tests {
    use push_proto::v1::{
        Attachment, AttachmentKind, AttachmentRef, ConversationList, ConversationSummary,
        EntryKind, HistoryPage, Reaction, ReactionEvent, ReactionsSeen, Response,
    };
    use push_proto::v1::{CallAccepted, CallCamera, CallIncoming};

    use super::*;

    fn image() -> Attachment {
        Attachment {
            attachment_id: vec![1; 16],
            media_type: "image/png".to_owned(),
            size: 10,
            width: 1,
            height: 1,
            thumbnail: vec![2; 4],
            sha256: vec![3; 32],
            ..Default::default()
        }
    }

    fn entry(body: Option<&str>, images: usize) -> Deliver {
        Deliver {
            seq: 7,
            body: body.map(|body| body.as_bytes().to_vec()),
            attachments: vec![image(); images],
            ..Deliver::default()
        }
    }

    #[test]
    fn one_image_with_a_caption_becomes_its_label_and_the_caption() {
        let mut deliver = entry(Some("look"), 1);
        rewrite_deliver(&mut deliver);
        assert_eq!(deliver.body.as_deref(), Some(b"[image] look".as_slice()));
        assert!(deliver.attachments.is_empty());
        assert_eq!(deliver.seq, 7);
    }

    #[test]
    fn several_images_without_a_caption_are_counted() {
        let mut deliver = entry(Some(""), 3);
        rewrite_deliver(&mut deliver);
        assert_eq!(deliver.body.as_deref(), Some(b"[3 images]".as_slice()));
        assert!(deliver.attachments.is_empty());
    }

    fn file(name: &str, size: u64) -> Attachment {
        Attachment {
            kind: AttachmentKind::File.into(),
            file_name: name.to_owned(),
            media_type: "application/pdf".to_owned(),
            size,
            sha256: vec![3; 32],
            ..Attachment::default()
        }
    }

    fn mixed(body: Option<&str>) -> Deliver {
        Deliver {
            body: body.map(|body| body.as_bytes().to_vec()),
            attachments: vec![image(), file("a.pdf", 1000), file("b.txt", 20)],
            ..Deliver::default()
        }
    }

    fn shown(attachments: bool, files: bool, deliver: Deliver) -> Deliver {
        let shown = Shown {
            attachments,
            files,
            audit: true,
            reactions: true,
            reactions_seen: true,
            video: false,
            contact_refusals: true,
            computers: true,
        };
        let Body::Deliver(deliver) = shown.apply(Body::Deliver(deliver)) else {
            panic!("still a deliver");
        };
        deliver
    }

    #[test]
    fn a_client_with_images_but_not_files_keeps_the_images_and_reads_the_files_as_text() {
        let deliver = shown(true, false, mixed(Some("see")));
        assert_eq!(deliver.attachments, vec![image()]);
        let expected = "[file: a.pdf, 1 KB] [file: b.txt, 20 B] see";
        assert_eq!(deliver.body.as_deref(), Some(expected.as_bytes()));
    }

    #[test]
    fn a_client_without_attachments_reads_images_and_files_as_text() {
        for files in [false, true] {
            let deliver = shown(false, files, mixed(Some("see")));
            assert!(deliver.attachments.is_empty());
            let expected = "[image] [file: a.pdf, 1 KB] [file: b.txt, 20 B] see";
            assert_eq!(deliver.body.as_deref(), Some(expected.as_bytes()));
        }
    }

    #[test]
    fn a_client_with_files_gets_the_entry_as_it_is_and_a_deleted_one_keeps_no_body() {
        let original = mixed(Some("see"));
        assert_eq!(shown(true, true, original.clone()), original);
        let deleted = shown(true, false, mixed(None));
        assert_eq!((deleted.body, deleted.attachments.len()), (None, 1));
        let images_only = Deliver {
            attachments: vec![image()],
            ..Deliver::default()
        };
        assert_eq!(shown(true, false, images_only.clone()), images_only);
    }

    #[test]
    fn a_send_with_attachments_from_a_connection_without_them_is_refused() {
        let with = |attachments: bool| Shown {
            attachments,
            files: false,
            audit: true,
            reactions: true,
            reactions_seen: true,
            video: false,
            contact_refusals: true,
            computers: true,
        };
        let send = |count: usize| SendFrame {
            client_msg_id: vec![9; 16],
            attachments: vec![AttachmentRef::default(); count],
            ..SendFrame::default()
        };
        let error = with(false).refuse(&send(1)).unwrap();
        assert_eq!(error.code(), ErrorCode::NotAvailable);
        assert_eq!(error.client_msg_id, Some(vec![9; 16]));
        assert!(!error.retryable);
        assert_eq!(with(false).refuse(&send(0)), None);
        assert_eq!(with(true).refuse(&send(1)), None);
    }

    #[test]
    fn an_entry_without_attachments_is_unchanged() {
        let original = entry(Some("plain"), 0);
        let mut deliver = original.clone();
        rewrite_deliver(&mut deliver);
        assert_eq!(deliver, original);
    }

    #[test]
    fn a_deleted_entry_keeps_no_body() {
        let mut deliver = entry(None, 2);
        rewrite_deliver(&mut deliver);
        assert_eq!(deliver.body, None);
        assert!(deliver.attachments.is_empty());
    }

    #[test]
    fn a_deliver_of_the_largest_message_fits_a_frame_whole_and_as_fallback() {
        let mut deliver = Deliver {
            conversation_id: vec![1; 16],
            seq: i64::MAX,
            message_id: vec![2; 16],
            client_msg_id: vec![3; 16],
            sender_id: vec![4; 16],
            body: Some(vec![b'x'; push_domain::MAX_TEXT_BYTES]),
            client_ts: Some(i64::MAX),
            server_ts: i64::MAX,
            edited_at: Some(i64::MAX),
            edit_seq: Some(i64::MAX),
            ..Deliver::default()
        };
        let largest_image = Attachment {
            media_type: "image/jpeg".to_owned(),
            size: u64::MAX,
            width: u32::MAX,
            height: u32::MAX,
            thumbnail: vec![5; 8 * 1024],
            ..image()
        };
        let longest_file = Attachment {
            size: u64::MAX,
            file_name: "n".repeat(255),
            ..file("", 0)
        };
        let reaction = Reaction {
            user_id: vec![6; 16],
            emoji: "x".repeat(push_domain::MAX_EMOJI_BYTES),
            rev: i64::MAX,
        };
        deliver.reactions = vec![reaction; 200];
        deliver.attachments = vec![largest_image; push_domain::MAX_ATTACHMENTS_PER_MESSAGE];
        deliver
            .attachments
            .extend(vec![longest_file; push_domain::MAX_FILES_PER_MESSAGE]);
        let whole = push_proto::encode_frame(push_proto::v1::frame::Body::Deliver(deliver.clone()));
        assert!(
            whole.len() < push_proto::MAX_FRAME_BYTES,
            "{} bytes",
            whole.len()
        );
        let mut half = deliver.clone();
        rewrite_files(&mut half);
        let half = push_proto::encode_frame(push_proto::v1::frame::Body::Deliver(half));
        assert!(
            half.len() < push_proto::MAX_FRAME_BYTES,
            "{} bytes",
            half.len()
        );
        rewrite_deliver(&mut deliver);
        let text = push_proto::encode_frame(push_proto::v1::frame::Body::Deliver(deliver));
        assert!(
            text.len() < push_proto::MAX_FRAME_BYTES,
            "{} bytes",
            text.len()
        );
    }

    #[test]
    fn every_entry_of_a_history_page_is_rewritten() {
        let page = Response {
            request_id: 4,
            body: Some(response::Body::History(HistoryPage {
                entries: vec![entry(Some("a"), 1), entry(Some("b"), 0), entry(None, 1)],
                ..HistoryPage::default()
            })),
        };
        let shown = Shown {
            attachments: false,
            files: false,
            audit: true,
            reactions: true,
            reactions_seen: true,
            video: false,
            contact_refusals: true,
            computers: true,
        };
        let Body::Response(page) = shown.apply(Body::Response(page)) else {
            panic!("still a response");
        };
        let Some(response::Body::History(history)) = page.body else {
            panic!("still a history page");
        };
        let bodies: Vec<_> = history
            .entries
            .iter()
            .map(|entry| entry.body.clone())
            .collect();
        assert_eq!(
            bodies,
            vec![Some(b"[image] a".to_vec()), Some(b"b".to_vec()), None]
        );
        assert!(
            history
                .entries
                .iter()
                .all(|entry| entry.attachments.is_empty())
        );
    }

    fn reacted(reactions: Vec<Reaction>, reaction_rev: Option<i64>) -> [Body; 2] {
        let entry = Deliver {
            reactions,
            ..entry(Some("hi"), 0)
        };
        let page = Response {
            request_id: 4,
            body: Some(response::Body::History(HistoryPage {
                entries: vec![entry.clone()],
                has_more: true,
                reaction_rev,
            })),
        };
        [Body::Deliver(entry), Body::Response(page)]
    }

    #[test]
    fn a_client_without_reactions_gets_the_same_bytes_as_before_them() {
        let reaction = Reaction {
            user_id: vec![6; 16],
            emoji: "\u{1f44d}".to_owned(),
            rev: 3,
        };
        let with = reacted(vec![reaction], Some(3));
        let before = reacted(Vec::new(), None);
        let client = |reactions: bool| Shown {
            attachments: true,
            files: true,
            audit: true,
            reactions,
            reactions_seen: reactions,
            video: false,
            contact_refusals: true,
            computers: true,
        };
        for (body, before) in with.iter().zip(before) {
            let old = push_proto::encode_frame(client(false).apply(body.clone()));
            assert_eq!(old, push_proto::encode_frame(before));
            assert_eq!(client(true).apply(body.clone()), *body);
        }
        let event = Body::ReactionEvent(ReactionEvent::default());
        assert!(client(true).takes(&event) && !client(false).takes(&event));
        assert!(client(false).takes(&with[0]));
    }

    #[test]
    fn a_client_without_unseen_reactions_gets_the_same_bytes_as_before_them() {
        let list = |unseen_reaction, unseen_reactions| {
            let chat = ConversationSummary {
                conversation_id: vec![5; 16],
                unseen_reaction,
                unseen_reactions,
                ..ConversationSummary::default()
            };
            Body::Response(Response {
                request_id: 4,
                body: Some(response::Body::Conversations(ConversationList {
                    conversations: vec![chat],
                })),
            })
        };
        let client = |reactions_seen: bool| Shown {
            attachments: true,
            files: true,
            audit: true,
            reactions: true,
            reactions_seen,
            video: false,
            contact_refusals: true,
            computers: true,
        };
        let with = list(Some(ReactionEvent::default()), 3);
        let old = push_proto::encode_frame(client(false).apply(with.clone()));
        assert_eq!(old, push_proto::encode_frame(list(None, 0)));
        assert_eq!(client(true).apply(with.clone()), with);
        let seen = Body::ReactionsSeen(ReactionsSeen::default());
        assert!(client(true).takes(&seen) && !client(false).takes(&seen));
    }

    const RECORDED: &str = concat!(
        r#"{"v":1,"type":"audit_recording","actor":"00000000-0000-0000-0000-000000000000","#,
        r#""recorded":true,"retention_days":30,"reason":"member_audited"}"#
    );

    fn system(body: &str) -> Deliver {
        Deliver {
            sender_id: vec![7; 16],
            kind: EntryKind::System.into(),
            content_type: ContentType::SystemEvent.into(),
            body: Some(body.as_bytes().to_vec()),
            ..Deliver::default()
        }
    }

    #[test]
    fn an_audit_entry_reaches_an_old_client_as_a_text() {
        let old = Shown {
            attachments: true,
            files: true,
            audit: false,
            reactions: true,
            reactions_seen: true,
            video: false,
            contact_refusals: true,
            computers: true,
        };
        let Body::Deliver(text) = old.apply(Body::Deliver(system(RECORDED))) else {
            panic!("still a deliver");
        };
        assert_eq!(text.content_type(), ContentType::Text);
        assert_eq!(text.kind(), EntryKind::System);
        assert_eq!(text.sender_id, vec![0; 16], "from no member");
        let expected = "This conversation is recorded for audit. Retention: 30 days.";
        assert_eq!(text.body.as_deref(), Some(expected.as_bytes()));
        let stopped = RECORDED.replace(r#""recorded":true"#, r#""recorded":false"#);
        let mut entry = system(&stopped);
        rewrite_audit(&mut entry);
        let expected = "This conversation is no longer recorded for audit.";
        assert_eq!(entry.body.as_deref(), Some(expected.as_bytes()));
    }

    #[test]
    fn other_entries_and_new_clients_keep_the_audit_entry() {
        let new = Shown {
            attachments: true,
            files: true,
            audit: true,
            reactions: true,
            reactions_seen: true,
            video: false,
            contact_refusals: true,
            computers: true,
        };
        let original = Body::Deliver(system(RECORDED));
        assert_eq!(new.apply(original.clone()), original);
        let left = r#"{"v":1,"type":"member_left","actor":"00000000-0000-0000-0000-000000000001"}"#;
        let later = RECORDED.replace(r#""v":1"#, r#""v":2"#);
        let mut text = system(RECORDED);
        text.set_content_type(ContentType::Text);
        for kept in [system(left), system(&later), text, Deliver::default()] {
            let mut entry = kept.clone();
            rewrite_audit(&mut entry);
            assert_eq!(entry, kept);
        }
        let other = Body::Pong(push_proto::v1::Pong {});
        assert_eq!(new.apply(other.clone()), other);
    }

    #[test]
    fn a_client_without_video_gets_the_call_frames_from_before_it() {
        let client = |video: bool| Shown {
            attachments: true,
            files: true,
            audit: true,
            reactions: true,
            reactions_seen: true,
            video,
            contact_refusals: true,
            computers: true,
        };
        let media = |kinds: &[CallMedia]| kinds.iter().copied().map(i32::from).collect();
        let ring = |media, takes_video| {
            Body::CallIncoming(CallIncoming {
                media,
                takes_video,
                ..CallIncoming::default()
            })
        };
        let answered = |takes_video| {
            Body::CallAccepted(CallAccepted {
                takes_video,
                ..CallAccepted::default()
            })
        };
        let video_ring = ring(media(&[CallMedia::Audio, CallMedia::Video]), true);
        let sound_ring = ring(media(&[CallMedia::Audio]), false);

        for frame in [video_ring.clone(), answered(true), answered(false)] {
            assert_eq!(client(true).apply(frame.clone()), frame);
        }
        assert_eq!(client(false).apply(video_ring), sound_ring);
        assert_eq!(client(false).apply(answered(true)), answered(false));
        let camera = Body::PeerCallCamera(CallCamera::default());
        assert!(client(true).takes(&camera) && !client(false).takes(&camera));
    }
}
