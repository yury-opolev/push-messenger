//! The outbox's uploads, as the engine drives them: which rows to upload, what a finished
//! or failed upload does to its row, and the one re-upload of a send the server refused
//! because its uploads were gone.

use std::time::Duration;

use push_domain::ClientMsgId;
use push_proto::v1;
use push_proto::v1::frame::Body;

use super::{Engine, UPLOAD_REFUSALS};
use crate::SdkError;
use crate::connection::Offered;
use crate::model::Event;
use crate::policy::Backoff;
use crate::store::outbox::PendingImage;
use crate::upload::UploadOutcome;

impl Engine {
    /// What the connection about to start serves of attachments, files and reactions; set before
    /// [`Engine::start`].
    pub fn set_offers(&mut self, offered: Offered) {
        self.attachments = offered.attachments;
        self.files = offered.files;
        self.reactions.serve(offered.reactions);
    }

    /// Whether every attachment of an outbox row can go on this connection.
    pub(super) fn takes(&self, rows: &[PendingImage]) -> bool {
        rows.iter().all(|row| {
            if row.file {
                self.files
            } else {
                self.attachments
            }
        })
    }

    /// The outbox rows whose attachments to upload now, each once: the connection uploads
    /// them and reports with [`Engine::on_uploaded`].
    pub fn take_uploads(&mut self) -> Vec<ClientMsgId> {
        std::mem::take(&mut self.uploads)
    }

    /// The attachments of outbox row `id` were uploaded, or could not be.
    pub fn on_uploaded(
        &mut self,
        id: ClientMsgId,
        outcome: UploadOutcome,
        now_ms: i64,
        out: &mut Vec<Body>,
    ) {
        match outcome {
            UploadOutcome::Done => {
                self.upload_failures.remove(&id);
                if let Err(error) = self.shared.store().retry_at(id, now_ms) {
                    tracing::warn!(code = error.code(), "could not queue an uploaded message");
                }
            }
            UploadOutcome::Retry { retry_after_s } => {
                let failures = self.upload_failures.entry(id).or_insert(0);
                let delay = match retry_after_s {
                    Some(seconds) => Duration::from_secs(u64::from(seconds)),
                    None => Backoff::OUTBOX.delay(*failures),
                };
                *failures = failures.saturating_add(1);
                let at = now_ms + i64::try_from(delay.as_millis()).unwrap_or(i64::MAX / 2);
                if let Err(error) = self.shared.store().retry_at(id, at) {
                    tracing::warn!(code = error.code(), "could not schedule an upload");
                }
            }
            UploadOutcome::Failed(error) => self.give_up(id, &error),
        }
        self.pump(now_ms, out);
    }

    /// Outbox row `id` cannot be sent: it leaves the outbox (with whatever depended on
    /// it) and the UI is told.
    pub(super) fn give_up(&mut self, id: ClientMsgId, error: &SdkError) {
        self.forget_uploads(id);
        let removed = self.shared.store().refused(id);
        match removed {
            Ok(removed) => {
                for row in removed {
                    self.shared.emit(Event::SendFailed {
                        conversation_id: row.conversation_id,
                        client_msg_id: row.client_msg_id,
                        kind: row.kind,
                        error: error.clone(),
                    });
                }
            }
            Err(error) => tracing::warn!(code = error.code(), "could not record a failed send"),
        }
    }

    pub(super) fn forget_uploads(&mut self, id: ClientMsgId) {
        self.upload_failures.remove(&id);
        self.reuploaded.remove(&id);
    }

    /// A send refused because its uploads are gone (expired or collected):
    /// the attachments are uploaded again and the message sent with the same
    /// `client_msg_id`, once. Whether it was.
    pub(super) fn reupload(&mut self, id: ClientMsgId, error: &v1::Error, now_ms: i64) -> bool {
        let legacy_reason = error
            .message
            .strip_prefix("invalid input: ")
            .unwrap_or(&error.message);
        let refused_uploads = error.code() == v1::ErrorCode::AttachmentExpired
            || (error.code() == v1::ErrorCode::Invalid && UPLOAD_REFUSALS.contains(&legacy_reason));
        if !refused_uploads || self.reuploaded.contains(&id) {
            return false;
        }
        let mut store = self.shared.store();
        let has_images = store
            .outbox_images(id)
            .is_ok_and(|images| !images.is_empty());
        if !has_images {
            return false;
        }
        match store
            .clear_uploads(id)
            .and_then(|()| store.retry_at(id, now_ms))
        {
            Ok(()) => {
                drop(store);
                tracing::info!(
                    reason = error.message,
                    "uploading a message's attachments again"
                );
                self.reuploaded.insert(id);
                true
            }
            Err(failure) => {
                tracing::warn!(code = failure.code(), "could not upload attachments again");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use push_proto::v1::{self, EntryKind};

    use super::*;
    use crate::engine::tests::fixture;
    use crate::files::{FileSource, QueuedFile};
    use crate::store::tests::{attachment, entry};

    fn file(state: v1::ScanState) -> v1::Attachment {
        v1::Attachment {
            kind: v1::AttachmentKind::File.into(),
            file_name: "a.pdf".to_owned(),
            scan_state: state.into(),
            ..attachment(3)
        }
    }

    #[test]
    fn a_scan_verdict_arrives_as_the_same_entry_and_is_reported_as_an_edit() {
        let mut f = fixture();
        let mut pending = entry(f.conversation, f.peer, 1, EntryKind::Message);
        pending.attachments = vec![file(v1::ScanState::Pending)];
        f.frame(Body::Deliver(pending.clone()));
        assert!(matches!(&f.events()[..], [Event::MessageAdded(_), ..]));

        let mut clean = pending.clone();
        clean.attachments = vec![file(v1::ScanState::Clean)];
        clean.attachments[0].attachment_id = pending.attachments[0].attachment_id.clone();
        f.frame(Body::Deliver(clean));
        let events = f.events();
        let [Event::MessageEdited(message)] = &events[..] else {
            panic!("one update, no duplicate: {events:?}");
        };
        assert_eq!(
            message.attachments[0].scan_state,
            crate::files::ScanState::Clean
        );
        f.frame(Body::Deliver(pending));
        assert!(f.events().is_empty(), "a replayed Pending is dropped");
    }

    #[test]
    fn rows_with_files_wait_for_the_file_capability_images_for_theirs() {
        let mut f = fixture();
        let rows = |file: bool| {
            [PendingImage {
                ordinal: 0,
                upload: None,
                file,
            }]
        };
        assert!(f.engine.takes(&[]));
        assert!(!f.engine.takes(&rows(false)) && !f.engine.takes(&rows(true)));
        f.engine.set_offers(Offered {
            attachments: true,
            files: false,
            reactions: false,
        });
        assert!(f.engine.takes(&rows(false)) && !f.engine.takes(&rows(true)));
        f.engine.set_offers(Offered {
            attachments: false,
            files: true,
            reactions: false,
        });
        assert!(!f.engine.takes(&rows(false)) && f.engine.takes(&rows(true)));
    }

    #[test]
    fn a_file_the_connection_does_not_take_fails_its_message_and_nothing_is_uploaded() {
        let mut f = fixture();
        let id = ClientMsgId::new();
        let queued = QueuedFile {
            name: "a.txt".to_owned(),
            source: FileSource::Bytes(vec![1]),
            size: 1,
            session: None,
        };
        f.shared
            .store()
            .queue_files(f.conversation, id, "", &[queued], 1)
            .unwrap();
        f.engine.set_offers(Offered {
            attachments: true,
            files: false,
            reactions: false,
        });
        let mut out = Vec::new();
        f.engine.start(0, &mut out);
        assert!(f.engine.take_uploads().is_empty());
        let failed = f.events().into_iter().any(|event| {
            matches!(event, Event::SendFailed { error, .. } if error.code() == "not_available")
        });
        assert!(failed);
    }

    /// The answer to a message between agents above the limit: a rate limit with a wait that
    /// the server calls final. The app decides whether it sends the message again.
    #[test]
    fn a_rate_limit_that_is_final_takes_the_message_out_of_the_queue() {
        let mut f = fixture();
        let id = ClientMsgId::new();
        let queued = f.shared.store().queue_send(f.conversation, id, "hi", 1);
        queued.unwrap();
        let mut out = Vec::new();
        f.engine.start(0, &mut out);
        assert!(out.iter().any(|body| matches!(body, Body::Send(_))));

        let (_, out) = f.frame(Body::Error(v1::Error {
            code: v1::ErrorCode::RateLimited.into(),
            message: "too many messages".to_owned(),
            retryable: false,
            retry_after_s: Some(90),
            client_msg_id: Some(id.0.as_bytes().to_vec()),
            ..Default::default()
        }));

        assert_eq!(out, []);
        assert!(f.shared.store().outbox_row(id).unwrap().is_none());
        assert_eq!(f.engine.retry_due(0), None);
        let events = f.events();
        let [Event::SendFailed { error, .. }] = &events[..] else {
            panic!("one SendFailed, not {events:?}");
        };
        let SdkError::Server {
            retryable,
            retry_after_s,
            ..
        } = error
        else {
            panic!("the server's error, not {error:?}");
        };
        assert_eq!(error.code(), "rate_limited");
        assert_eq!((*retryable, *retry_after_s), (false, Some(90)));
    }
}
