//! The owner's list of an agent's chats has all of them, each with its marks.

use chrono::TimeDelta;
use push_domain::{AgentConversation, AgentPolicy, ConversationId, OwnerAction, Store};

use crate::world::{Person, World};
use crate::{Backend, Case, case_list};

/// A chat of `agent` that `peer` asked for, with `count` messages, later than the ones before.
async fn chat<S: Store + Clone>(
    world: &World<S>,
    (peer, agent): (&Person, &Person),
    count: usize,
) -> ConversationId {
    world.clock.advance(TimeDelta::minutes(1));
    let svc = &world.svc;
    svc.contact_request(peer.user, agent.user).await.unwrap();
    let chat = svc.open_direct(peer.user, agent.user).await.unwrap();
    for _ in 0..count {
        world.send(peer, chat, "hello").await;
    }
    chat
}

async fn listed<S: Store + Clone>(
    world: &World<S>,
    owner: &Person,
    agent: &Person,
) -> Vec<AgentConversation> {
    let svc = &world.svc;
    svc.owner_conversations(owner.user, agent.user)
        .await
        .unwrap()
}

async fn the_owner_lists_every_chat_newest_first_with_its_marks<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let owner = world.person().await;
    let agent = world.free_agent(&owner).await;
    let svc = &world.svc;
    svc.set_agent_policy(owner.user, agent.user, AgentPolicy::AutoAny)
        .await
        .unwrap();
    let (hidden, blocked, stopped, plain) = (
        world.person().await,
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let gone = world.free_agent(&owner).await;
    let hidden_chat = chat(&world, (&hidden, &agent), 1).await;
    let blocked_chat = chat(&world, (&blocked, &agent), 2).await;
    let gone_chat = chat(&world, (&gone, &agent), 3).await;
    let stopped_chat = chat(&world, (&stopped, &agent), 4).await;
    let plain_chat = chat(&world, (&plain, &agent), 5).await;
    svc.hide_conversation(agent.user, hidden_chat)
        .await
        .unwrap();
    svc.contact_block(agent.user, blocked.user).await.unwrap();
    svc.resolve_request(owner.user, agent.user, stopped.user, OwnerAction::Block)
        .await
        .unwrap();
    svc.hide_conversation(agent.user, stopped_chat)
        .await
        .unwrap();
    // That the other side blocks the agent is nothing the owner learns.
    svc.contact_block(plain.user, agent.user).await.unwrap();
    svc.user_deleted(gone.user).await.unwrap();

    let rows: Vec<_> = listed(&world, &owner, &agent)
        .await
        .iter()
        .map(|row| (row.conversation_id, row.message_count, row.hidden))
        .collect();
    assert_eq!(
        rows,
        [
            (plain_chat, 5, false),
            (stopped_chat, 4, true),
            (gone_chat, 3, true),
            (blocked_chat, 2, false),
            (hidden_chat, 1, true),
        ]
    );
    let peers: Vec<_> = listed(&world, &owner, &agent)
        .await
        .iter()
        .map(|row| (row.peer, row.peer_deleted, row.blocked))
        .collect();
    assert_eq!(
        peers,
        [
            (Some(plain.user), false, false),
            (Some(stopped.user), false, true),
            (Some(gone.user), true, false),
            (Some(blocked.user), false, true),
            (Some(hidden.user), false, false),
        ]
    );
    // The agent's own list is as before.
    let own = svc.list_conversations(agent.user, None).await.unwrap();
    let own: Vec<_> = own.iter().map(|row| row.conversation_id).collect();
    assert_eq!(own, [plain_chat]);
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![the_owner_lists_every_chat_newest_first_with_its_marks,]
}
