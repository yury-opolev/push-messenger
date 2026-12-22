//! The fallbacks for clients without a capability. Without `CAPABILITY_ATTACHMENTS` (image
//! attachments design §1), a `Deliver` with attachments loses them, and its body says what
//! it had instead. Without `CAPABILITY_AUDIT_DISCLOSURE` (docs/audit-trail.md), an
//! `audit_recording` system entry becomes a plain text, so every client shows it.

use push_proto::v1::frame::Body;
use push_proto::v1::{ContentType, Deliver, response};
use push_proto::{fallback_text, id_bytes};
use serde::Deserialize;
use uuid::Uuid;

/// What a connection's client shows, as its Identify listed it. A feature it does not show
/// reaches it through the fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    pub attachments: bool,
    pub audit: bool,
}

impl Shown {
    /// `body` as this client may see it.
    pub fn apply(self, mut body: Body) -> Body {
        match &mut body {
            Body::Deliver(deliver) => self.rewrite(deliver),
            Body::Response(response) => {
                if let Some(response::Body::History(history)) = response.body.as_mut() {
                    history
                        .entries
                        .iter_mut()
                        .for_each(|entry| self.rewrite(entry));
                }
            }
            _ => {}
        }
        body
    }

    fn rewrite(self, deliver: &mut Deliver) {
        if !self.attachments {
            rewrite_deliver(deliver);
        }
        if !self.audit {
            rewrite_audit(deliver);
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
/// sets its body to [`fallback_text`]: `[image]` (or `[n images]`), then `" "` and the
/// caption when there is one. A `Deliver` without attachments is left as it is.
pub fn rewrite_deliver(deliver: &mut Deliver) {
    let count = deliver.attachments.len();
    if count == 0 {
        return;
    }
    deliver.attachments.clear();
    let Some(caption) = deliver.body.as_mut() else {
        return;
    };
    *caption = fallback_text(count, caption);
}

#[cfg(test)]
mod tests {
    use push_proto::v1::{Attachment, EntryKind, HistoryPage, Response};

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
            attachments: vec![
                Attachment {
                    media_type: "image/jpeg".to_owned(),
                    size: u64::MAX,
                    width: u32::MAX,
                    height: u32::MAX,
                    thumbnail: vec![5; 8 * 1024],
                    ..image()
                };
                push_domain::MAX_ATTACHMENTS_PER_MESSAGE
            ],
            ..Deliver::default()
        };
        let whole = push_proto::encode_frame(push_proto::v1::frame::Body::Deliver(deliver.clone()));
        assert!(
            whole.len() < push_proto::MAX_FRAME_BYTES,
            "{} bytes",
            whole.len()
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
            audit: true,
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
            audit: false,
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
            audit: true,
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
}
