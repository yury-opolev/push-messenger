//! The stops of agents' chats.

use push_domain::{DomainError, StopTx, Store, Tx, UserId};

use super::start;
use crate::{Backend, Case, case_list};

async fn a_stop_is_written_and_removed_once<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let [agent, peer] = [UserId::new(), UserId::new()];
    let mut tx = store.begin().await.unwrap();
    assert_eq!(tx.put_stop(agent, peer, start()).await, Ok(true));
    assert_eq!(tx.put_stop(agent, peer, start()).await, Ok(false));
    tx.commit().await.unwrap();

    let mut tx = store.begin().await.unwrap();
    assert_eq!(tx.stops_of(agent).await.unwrap(), [peer]);
    assert_eq!(tx.delete_stop(peer, agent).await, Ok(false));
    assert_eq!(tx.delete_stop(agent, peer).await, Ok(true));
    assert_eq!(tx.delete_stop(agent, peer).await, Ok(false));
    assert_eq!(tx.stops_of(agent).await.unwrap(), []);
    tx.rollback().await.unwrap();
}

async fn a_stop_is_seen_from_both_sides<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let [agent, peer, other] = [(); 3].map(|()| UserId::new());
    let mut tx = store.begin().await.unwrap();
    assert_eq!(tx.is_stopped(agent, peer).await, Ok(false));
    tx.put_stop(agent, peer, start()).await.unwrap();
    assert_eq!(tx.is_stopped(agent, peer).await, Ok(true));
    assert_eq!(tx.is_stopped(peer, agent).await, Ok(true));
    assert_eq!(tx.is_stopped(agent, other).await, Ok(false));
    assert_eq!(tx.is_stopped(other, peer).await, Ok(false));
    tx.rollback().await.unwrap();
}

async fn an_agents_stops_are_its_own_and_sorted<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let [agent, other] = [UserId::new(), UserId::new()];
    let mut peers = [(); 4].map(|()| UserId::new());
    peers.sort();
    let mut tx = store.begin().await.unwrap();
    for index in [2, 0, 3, 1] {
        tx.put_stop(agent, peers[index], start()).await.unwrap();
    }
    tx.put_stop(other, peers[0], start()).await.unwrap();
    tx.put_stop(other, agent, start()).await.unwrap();
    assert_eq!(tx.stops_of(agent).await.unwrap(), peers);
    assert_eq!(tx.stops_of(peers[0]).await.unwrap(), []);
    tx.rollback().await.unwrap();
}

async fn forgetting_a_user_removes_the_stops_on_both_sides<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let [user, agent, peer] = [(); 3].map(|()| UserId::new());
    let mut tx = store.begin().await.unwrap();
    for (from, to) in [(user, peer), (user, agent), (agent, user), (agent, peer)] {
        tx.put_stop(from, to, start()).await.unwrap();
    }
    tx.forget_stops(user).await.unwrap();
    assert_eq!(tx.stops_of(user).await.unwrap(), []);
    assert_eq!(tx.stops_of(agent).await.unwrap(), [peer]);
    tx.rollback().await.unwrap();
}

async fn a_rolled_back_stop_leaves_nothing<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let [agent, peer] = [UserId::new(), UserId::new()];
    let mut tx = store.begin().await.unwrap();
    tx.put_stop(agent, peer, start()).await.unwrap();
    tx.rollback().await.unwrap();
    let mut tx = store.begin().await.unwrap();
    assert_eq!(tx.is_stopped(agent, peer).await, Ok(false));
    tx.rollback().await.unwrap();
}

async fn nobody_is_stopped_with_themselves<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let agent = UserId::new();
    let mut tx = store.begin().await.unwrap();
    assert!(matches!(
        tx.put_stop(agent, agent, start()).await,
        Err(DomainError::Store(_))
    ));
    tx.rollback().await.unwrap();
}

pub(super) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        a_stop_is_written_and_removed_once,
        a_stop_is_seen_from_both_sides,
        an_agents_stops_are_its_own_and_sorted,
        forgetting_a_user_removes_the_stops_on_both_sides,
        a_rolled_back_stop_leaves_nothing,
        nobody_is_stopped_with_themselves,
    ]
}
