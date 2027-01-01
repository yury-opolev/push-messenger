//! The live update of a file's scan state: the entry that carries it, as a `Deliver` for each
//! member's connections.

use push_domain::Event;
use push_proto::internal::v1::notification::Kind;

use crate::attachments::wire;
use crate::blocklist::HashBlocklist;
use crate::convert::deliver;
use crate::notify::message;

/// The notifications of an event that tells members of an updated entry; none for any other.
/// A preview of an image on `blocklist` is left out, as on every other way to a client.
pub(crate) fn notifications(
    event: &Event,
    blocklist: Option<&HashBlocklist>,
) -> Vec<(String, Vec<u8>)> {
    let Event::EntryUpdated {
        to,
        entry,
        attachments,
        reactions,
    } = event
    else {
        return Vec::new();
    };
    let mut shown = deliver((**entry).clone());
    shown.attachments = (attachments.iter().cloned())
        .map(|attachment| wire::attachment(attachment, blocklist))
        .collect();
    shown.reactions = crate::reactions::listed(reactions.clone());
    to.iter()
        .map(|user| message(user.0, Kind::EntryUpdated(shown.clone())))
        .collect()
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use prost::Message;
    use push_domain::{
        Attachment, AttachmentId, AttachmentKind, ClientMsgId, ContentType, ConversationId, Entry,
        EntryKind, FileMeta, MessageId, Reaction, ScanState, UserId,
    };
    use push_proto::internal::v1::Notification;
    use push_proto::notify_channel;
    use push_proto::v1;

    use super::*;

    fn entry() -> Entry {
        Entry {
            conversation_id: ConversationId::new(),
            seq: 7,
            message_id: MessageId::new(),
            client_msg_id: ClientMsgId::new(),
            kind: EntryKind::Message,
            target_seq: None,
            sender_id: UserId::new(),
            sender_device_id: None,
            content_type: ContentType::Text,
            body: Some(b"see".to_vec()),
            client_ts: None,
            server_ts: Utc::now(),
            edited_at: None,
            edit_seq: None,
            deleted_at: None,
            answer_seq: None,
            approvals_off: None,
        }
    }

    fn file(state: ScanState) -> Attachment {
        Attachment {
            id: AttachmentId::new(),
            uploader: UserId::new(),
            conversation: None,
            message: None,
            ordinal: 0,
            media_type: "application/pdf".into(),
            size: 3,
            width: 0,
            height: 0,
            sha256: vec![1; 32],
            thumbnail: Vec::new(),
            created_at: Utc::now(),
            claimed_at: None,
            file: FileMeta {
                kind: AttachmentKind::File,
                file_name: "report.pdf".into(),
                scan_state: state,
                upload_sha256: None,
            },
        }
    }

    #[test]
    fn every_member_gets_the_entry_with_its_files_in_their_new_state() {
        let (alice, bob) = (UserId::new(), UserId::new());
        let entry = entry();
        let seq = entry.seq;
        let reaction = Reaction {
            conversation: entry.conversation_id,
            message: entry.message_id,
            target_seq: seq,
            target_sender: entry.sender_id,
            user: bob,
            emoji: Some("\u{1f44d}".to_owned()),
            rev: 3,
        };
        let event = Event::EntryUpdated {
            to: vec![alice, bob],
            entry: Box::new(entry),
            attachments: vec![file(ScanState::Quarantined)],
            reactions: vec![reaction],
        };

        let sent = notifications(&event, None);

        let channels: Vec<_> = sent.iter().map(|(channel, _)| channel.clone()).collect();
        assert_eq!(channels, [notify_channel(alice.0), notify_channel(bob.0)]);
        for (_, payload) in sent {
            let notification = Notification::decode(payload.as_slice()).unwrap();
            let Some(Kind::EntryUpdated(deliver)) = notification.kind else {
                panic!("not an entry update");
            };
            assert_eq!(deliver.seq, seq);
            assert_eq!(deliver.attachments.len(), 1);
            assert_eq!(
                deliver.attachments[0].scan_state(),
                v1::ScanState::Quarantined
            );
            assert_eq!(deliver.attachments[0].file_name, "report.pdf");
            assert_eq!(deliver.reactions[0].rev, 3);
        }
    }

    fn updated(attachment: Attachment) -> Event {
        Event::EntryUpdated {
            to: vec![UserId::new()],
            entry: Box::new(entry()),
            attachments: vec![attachment],
            reactions: Vec::new(),
        }
    }

    fn shown_preview(event: &Event, blocklist: &HashBlocklist) -> Vec<u8> {
        let sent = notifications(event, Some(blocklist));
        let notification = Notification::decode(sent[0].1.as_slice()).unwrap();
        let Some(Kind::EntryUpdated(deliver)) = notification.kind else {
            panic!("not an entry update");
        };
        deliver.attachments[0].thumbnail.clone()
    }

    #[test]
    fn an_image_on_the_blocklist_comes_without_its_preview() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sha256.txt");
        std::fs::write(&path, "07".repeat(32)).unwrap();
        let blocklist = HashBlocklist::load(path).unwrap();
        let image = |sha256: u8, uploaded: Option<u8>| {
            let mut image = file(ScanState::Clean);
            image.thumbnail = vec![9];
            image.sha256 = vec![sha256; 32];
            image.file.upload_sha256 = uploaded.map(|byte| vec![byte; 32]);
            updated(image)
        };

        assert_eq!(shown_preview(&image(1, Some(2)), &blocklist), [9]);
        assert!(shown_preview(&image(7, None), &blocklist).is_empty());
        assert!(shown_preview(&image(1, Some(7)), &blocklist).is_empty());
    }

    #[test]
    fn other_events_are_not_updates() {
        let ring = Event::EntriesAvailable {
            users: vec![UserId::new()],
        };
        assert!(notifications(&ring, None).is_empty());
    }
}
