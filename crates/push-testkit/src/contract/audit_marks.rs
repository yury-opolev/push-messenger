//! The marks the audit trail keeps besides its records: deleted accounts, the policy that
//! held each outgoing action, invite ids and the conversation lock.

use chrono::TimeDelta;
use push_domain::audit::AuditTx;
use push_domain::{
    ConversationId, DomainError, OutgoingAction, OutgoingKind, OutgoingState, Store, Tx, UserId,
};
use uuid::Uuid;

use super::{add_users, conversation, invite, start};
use crate::{Backend, Case, case_list};

async fn a_deleted_account_is_marked_once<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let mut tx = store.begin().await.unwrap();
    assert_eq!(tx.mark_audit_account_deleted(user, start()).await, Ok(true));
    tx.rollback().await.unwrap();

    let mut tx = store.begin().await.unwrap();
    assert_eq!(tx.mark_audit_account_deleted(user, start()).await, Ok(true));
    tx.commit().await.unwrap();
    let mut tx = store.begin().await.unwrap();
    let later = start() + TimeDelta::days(1);
    assert_eq!(tx.mark_audit_account_deleted(user, later).await, Ok(false));
    tx.rollback().await.unwrap();
}

async fn an_event_about_a_computer_is_noted_once<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (event, other) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = store.begin().await.unwrap();
    assert_eq!(tx.mark_audit_computer_change(event).await, Ok(true));
    tx.rollback().await.unwrap();

    let mut tx = store.begin().await.unwrap();
    assert_eq!(tx.mark_audit_computer_change(event).await, Ok(true));
    tx.commit().await.unwrap();
    let mut tx = store.begin().await.unwrap();
    assert_eq!(tx.mark_audit_computer_change(event).await, Ok(false));
    assert_eq!(tx.mark_audit_computer_change(other).await, Ok(true));
    tx.rollback().await.unwrap();
}

async fn the_tombstone_time_is_the_first_deletion<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    add_users(&store, &[user]).await;
    let mut tx = store.begin().await.unwrap();
    assert_eq!(tx.user_deleted_at(user).await, Ok(None));
    tx.mark_user_deleted(user, start()).await.unwrap();
    let later = start() + TimeDelta::days(1);
    tx.mark_user_deleted(user, later).await.unwrap();
    assert_eq!(tx.user_deleted_at(user).await, Ok(Some(start())));
    tx.rollback().await.unwrap();
}

async fn the_conversation_lock_needs_the_conversation<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let chat = conversation();
    let mut tx = store.begin().await.unwrap();
    tx.insert_conversation(chat.clone()).await.unwrap();
    assert_eq!(tx.lock_audit_conversation(chat.id).await, Ok(()));
    assert_eq!(
        tx.lock_audit_conversation(ConversationId::new()).await,
        Err(DomainError::ConversationNotFound)
    );
    tx.rollback().await.unwrap();
}

fn held(agent: UserId) -> OutgoingAction {
    OutgoingAction {
        action_id: Uuid::now_v7(),
        agent,
        kind: OutgoingKind::Request,
        target: None,
        conversation: None,
        title: None,
        members: vec![],
        state: OutgoingState::Waiting,
        error: None,
        created_at: start(),
        resolved_at: None,
        used_at: None,
    }
}

async fn a_held_action_keeps_the_policy_that_held_it<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let agent = UserId::new();
    add_users(&store, &[agent]).await;
    let action = held(agent);
    let mut tx = store.begin().await.unwrap();
    assert!(
        tx.put_audit_held_action(action.action_id, "v")
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();

    let mut tx = store.begin().await.unwrap();
    tx.insert_outgoing(&action).await.unwrap();
    assert_eq!(tx.audit_held_action(action.action_id).await, Ok(None));
    tx.put_audit_held_action(action.action_id, "v1")
        .await
        .unwrap();
    tx.put_audit_held_action(action.action_id, "v2")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = store.begin().await.unwrap();
    assert_eq!(
        tx.audit_held_action(action.action_id).await,
        Ok(Some("v2".into()))
    );
    tx.rollback().await.unwrap();
}

async fn an_invite_keeps_its_first_trail_id<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    add_users(&store, &[user]).await;
    let (first, second) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = store.begin().await.unwrap();
    assert!(tx.put_audit_invite("ABCDEFGHJK", first).await.is_err());
    tx.rollback().await.unwrap();

    let mut tx = store.begin().await.unwrap();
    tx.insert_invite(invite("ABCDEFGHJK", user)).await.unwrap();
    assert_eq!(tx.audit_invite("ABCDEFGHJK").await, Ok(None));
    tx.put_audit_invite("ABCDEFGHJK", first).await.unwrap();
    tx.put_audit_invite("ABCDEFGHJK", second).await.unwrap();
    assert_eq!(tx.audit_invite("ABCDEFGHJK").await, Ok(Some(first)));
    tx.rollback().await.unwrap();
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        a_deleted_account_is_marked_once,
        an_event_about_a_computer_is_noted_once,
        the_tombstone_time_is_the_first_deletion,
        the_conversation_lock_needs_the_conversation,
        a_held_action_keeps_the_policy_that_held_it,
        an_invite_keeps_its_first_trail_id,
    ]
}
