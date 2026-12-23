//! The files policy of an agent: who reaches its backend with files.

use push_domain::{AgentSettings, DomainError, Event, InboundPolicy};

use crate::world::World;
use crate::{Backend, Case, case_list};

async fn the_owner_sets_who_reaches_the_backend_with_files<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let owner = world.person().await;
    let agent = world.agent(&owner).await;
    let stranger = world.person().await;
    world.notifier.take();
    assert_eq!(
        world
            .svc
            .own_agent_settings(agent.user)
            .await
            .unwrap()
            .files,
        InboundPolicy::OwnerOnly
    );

    let files = AgentSettings {
        files: InboundPolicy::Contacts,
        ..AgentSettings::default()
    };
    assert_eq!(
        world
            .svc
            .set_files_policy(owner.user, agent.user, InboundPolicy::Contacts)
            .await,
        Ok(files)
    );
    assert_eq!(
        world.notifier.take(),
        [Event::AgentSettings {
            agent: agent.user,
            settings: files
        }]
    );
    assert_eq!(world.svc.own_agent_settings(agent.user).await, Ok(files));

    // The inbound policy is kept apart from it, and only the owner decides.
    let both = world
        .svc
        .set_inbound_policy(owner.user, agent.user, InboundPolicy::OwnerAgents)
        .await
        .unwrap();
    assert_eq!(
        (both.inbound, both.files),
        (InboundPolicy::OwnerAgents, InboundPolicy::Contacts)
    );
    for who in [stranger.user, agent.user] {
        assert_eq!(
            world
                .svc
                .set_files_policy(who, agent.user, InboundPolicy::OwnerOnly)
                .await,
            Err(DomainError::AgentNotFound)
        );
    }
}

pub(super) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![the_owner_sets_who_reaches_the_backend_with_files]
}
