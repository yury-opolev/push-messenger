//! The audit trail's automatic changes, which the server makes on its own, and invites.

use push_audit::record::system::{ContactChange, InviteChange};
use push_audit::record::{AuditRecord, Payload};
use push_audit::{AuditConfig, EventFamily};
use push_domain::audit::AuditTx;
use push_domain::{Store, Tx};

use super::audit::{audited, payload, records};
use super::audit_changes::reconfigured;
use super::audit_system::{of_kind, system_only};
use crate::{Backend, Case, World, case_list};

/// The hide records as `(actor, hidden, automatic)`.
fn views(records: &[AuditRecord]) -> Vec<(uuid::Uuid, bool, bool)> {
    of_kind(records, "conversation.hidden")
        .into_iter()
        .map(|record| match payload(record) {
            Payload::ConversationHidden(view) => (record.actor.id, view.hidden, view.automatic),
            other => panic!("not a hide record: {other:?}"),
        })
        .collect()
}

async fn a_message_showing_a_chat_again_is_recorded_as_automatic<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    world.svc.hide_conversation(bob.user, chat).await.unwrap();
    world.send(&alice, chat, "shows it again").await;
    world.send(&alice, chat, "changes nothing").await;

    assert_eq!(
        views(&records(&world).await),
        [(bob.user.0, true, false), (bob.user.0, false, true)]
    );
}

async fn a_deleted_agents_hides_and_removals_are_recorded_as_automatic<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let owner = world.person().await;
    let agent = world.free_agent(&owner).await;
    let person = world.person().await;
    world
        .svc
        .contact_request(agent.user, person.user)
        .await
        .unwrap();
    world
        .svc
        .contact_accept(person.user, agent.user)
        .await
        .unwrap();
    let chat = world
        .svc
        .open_direct(person.user, agent.user)
        .await
        .unwrap();
    world
        .svc
        .create_group(owner.user, "Pair", &[agent.user])
        .await
        .unwrap();
    let before = records(&world).await.len();
    world.svc.user_deleted(agent.user).await.unwrap();

    let records = records(&world).await;
    let after = &records[before..];
    let hidden: Vec<_> = views(after)
        .into_iter()
        .map(|(actor, hidden, automatic)| (actor, hidden && automatic))
        .collect();
    assert!(hidden.contains(&(person.user.0, true)), "the direct chat");
    assert!(
        hidden.contains(&(owner.user.0, true)),
        "the group left alone"
    );
    assert!(
        of_kind(after, "conversation.hidden")
            .iter()
            .any(|record| record.conversation_id == Some(chat.0))
    );
    let mut removed: Vec<_> = of_kind(after, "contact.changed")
        .into_iter()
        .map(|record| match payload(record) {
            Payload::ContactChanged(changed) => (
                record.actor.id,
                changed.peer,
                changed.change,
                changed.automatic,
            ),
            other => panic!("not a contact record: {other:?}"),
        })
        .collect();
    let ended = |peer: uuid::Uuid| (agent.user.0, peer, ContactChange::Removed, true);
    removed.sort_by_key(|step| step.1);
    let mut expected = vec![ended(owner.user.0), ended(person.user.0)];
    expected.sort_by_key(|step| step.1);
    assert_eq!(removed, expected, "each relationship that ended");
}

async fn invites_are_recorded_by_id_never_by_code<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let svc = &world.svc;
    let redeemed = svc
        .create_invite(alice.user, chrono::TimeDelta::hours(1), 2)
        .await
        .unwrap();
    svc.redeem_invite(bob.user, &redeemed.code).await.unwrap();
    let revoked = svc
        .create_invite(alice.user, chrono::TimeDelta::hours(1), 1)
        .await
        .unwrap();
    svc.revoke_invite(alice.user, &revoked.code).await.unwrap();

    let records = records(&world).await;
    let invites: Vec<_> = of_kind(&records, "invite.changed")
        .into_iter()
        .map(|record| match payload(record) {
            Payload::InviteChanged(changed) => changed.clone(),
            other => panic!("not an invite record: {other:?}"),
        })
        .collect();
    let changes: Vec<InviteChange> = invites.iter().map(|invite| invite.change).collect();
    use InviteChange::{Issued, Revoked};
    assert_eq!(changes, [Issued, Issued, Revoked]);
    assert_eq!(invites[0].max_uses, Some(2));
    assert_eq!(
        invites[0].expires_at.map(|at| at.0),
        Some(redeemed.expires_at)
    );
    assert_eq!(invites[2].invite_id, invites[1].invite_id);
    assert_eq!(invites[2].expires_at, None);
    let consent = of_kind(&records, "contact.changed");
    let Payload::ContactChanged(accepted) = payload(consent[0]) else {
        panic!("not a contact record");
    };
    assert_eq!(accepted.invite_id, Some(invites[0].invite_id));
    assert!(no_record_holds(&world, &[&redeemed.code, &revoked.code]).await);
}

/// The first record of `conversation`, which must list its members.
fn first_of(records: &[AuditRecord], conversation: push_domain::ConversationId) -> &AuditRecord {
    records
        .iter()
        .find(|record| record.conversation_id == Some(conversation.0))
        .expect("a record of the conversation")
}

async fn an_automatic_unhide_first_in_a_conversation_lists_its_members<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    world.svc.hide_conversation(bob.user, chat).await.unwrap();
    let config = AuditConfig {
        include: vec![EventFamily::Messages, EventFamily::System],
        ..system_only()
    };
    let world = reconfigured(world, config);
    world.send(&alice, chat, "shows it again").await;

    let records = records(&world).await;
    let first = first_of(&records, chat);
    assert_eq!(first.body.kind().as_str(), "conversation.hidden");
    assert_eq!(first.members_at_time.as_ref().map(Vec::len), Some(2));
    assert_eq!(records.last().unwrap().members_at_time, None, "listed once");
}

/// An agent with a direct chat with a person who is its contact. Returns the agent and
/// the chat.
async fn agent_with_chat<S: Store + Clone>(
    world: &World<S>,
) -> (crate::Person, crate::Person, push_domain::ConversationId) {
    let owner = world.person().await;
    let agent = world.free_agent(&owner).await;
    let person = world.person().await;
    let svc = &world.svc;
    svc.contact_request(agent.user, person.user).await.unwrap();
    svc.contact_accept(person.user, agent.user).await.unwrap();
    let chat = svc.open_direct(person.user, agent.user).await.unwrap();
    (agent, person, chat)
}

async fn an_automatic_hide_first_in_a_conversation_lists_its_members<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (agent, person, chat) = agent_with_chat(&world).await;
    let config = AuditConfig {
        include: vec![EventFamily::Messages, EventFamily::System],
        ..system_only()
    };
    let world = reconfigured(world, config);
    world.svc.user_deleted(agent.user).await.unwrap();
    world
        .svc
        .unhide_conversation(person.user, chat)
        .await
        .unwrap();

    let records = records(&world).await;
    let first = first_of(&records, chat);
    assert_eq!(first.body.kind().as_str(), "conversation.hidden");
    assert_eq!(first.members_at_time.as_ref().map(Vec::len), Some(2));
    let shown = records.last().unwrap();
    assert_eq!(shown.conversation_id, Some(chat.0));
    assert_eq!(
        shown.members_at_time.as_ref().map(Vec::len),
        Some(2),
        "the hide reads the due list without taking it, so the next record repeats it"
    );
}

async fn an_automatic_hide_in_a_recorded_conversation_lists_no_members<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let (agent, _, chat) = agent_with_chat(&world).await;
    world.svc.user_deleted(agent.user).await.unwrap();

    let records = records(&world).await;
    let in_chat: Vec<&AuditRecord> = of_kind(&records, "conversation.hidden")
        .into_iter()
        .filter(|record| record.conversation_id == Some(chat.0))
        .collect();
    assert_eq!(in_chat.len(), 1);
    assert_eq!(in_chat[0].members_at_time, None, "the creation listed them");
}

/// Whether no queued record holds any of `texts`, as stored.
async fn no_record_holds<S: Store>(world: &World<S>, texts: &[&str]) -> bool {
    let mut tx = world.store.begin().await.unwrap();
    let rows = tx.audit_outbox(0, 1000).await.unwrap();
    tx.rollback().await.unwrap();
    rows.iter().all(|row| {
        let text = push_domain::audit::encode_record(&row.record).unwrap();
        texts.iter().all(|code| !text.contains(code))
    })
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        a_message_showing_a_chat_again_is_recorded_as_automatic,
        a_deleted_agents_hides_and_removals_are_recorded_as_automatic,
        invites_are_recorded_by_id_never_by_code,
        an_automatic_unhide_first_in_a_conversation_lists_its_members,
        an_automatic_hide_first_in_a_conversation_lists_its_members,
        an_automatic_hide_in_a_recorded_conversation_lists_no_members,
    ]
}
