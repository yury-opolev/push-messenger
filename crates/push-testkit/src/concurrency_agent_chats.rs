//! Messages between agents sent at the same moment, with room for one. They need a store
//! whose transactions run concurrently.

use std::sync::Arc;

use push_domain::{AgentChatLimits, DomainError};
use tokio::task::JoinSet;

use crate::{Backend, Case, World, case_list, text};

const LIMIT: u32 = 30;

async fn sends_at_the_same_moment_never_pass_the_limit<B: Backend>(backend: &B) {
    let mut world = World::new(backend).await;
    world.svc = world.svc.with_agent_chat_limits(AgentChatLimits {
        per_5_minutes: LIMIT,
        per_hour: 0,
    });
    let world = Arc::new(world);
    let owner = world.person().await;
    let (one, two, chat) = world.agents_chat(&owner).await;
    let agents = [one, two];
    for _ in 1..LIMIT {
        world.send(&agents[0], chat, "hi").await;
    }

    let mut sends = JoinSet::new();
    for index in 0..8 {
        let (world, from) = (Arc::clone(&world), agents[index % 2]);
        sends.spawn(async move { world.svc.send_text(text(&from, chat, "me")).await });
    }
    let (sent, refused): (Vec<_>, Vec<_>) =
        sends.join_all().await.into_iter().partition(Result::is_ok);

    assert_eq!(sent.len(), 1);
    let limited = Err(DomainError::AgentChatLimited { retry_after_s: 300 });
    assert_eq!(refused, vec![limited; 7]);
    assert_eq!(world.conversation(chat).await.last_seq, i64::from(LIMIT));
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![sends_at_the_same_moment_never_pass_the_limit]
}
