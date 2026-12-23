//! File attachments in a send: the file side is read back with the message, a quarantined
//! file is refused, and a message carries up to the configured number of files.

use push_domain::attachments::BlobRecord;
use push_domain::{
    Attachment, AttachmentFileStore, AttachmentId, AttachmentKind, AttachmentStore, Clock,
    ConversationId, DomainError, FileMeta, FileUpload, Quota, ScanState, SendMessage, StorageQuota,
    Store, ValidationError,
};

use super::attachments::{images, upload};
use crate::{Backend, Case, Person, World, case_list};

const FILES_PER_MESSAGE: usize = 6;

/// A world whose messages may carry `FILES_PER_MESSAGE` files, and a direct chat in it.
async fn chat<B: Backend>(backend: &B) -> (World<B::Store>, Person, Person, ConversationId) {
    let mut world = World::with_attachments(backend).await;
    world.svc = world.svc.with_max_files_per_message(FILES_PER_MESSAGE);
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    (world, alice, bob, chat)
}

/// An unclaimed file of `person` named `name`, in `scan_state`.
async fn file<S: Store + Clone>(
    world: &World<S>,
    person: &Person,
    name: &str,
    scan_state: ScanState,
) -> AttachmentId {
    let now = world.clock.now();
    let attachment = Attachment {
        id: AttachmentId::new(),
        uploader: person.user,
        conversation: None,
        message: None,
        ordinal: 0,
        media_type: "application/pdf".into(),
        size: 4,
        width: 0,
        height: 0,
        sha256: vec![9; 32],
        thumbnail: Vec::new(),
        created_at: now,
        claimed_at: None,
        file: FileMeta::default(),
    };
    let id = attachment.id;
    let meta = FileMeta {
        kind: AttachmentKind::File,
        file_name: name.into(),
        scan_state,
        upload_sha256: Some(vec![9; 32]),
    };
    let stored = FileUpload {
        attachment,
        blob: BlobRecord::postgres(id),
        meta,
        storage: StorageQuota::default(),
        max_file_bytes: 0,
        session: None,
    };
    world.store.reserve_blob(id).await.unwrap();
    let quota = Quota {
        uploads_per_hour: 1_000,
        bytes_per_day: 1 << 40,
    };
    world.store.put_file(stored, &quota, 4, now).await.unwrap();
    id
}

async fn a_message_reads_back_the_file_side_of_its_attachments<B: Backend>(backend: &B) {
    let (world, alice, _bob, chat) = chat(backend).await;
    let image = upload(&world, &alice).await;
    let pending = file(&world, &alice, "report.pdf", ScanState::Pending).await;
    let receipt = world
        .svc
        .send_message(images(&alice, chat, "both", &[pending, image]))
        .await
        .unwrap();

    let found = world
        .svc
        .attachments_for(&[receipt.message_id])
        .await
        .unwrap();
    let sides: Vec<_> = found[&receipt.message_id]
        .iter()
        .map(|attachment| attachment.file.clone())
        .collect();
    assert_eq!(sides[0].kind, AttachmentKind::File);
    assert_eq!(sides[0].file_name, "report.pdf");
    assert_eq!(sides[0].scan_state, ScanState::Pending);
    assert_eq!(sides[1], FileMeta::default());
}

async fn a_quarantined_file_cannot_be_sent<B: Backend>(backend: &B) {
    let (world, alice, _bob, chat) = chat(backend).await;
    let bad = file(&world, &alice, "bad.pdf", ScanState::Pending).await;
    assert!(
        world
            .store
            .set_scan_state(
                bad,
                ScanState::Pending,
                ScanState::Quarantined,
                world.clock.now()
            )
            .await
            .unwrap()
    );

    assert_eq!(
        world
            .svc
            .send_message(images(&alice, chat, "look", &[bad]))
            .await,
        Err(DomainError::AttachmentBlocked)
    );
    // Nothing was appended and the upload stayed unclaimed.
    assert_eq!(world.send(&alice, chat, "next").await.seq, 1);
    assert_eq!(world.store.get(bad).await.unwrap().unwrap().message, None);
}

async fn files_count_up_to_the_limit_while_images_keep_four<B: Backend>(backend: &B) {
    let (world, alice, _bob, chat) = chat(backend).await;
    let mut files = Vec::new();
    for index in 0..=FILES_PER_MESSAGE {
        files.push(file(&world, &alice, &format!("{index}.pdf"), ScanState::None).await);
    }
    let refused =
        |what, max| DomainError::Invalid(ValidationError::TooManyAttachments { what, max });
    assert_eq!(
        world
            .svc
            .send_message(images(&alice, chat, "seven", &files))
            .await,
        Err(refused("files", FILES_PER_MESSAGE))
    );
    let mut five_images = Vec::new();
    for _ in 0..5 {
        five_images.push(upload(&world, &alice).await);
    }
    assert_eq!(
        world
            .svc
            .send_message(images(&alice, chat, "five", &five_images))
            .await,
        Err(refused("images", 4))
    );
    let mut mixed = five_images[..4].to_vec();
    mixed.extend(&files[..FILES_PER_MESSAGE]);
    assert!(
        world
            .svc
            .send_message(images(&alice, chat, "ten", &mixed))
            .await
            .is_ok()
    );
}

async fn a_connection_without_the_file_capability_cannot_send_a_file<B: Backend>(backend: &B) {
    let (world, alice, _bob, chat) = chat(backend).await;
    let file = file(&world, &alice, "a.pdf", ScanState::None).await;
    let image = upload(&world, &alice).await;
    let without = |ids: &[AttachmentId]| SendMessage {
        files_allowed: false,
        ..images(&alice, chat, "x", ids)
    };
    assert!(matches!(
        world.svc.send_message(without(&[file])).await,
        Err(DomainError::NotAvailable(_))
    ));
    assert_eq!(world.send(&alice, chat, "next").await.seq, 1);
    assert!(world.svc.send_message(without(&[image])).await.is_ok());
    assert!(
        world
            .svc
            .send_message(images(&alice, chat, "y", &[file]))
            .await
            .is_ok()
    );
}

async fn too_many_attachments_overall_are_refused_before_any_claim<B: Backend>(backend: &B) {
    let (world, alice, _bob, chat) = chat(backend).await;
    let ids = vec![AttachmentId::new(); 4 + FILES_PER_MESSAGE + 1];
    assert_eq!(
        world
            .svc
            .send_message(images(&alice, chat, "many", &ids))
            .await,
        Err(DomainError::Invalid(ValidationError::TooManyAttachments {
            what: "attachments",
            max: 4 + FILES_PER_MESSAGE
        }))
    );
}

pub(super) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        a_message_reads_back_the_file_side_of_its_attachments,
        a_quarantined_file_cannot_be_sent,
        a_connection_without_the_file_capability_cannot_send_a_file,
        files_count_up_to_the_limit_while_images_keep_four,
        too_many_attachments_overall_are_refused_before_any_claim,
    ]
}
