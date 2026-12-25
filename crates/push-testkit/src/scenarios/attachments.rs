//! Image attachments (spec 2026-12-09 image attachments §1 and §3): uploads claimed by a
//! send, the refusals, the deletes, the quotas, and who may link to or download them.

use std::sync::Arc;

use chrono::TimeDelta;
use push_domain::{
    Attachment, AttachmentId, AttachmentStore, Clock, ContentType, ConversationId, DomainError,
    MessageRef, Messaging, Policy, Quota, SendMessage, SendReceipt, Store, ValidationError,
};

use crate::{Backend, Case, Person, World, case_list, delete, edit, message};

/// An upload of `person`, created now, of `received` bytes.
async fn upload_of<S: Store + Clone>(
    world: &World<S>,
    person: &Person,
    quota: &Quota,
    received: u64,
) -> Result<AttachmentId, DomainError> {
    let now = world.clock.now();
    let attachment = Attachment {
        id: AttachmentId::new(),
        uploader: person.user,
        conversation: None,
        message: None,
        ordinal: 0,
        media_type: "image/webp".into(),
        size: 4,
        width: 32,
        height: 16,
        sha256: vec![9; 32],
        thumbnail: b"tiny".to_vec(),
        created_at: now,
        claimed_at: None,
        file: push_domain::FileMeta::default(),
    };
    let id = attachment.id;
    world.store.reserve_blob(id).await?;
    world
        .store
        .put(
            attachment,
            push_domain::attachments::BlobRecord::postgres(id),
            quota,
            received,
            now,
        )
        .await?;
    Ok(id)
}

pub(super) async fn upload<S: Store + Clone>(world: &World<S>, person: &Person) -> AttachmentId {
    upload_of(world, person, &Quota::default(), 4)
        .await
        .unwrap()
}

/// A text message with these attachments and caption.
pub(super) fn images(
    from: &Person,
    chat: ConversationId,
    caption: &str,
    attachments: &[AttachmentId],
) -> SendMessage {
    SendMessage {
        attachments: attachments.to_vec(),
        ..message(from, chat, ContentType::Text, caption)
    }
}

fn invalid(problem: &'static str) -> DomainError {
    DomainError::Invalid(ValidationError::Attachment(problem))
}

/// Alice and bob in a direct chat, on a service that accepts attachments.
async fn chat<B: Backend>(backend: &B) -> (World<B::Store>, Person, Person, ConversationId) {
    let world = World::with_attachments(backend).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    (world, alice, bob, chat)
}

/// Alice's message at seq 1 with two images, captioned "look".
async fn chat_with_images<B: Backend>(
    backend: &B,
) -> (
    World<B::Store>,
    Person,
    Person,
    ConversationId,
    SendReceipt,
    Vec<AttachmentId>,
) {
    let (world, alice, bob, chat) = chat(backend).await;
    let ids = vec![upload(&world, &alice).await, upload(&world, &alice).await];
    let receipt = world
        .svc
        .send_message(images(&alice, chat, "look", &ids))
        .await
        .unwrap();
    (world, alice, bob, chat, receipt, ids)
}

async fn ids_of<S: Store + Clone>(world: &World<S>, receipt: &SendReceipt) -> Vec<AttachmentId> {
    world
        .svc
        .attachments_for(&[receipt.message_id])
        .await
        .unwrap()
        .remove(&receipt.message_id)
        .unwrap_or_default()
        .iter()
        .map(|attachment| attachment.id)
        .collect()
}

async fn a_message_claims_its_uploads_in_order<B: Backend>(backend: &B) {
    let (world, alice, bob, chat) = chat(backend).await;
    let (first, second) = (upload(&world, &alice).await, upload(&world, &alice).await);

    let receipt = world
        .svc
        .send_message(images(&alice, chat, "look", &[second, first]))
        .await
        .unwrap();
    let entries = world.svc.sync(bob.device, 100).await.unwrap().entries;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].body.as_deref(), Some(&b"look"[..]));

    let found = world
        .svc
        .attachments_for(&[receipt.message_id])
        .await
        .unwrap();
    let list = &found[&receipt.message_id];
    assert_eq!(
        list.iter().map(|a| (a.id, a.ordinal)).collect::<Vec<_>>(),
        [(second, 0), (first, 1)]
    );
    assert!(list.iter().all(|attachment| {
        attachment.conversation == Some(chat)
            && attachment.message == Some(receipt.message_id)
            && attachment.claimed_at == Some(world.clock.now())
    }));
    assert!(
        world
            .svc
            .attachments_for(&[world.send(&alice, chat, "plain").await.message_id])
            .await
            .unwrap()
            .is_empty()
    );
}

/// The caption of a message with attachments may be empty; without attachments the body
/// must not be.
async fn only_a_message_with_attachments_may_have_an_empty_body<B: Backend>(backend: &B) {
    let (world, alice, _bob, chat) = chat(backend).await;
    let image = upload(&world, &alice).await;
    let receipt = world
        .svc
        .send_message(images(&alice, chat, "", &[image]))
        .await
        .unwrap();
    assert_eq!(
        world.entry(chat, receipt.message_id).await.body,
        Some(vec![])
    );

    assert_eq!(
        world.svc.send_message(images(&alice, chat, "", &[])).await,
        Err(ValidationError::EmptyBody.into())
    );
}

async fn another_users_upload_is_refused<B: Backend>(backend: &B) {
    let (world, alice, bob, chat) = chat(backend).await;
    let bobs = upload(&world, &bob).await;
    assert_eq!(
        world
            .svc
            .send_message(images(&alice, chat, "mine?", &[bobs]))
            .await,
        Err(invalid("not your upload"))
    );
    // Nothing was appended, and bob's upload is still his to use.
    assert_eq!(world.send(&alice, chat, "next").await.seq, 1);
    world
        .svc
        .send_message(images(&bob, chat, "mine", &[bobs]))
        .await
        .unwrap();
}

async fn an_upload_used_by_a_message_is_refused<B: Backend>(backend: &B) {
    let (world, alice, _bob, chat, _receipt, ids) = chat_with_images(backend).await;
    assert_eq!(
        world
            .svc
            .send_message(images(&alice, chat, "again", &ids[..1]))
            .await,
        Err(invalid("already used"))
    );
}

async fn an_expired_upload_is_refused<B: Backend>(backend: &B) {
    let (world, alice, _bob, chat) = chat(backend).await;
    let image = upload(&world, &alice).await;
    world.clock.advance(TimeDelta::hours(25));
    assert_eq!(
        world
            .svc
            .send_message(images(&alice, chat, "late", &[image]))
            .await,
        Err(invalid("expired"))
    );
}

async fn an_unknown_upload_is_refused<B: Backend>(backend: &B) {
    let (world, alice, _bob, chat) = chat(backend).await;
    assert_eq!(
        world
            .svc
            .send_message(images(&alice, chat, "?", &[AttachmentId::new()]))
            .await,
        Err(invalid("unknown attachment"))
    );
}

async fn a_message_carries_at_most_four_distinct_attachments<B: Backend>(backend: &B) {
    let (world, alice, _bob, chat) = chat(backend).await;
    let mut ids = Vec::new();
    for _ in 0..5 {
        ids.push(upload(&world, &alice).await);
    }
    assert_eq!(
        world
            .svc
            .send_message(images(&alice, chat, "five", &ids))
            .await,
        Err(DomainError::Invalid(ValidationError::TooManyAttachments {
            what: "attachments",
            max: 4
        }))
    );
    assert_eq!(
        world
            .svc
            .send_message(images(&alice, chat, "twice", &[ids[0], ids[1], ids[0]]))
            .await,
        Err(invalid("an attachment is referenced twice"))
    );
    let four = world
        .svc
        .send_message(images(&alice, chat, "four", &ids[..4]))
        .await
        .unwrap();
    assert_eq!(ids_of(&world, &four).await, ids[..4]);
}

async fn only_a_text_message_carries_attachments<B: Backend>(backend: &B) {
    let (world, alice, _bob, chat) = chat(backend).await;
    let image = upload(&world, &alice).await;
    let rich = SendMessage {
        attachments: vec![image],
        ..message(&alice, chat, ContentType::Rich, "{}")
    };
    assert_eq!(
        world.svc.send_message(rich).await,
        Err(invalid("only a text message carries attachments"))
    );
}

async fn attachments_are_not_available_when_disabled<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let image = upload(&world, &alice).await;
    assert!(matches!(
        world
            .svc
            .send_message(images(&alice, chat, "look", &[image]))
            .await,
        Err(DomainError::NotAvailable(_))
    ));
    assert!(!world.svc.attachments_enabled());
}

/// A retry returns the original receipt and claims nothing again.
async fn a_retry_returns_the_original_receipt<B: Backend>(backend: &B) {
    let (world, alice, _bob, chat) = chat(backend).await;
    let image = upload(&world, &alice).await;
    let command = images(&alice, chat, "look", &[image]);
    let first = world.svc.send_message(command.clone()).await.unwrap();
    let claimed = world.store.get(image).await.unwrap();
    world.clock.advance(TimeDelta::minutes(5));

    assert_eq!(world.svc.send_message(command).await, Ok(first.clone()));
    assert_eq!(world.store.get(image).await.unwrap(), claimed);
    assert_eq!(ids_of(&world, &first).await, [image]);
}

/// A retry still gets its original receipt after the server stopped accepting attachments;
/// a new send with attachments is then `NotAvailable`.
async fn a_retry_after_attachments_are_switched_off_returns_the_original_receipt<B: Backend>(
    backend: &B,
) {
    let (world, alice, _bob, chat) = chat(backend).await;
    let image = upload(&world, &alice).await;
    let command = images(&alice, chat, "look", &[image]);
    let first = world.svc.send_message(command.clone()).await.unwrap();

    let off = Messaging::with_policy(
        world.store.clone(),
        Arc::clone(&world.clock),
        Arc::clone(&world.notifier),
        Policy::default(),
    )
    .with_attachments(false);
    assert_eq!(off.send_message(command).await, Ok(first));
    let another = upload(&world, &alice).await;
    assert!(matches!(
        off.send_message(images(&alice, chat, "new", &[another]))
            .await,
        Err(DomainError::NotAvailable(_))
    ));
}

/// The upload log is apart from the uploads: deleting a message gives no quota back.
async fn deleting_a_message_keeps_the_quota_usage<B: Backend>(backend: &B) {
    let (world, alice, _bob, chat, receipt, _ids) = chat_with_images(backend).await;
    let now = world.clock.now();
    let before = world.store.quota_usage(alice.user, now).await.unwrap();
    assert_eq!(before.uploads_last_hour, 2);
    world
        .svc
        .delete_message(delete(&alice, chat, MessageRef::Id(receipt.message_id)))
        .await
        .unwrap();
    assert_eq!(world.store.quota_usage(alice.user, now).await, Ok(before));
}

async fn deleting_a_message_deletes_its_attachments<B: Backend>(backend: &B) {
    let (world, alice, bob, chat, receipt, ids) = chat_with_images(backend).await;
    assert!(
        world
            .svc
            .download_target(ids[0], bob.user)
            .await
            .unwrap()
            .is_some()
    );
    world
        .svc
        .delete_message(delete(&alice, chat, MessageRef::Id(receipt.message_id)))
        .await
        .unwrap();

    assert!(ids_of(&world, &receipt).await.is_empty());
    for id in &ids {
        assert_eq!(world.store.get(*id).await, Ok(None));
        assert_eq!(world.store.blob_record(*id).await, Ok(None));
        assert_eq!(world.svc.download_target(*id, bob.user).await, Ok(None));
    }
}

async fn deleting_a_user_deletes_their_uploads<B: Backend>(backend: &B) {
    let (world, alice, bob, _chat, _receipt, ids) = chat_with_images(backend).await;
    let unclaimed = upload(&world, &alice).await;
    let bobs = upload(&world, &bob).await;

    world.svc.user_deleted(alice.user).await.unwrap();
    for id in ids.iter().chain([&unclaimed]) {
        assert_eq!(world.store.get(*id).await, Ok(None));
    }
    let now = world.clock.now();
    assert_eq!(
        world
            .store
            .quota_usage(alice.user, now)
            .await
            .unwrap()
            .uploads_last_hour,
        0
    );
    assert!(world.store.get(bobs).await.unwrap().is_some());
}

/// The 61st upload within an hour waits until the first leaves the hour.
async fn the_hourly_upload_quota_refuses_the_61st_upload<B: Backend>(backend: &B) {
    let (world, alice, _bob, _chat) = chat(backend).await;
    for _ in 0..60 {
        upload(&world, &alice).await;
        world.clock.advance(TimeDelta::seconds(30));
    }
    assert_eq!(
        upload_of(&world, &alice, &Quota::default(), 4).await,
        Err(DomainError::RateLimited {
            retry_after_s: 30 * 60
        })
    );
    world.clock.advance(TimeDelta::minutes(30));
    upload(&world, &alice).await;
}

async fn the_daily_bytes_quota_refuses_too_many_bytes<B: Backend>(backend: &B) {
    let (world, alice, _bob, _chat) = chat(backend).await;
    let mib = 1024 * 1024;
    let quota = Quota::default();
    upload_of(&world, &alice, &quota, 150 * mib).await.unwrap();
    world.clock.advance(TimeDelta::hours(2));
    upload_of(&world, &alice, &quota, 40 * mib).await.unwrap();
    world.clock.advance(TimeDelta::hours(1));
    assert_eq!(
        upload_of(&world, &alice, &quota, 20 * mib).await,
        Err(DomainError::RateLimited {
            retry_after_s: 21 * 3600
        })
    );
    upload_of(&world, &alice, &quota, 10 * mib).await.unwrap();
}

/// A message with attachments may lose its caption; a plain text may not.
async fn an_edit_may_empty_the_caption_of_a_message_with_attachments<B: Backend>(backend: &B) {
    let (world, alice, _bob, chat, receipt, _ids) = chat_with_images(backend).await;
    world.edit(&alice, chat, &receipt, "").await;
    assert_eq!(
        world.entry(chat, receipt.message_id).await.body,
        Some(vec![])
    );

    let plain = world.send(&alice, chat, "plain").await;
    assert_eq!(
        world
            .svc
            .edit_text(edit(&alice, chat, MessageRef::Id(plain.message_id), ""))
            .await,
        Err(ValidationError::EmptyBody.into())
    );
}

async fn a_link_is_for_a_visible_message_and_its_own_attachment<B: Backend>(backend: &B) {
    let (world, alice, bob, chat, receipt, ids) = chat_with_images(backend).await;
    let carol = world.person().await;

    let target = world
        .svc
        .attachment_link_target(bob.user, receipt.message_id, ids[1])
        .await
        .unwrap();
    assert_eq!((target.id, target.ordinal), (ids[1], 1));
    assert!(
        world
            .svc
            .attachment_link_target(alice.user, receipt.message_id, ids[0])
            .await
            .is_ok()
    );
    assert_eq!(
        world
            .svc
            .attachment_link_target(carol.user, receipt.message_id, ids[0])
            .await,
        Err(DomainError::NotMember)
    );
    assert_eq!(
        world.svc.download_target(ids[0], carol.user).await,
        Ok(None)
    );

    let other = world
        .svc
        .send_message(images(
            &alice,
            chat,
            "other",
            &[upload(&world, &alice).await],
        ))
        .await
        .unwrap();
    let other_id = ids_of(&world, &other).await[0];
    assert_eq!(
        world
            .svc
            .attachment_link_target(bob.user, receipt.message_id, other_id)
            .await,
        Err(DomainError::TargetNotFound)
    );
    assert_eq!(
        world
            .svc
            .attachment_link_target(bob.user, receipt.message_id, AttachmentId::new())
            .await,
        Err(DomainError::TargetNotFound)
    );
    let plain = world.send(&alice, chat, "plain").await;
    assert_eq!(
        world
            .svc
            .attachment_link_target(bob.user, plain.message_id, ids[0])
            .await,
        Err(DomainError::TargetNotFound)
    );

    // A seq outside bob's visible range is not his to see.
    world.set_visibility(chat, bob.user, 2, None).await;
    assert_eq!(
        world
            .svc
            .attachment_link_target(bob.user, receipt.message_id, ids[0])
            .await,
        Err(DomainError::TargetNotFound)
    );
    assert_eq!(world.svc.download_target(ids[0], bob.user).await, Ok(None));
    assert!(
        world
            .svc
            .download_target(other_id, bob.user)
            .await
            .unwrap()
            .is_some()
    );
}

async fn no_link_for_a_deleted_message<B: Backend>(backend: &B) {
    let (world, alice, bob, chat, receipt, ids) = chat_with_images(backend).await;
    world
        .svc
        .delete_message(delete(&alice, chat, MessageRef::Id(receipt.message_id)))
        .await
        .unwrap();
    assert_eq!(
        world
            .svc
            .attachment_link_target(bob.user, receipt.message_id, ids[0])
            .await,
        Err(DomainError::TargetNotFound)
    );
}

async fn an_unclaimed_upload_cannot_be_downloaded<B: Backend>(backend: &B) {
    let (world, alice, _bob, _chat) = chat(backend).await;
    let image = upload(&world, &alice).await;
    assert_eq!(world.svc.download_target(image, alice.user).await, Ok(None));
    assert_eq!(
        world
            .svc
            .download_target(AttachmentId::new(), alice.user)
            .await,
        Ok(None)
    );
}

async fn a_sign_in_alone_downloads_what_a_link_would<B: Backend>(backend: &B) {
    let (world, alice, bob, chat, receipt, ids) = chat_with_images(backend).await;
    let carol = world.person().await;
    let svc = &world.svc;
    for reader in [&alice, &bob] {
        let found = svc.token_download_target(reader.user, ids[0]).await;
        assert_eq!(found.unwrap().map(|found| found.id), Some(ids[0]));
    }
    let unclaimed = upload(&world, &alice).await;
    for (reader, attachment) in [
        (&carol, ids[0]),
        (&alice, unclaimed),
        (&alice, AttachmentId::new()),
    ] {
        let found = svc.token_download_target(reader.user, attachment).await;
        assert_eq!(found, Ok(None));
    }
    svc.delete_message(delete(&alice, chat, MessageRef::Id(receipt.message_id)))
        .await
        .unwrap();
    let found = svc.token_download_target(bob.user, ids[0]).await;
    assert_eq!(found, Ok(None));
}

/// An owner of two agents in the chat has what either may see, and no other owner has.
async fn an_owner_downloads_what_one_of_their_agents_may_see<B: Backend>(backend: &B) {
    let world = World::with_attachments(backend).await;
    let (owner, other) = (world.person().await, world.person().await);
    let (one, two, chat) = world.agents_chat(&owner).await;
    let image = upload(&world, &one).await;
    let sent = world.svc.send_message(images(&one, chat, "", &[image]));
    sent.await.unwrap();
    let svc = &world.svc;
    let target = async |user| {
        let found = svc.token_download_target(user, image).await.unwrap();
        found.is_some()
    };
    assert!(target(owner.user).await);
    assert!(!target(other.user).await);

    // The message is outside what the first agent sees, then outside both.
    world.set_visibility(chat, one.user, 2, None).await;
    assert!(target(owner.user).await);
    world.set_visibility(chat, two.user, 2, None).await;
    assert!(!target(owner.user).await);

    world.set_visibility(chat, two.user, 1, None).await;
    assert!(target(owner.user).await);
    svc.user_deleted(two.user).await.unwrap();
    assert!(!target(owner.user).await);
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        a_message_claims_its_uploads_in_order,
        only_a_message_with_attachments_may_have_an_empty_body,
        another_users_upload_is_refused,
        an_upload_used_by_a_message_is_refused,
        an_expired_upload_is_refused,
        an_unknown_upload_is_refused,
        a_message_carries_at_most_four_distinct_attachments,
        only_a_text_message_carries_attachments,
        attachments_are_not_available_when_disabled,
        a_retry_returns_the_original_receipt,
        a_retry_after_attachments_are_switched_off_returns_the_original_receipt,
        deleting_a_message_keeps_the_quota_usage,
        deleting_a_message_deletes_its_attachments,
        deleting_a_user_deletes_their_uploads,
        the_hourly_upload_quota_refuses_the_61st_upload,
        the_daily_bytes_quota_refuses_too_many_bytes,
        an_edit_may_empty_the_caption_of_a_message_with_attachments,
        a_link_is_for_a_visible_message_and_its_own_attachment,
        no_link_for_a_deleted_message,
        an_unclaimed_upload_cannot_be_downloaded,
        a_sign_in_alone_downloads_what_a_link_would,
        an_owner_downloads_what_one_of_their_agents_may_see,
    ]
}
