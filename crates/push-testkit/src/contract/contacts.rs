use push_domain::{Block, BlockTx, ContactState, DomainError, InsertOutcome, Store, Tx, UserId};

use super::{add_users, conversation, invite, member, start, store_with};
use crate::{Backend, Case, case_list};

const SEEN: Block = Block {
    sees_peer: true,
    by_owner: false,
};
const UNSEEN: Block = Block {
    sees_peer: false,
    by_owner: false,
};

async fn contact_rows_are_per_direction_and_replaced_by_put<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (alice, bob, carol) = (UserId::new(), UserId::new(), UserId::new());
    add_users(&store, &[alice, bob, carol]).await;
    let mut tx = store.begin().await.unwrap();
    tx.lock_contact_pair(alice, bob).await.unwrap();
    tx.lock_contact_pair(bob, alice).await.unwrap();
    tx.put_contact(alice, bob, ContactState::RequestedOut)
        .await
        .unwrap();
    tx.put_contact(alice, bob, ContactState::Accepted)
        .await
        .unwrap();
    tx.put_contact(alice, carol, ContactState::Blocked)
        .await
        .unwrap();
    tx.put_contact(bob, alice, ContactState::Accepted)
        .await
        .unwrap();

    assert_eq!(
        tx.get_contact(alice, bob).await,
        Ok(Some(ContactState::Accepted))
    );
    assert_eq!(tx.get_contact(carol, alice).await, Ok(None));
    let mut rows = tx.contacts_of(alice).await.unwrap();
    rows.sort_by_key(|(peer, _)| *peer);
    let mut expected = vec![
        (bob, ContactState::Accepted),
        (carol, ContactState::Blocked),
    ];
    expected.sort_by_key(|(peer, _)| *peer);
    assert_eq!(rows, expected);
    assert_eq!(tx.contacts_of(UserId::new()).await, Ok(vec![]));
}

async fn deleting_a_contact_removes_one_direction<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (alice, bob) = (UserId::new(), UserId::new());
    add_users(&store, &[alice, bob]).await;
    let mut tx = store.begin().await.unwrap();
    tx.put_contact(alice, bob, ContactState::Accepted)
        .await
        .unwrap();
    tx.put_contact(bob, alice, ContactState::Accepted)
        .await
        .unwrap();

    tx.delete_contact(alice, bob).await.unwrap();
    tx.delete_contact(alice, bob).await.unwrap();
    assert_eq!(tx.get_contact(alice, bob).await, Ok(None));
    assert_eq!(
        tx.get_contact(bob, alice).await,
        Ok(Some(ContactState::Accepted))
    );
}

async fn a_contact_with_an_unknown_user_is_refused<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let mut tx = store.begin().await.unwrap();
    assert!(matches!(
        tx.put_contact(alice, UserId::new(), ContactState::RequestedOut)
            .await,
        Err(DomainError::Store(_))
    ));
    tx.rollback().await.unwrap();

    let mut tx = store.begin().await.unwrap();
    assert!(matches!(
        tx.put_contact(UserId::new(), alice, ContactState::RequestedOut)
            .await,
        Err(DomainError::Store(_))
    ));
}

async fn an_invite_code_is_stored_once<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (first, second) = (UserId::new(), UserId::new());
    add_users(&store, &[first, second]).await;
    let mut tx = store.begin().await.unwrap();

    assert_eq!(
        tx.insert_invite(invite("ABCDEFGHJK", first)).await,
        Ok(InsertOutcome::Inserted)
    );
    assert_eq!(
        tx.insert_invite(invite("ABCDEFGHJK", second)).await,
        Ok(InsertOutcome::Duplicate)
    );
    assert_eq!(
        tx.lock_invite("ABCDEFGHJK").await,
        Ok(Some(invite("ABCDEFGHJK", first)))
    );
    assert_eq!(tx.lock_invite("0000000000").await, Ok(None));
}

async fn an_invite_of_an_unknown_user_is_refused<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let mut tx = store.begin().await.unwrap();
    assert!(matches!(
        tx.insert_invite(invite("0000000000", UserId::new())).await,
        Err(DomainError::Store(_))
    ));
}

async fn update_invite_changes_only_uses_and_revocation<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    add_users(&store, &[user]).await;
    let mut tx = store.begin().await.unwrap();
    tx.insert_invite(invite("ABCDEFGHJK", user)).await.unwrap();

    let mut changed = invite("ABCDEFGHJK", UserId::new());
    changed.uses = 1;
    changed.revoked_at = Some(start());
    changed.max_uses = 9;
    tx.update_invite(changed).await.unwrap();

    let stored = tx.lock_invite("ABCDEFGHJK").await.unwrap().unwrap();
    assert_eq!((stored.uses, stored.revoked_at), (1, Some(start())));
    assert_eq!((stored.user_id, stored.max_uses), (user, 1));
    assert!(matches!(
        tx.update_invite(invite("0000000000", user)).await,
        Err(DomainError::Store(_))
    ));
}

async fn related_users_have_a_contact_row_of_the_user_or_share_a_conversation<B: Backend>(
    backend: &B,
) {
    let chat = conversation();
    let store = store_with(backend, chat.clone()).await;
    let [alice, bob, carol, dave, erin] = [(); 5].map(|()| UserId::new());
    add_users(&store, &[alice, bob, carol, dave, erin]).await;
    let mut tx = store.begin().await.unwrap();
    tx.put_contact(alice, bob, ContactState::RequestedIn)
        .await
        .unwrap();
    // Only Carol's row names Alice.
    tx.put_block(carol, alice, SEEN).await.unwrap();
    tx.insert_member(member(chat.id, alice)).await.unwrap();
    let mut former = member(chat.id, dave);
    former.left_at_seq = Some(0);
    tx.insert_member(former).await.unwrap();

    let stranger = UserId::new();
    let candidates = [bob, carol, dave, erin, stranger, alice, bob];
    let mut related = tx.related_users(alice, &candidates).await.unwrap();
    related.sort();
    let mut expected = vec![bob, dave];
    expected.sort();
    assert_eq!(related, expected);
    assert_eq!(tx.related_users(carol, &[alice]).await, Ok(vec![alice]));
    assert_eq!(tx.related_users(erin, &[alice, bob]).await, Ok(vec![]));
    assert_eq!(tx.related_users(alice, &[]).await, Ok(vec![]));
}

async fn an_outgoing_request_makes_the_asked_peer_related<B: Backend>(backend: &B) {
    let chat = conversation();
    let store = store_with(backend, chat.clone()).await;
    let [alice, bob, carol, dave, erin] = [(); 5].map(|()| UserId::new());
    add_users(&store, &[alice, bob, carol, dave, erin]).await;
    let mut tx = store.begin().await.unwrap();
    for peer in [bob, carol, dave] {
        tx.put_contact(alice, peer, ContactState::RequestedOut)
            .await
            .unwrap();
    }
    tx.put_contact(bob, erin, ContactState::RequestedOut)
        .await
        .unwrap();
    // Carol shares a conversation with Alice besides the request; Dave left it. Erin, too,
    // is asked, but only by Bob.
    tx.insert_member(member(chat.id, alice)).await.unwrap();
    tx.insert_member(member(chat.id, carol)).await.unwrap();
    let mut former = member(chat.id, dave);
    former.left_at_seq = Some(0);
    tx.insert_member(former).await.unwrap();

    let mut related = tx
        .related_users(alice, &[bob, carol, dave, erin])
        .await
        .unwrap();
    related.sort();
    let mut expected = vec![bob, carol, dave];
    expected.sort();
    assert_eq!(related, expected, "whom Alice asked");
    tx.delete_contact(alice, bob).await.unwrap();
    assert_eq!(
        tx.related_users(alice, &[bob]).await,
        Ok(vec![]),
        "the sight goes with the row"
    );
}

async fn a_block_without_sight_of_the_peer_makes_nobody_related<B: Backend>(backend: &B) {
    let store = store_with(backend, conversation()).await;
    let [alice, bob, carol] = [(); 3].map(|()| UserId::new());
    add_users(&store, &[alice, bob, carol]).await;
    let mut tx = store.begin().await.unwrap();
    tx.put_block(alice, bob, UNSEEN).await.unwrap();
    tx.put_block(alice, carol, SEEN).await.unwrap();
    assert_eq!(
        tx.related_users(alice, &[bob, carol]).await,
        Ok(vec![carol])
    );
    // Replacing the row forgets the record; so does blocking again without sight.
    tx.put_contact(alice, carol, ContactState::Blocked)
        .await
        .unwrap();
    assert_eq!(tx.related_users(alice, &[bob, carol]).await, Ok(vec![]));
    tx.put_block(alice, carol, SEEN).await.unwrap();
    tx.put_block(alice, carol, UNSEEN).await.unwrap();
    assert_eq!(tx.related_users(alice, &[carol]).await, Ok(vec![]));
    assert_eq!(
        tx.get_contact(alice, carol).await,
        Ok(Some(ContactState::Blocked))
    );
}

async fn a_block_says_who_set_it<B: Backend>(backend: &B) {
    let store = store_with(backend, conversation()).await;
    let [agent, bob, carol, dave] = [(); 4].map(|()| UserId::new());
    add_users(&store, &[agent, bob, carol, dave]).await;
    let mut tx = store.begin().await.unwrap();
    assert_eq!(tx.is_owners_block(agent, bob).await, Ok(None), "no block");
    assert_eq!(tx.claim_block(agent, bob).await, Ok(false));
    tx.put_contact(agent, bob, ContactState::Accepted)
        .await
        .unwrap();
    assert_eq!(tx.claim_block(agent, bob).await, Ok(false), "a contact");

    tx.put_block(agent, bob, SEEN).await.unwrap();
    assert_eq!(tx.is_owners_block(agent, bob).await, Ok(Some(false)));
    assert_eq!(tx.claim_block(agent, bob).await, Ok(true));
    assert_eq!(tx.claim_block(agent, bob).await, Ok(false), "it is already");
    assert_eq!(tx.is_owners_block(agent, bob).await, Ok(Some(true)));
    assert_eq!(tx.related_users(agent, &[bob]).await, Ok(vec![bob]));

    let by_owner = Block {
        by_owner: true,
        ..UNSEEN
    };
    tx.put_block(agent, carol, by_owner).await.unwrap();
    assert_eq!(tx.is_owners_block(agent, carol).await, Ok(Some(true)));
    assert_eq!(tx.is_owners_block(carol, agent).await, Ok(None));

    tx.put_contact(agent, dave, ContactState::Blocked)
        .await
        .unwrap();
    assert_eq!(tx.is_owners_block(agent, dave).await, Ok(None), "not noted");
    assert_eq!(tx.claim_block(agent, dave).await, Ok(true));
    // Replacing the row or removing it forgets who set the block.
    tx.put_contact(agent, dave, ContactState::Blocked)
        .await
        .unwrap();
    tx.delete_contact(agent, bob).await.unwrap();
    tx.put_contact(agent, bob, ContactState::Blocked)
        .await
        .unwrap();
    for peer in [bob, dave] {
        assert_eq!(tx.is_owners_block(agent, peer).await, Ok(None));
    }
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        contact_rows_are_per_direction_and_replaced_by_put,
        deleting_a_contact_removes_one_direction,
        a_contact_with_an_unknown_user_is_refused,
        an_invite_code_is_stored_once,
        an_invite_of_an_unknown_user_is_refused,
        update_invite_changes_only_uses_and_revocation,
        related_users_have_a_contact_row_of_the_user_or_share_a_conversation,
        an_outgoing_request_makes_the_asked_peer_related,
        a_block_without_sight_of_the_peer_makes_nobody_related,
        a_block_says_who_set_it,
    ]
}
