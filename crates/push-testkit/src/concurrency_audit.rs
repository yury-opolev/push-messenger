//! Audit opt-outs that race membership changes. They need a store whose transactions run
//! concurrently.

use std::sync::Arc;
use std::time::Duration;

use push_audit::{AuditConfig, OptOutRule};
use push_domain::audit::{AuditSettings, AuditTx};
use push_domain::{ConversationId, Store, Tx};

use crate::{Backend, Case, World, case_list};

/// Audit on, people allowed to opt out.
fn people_may_opt_out() -> AuditConfig {
    let mut config = AuditConfig {
        enabled: true,
        ..AuditConfig::default()
    };
    config.opt_out.people = OptOutRule::Allowed;
    config
}

async fn recorded<S: Store>(world: &World<S>, conversation: ConversationId) -> Option<bool> {
    let mut tx = world.store.begin().await.unwrap();
    let state = tx.audit_recording(conversation).await.unwrap();
    tx.rollback().await.unwrap();
    state.map(|state| state.recorded)
}

/// Bob opts out while Alice adds him to a group in which everyone else opted out. The
/// add commits after the opt-out listed Bob's conversations: the opt-out still checks the
/// group, so the group stops being recorded.
async fn an_opt_out_checks_a_group_joined_while_it_waited<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let world = Arc::new(World {
        svc: world
            .svc
            .with_audit(AuditSettings::new(people_may_opt_out())),
        ..world
    });
    let (alice, bob, carol) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let chat = world.direct_chat(&alice, &bob).await;
    let group = world.group(&alice, &[&carol]).await;
    for person in [&alice, &carol] {
        world
            .svc
            .set_audit_opt_out(person.user, Some(true))
            .await
            .unwrap();
    }
    assert_eq!(recorded(&world, group).await, Some(false));

    // Holding the chat's lock stops the opt-out after it listed Bob's conversations.
    let mut holder = world.store.begin().await.unwrap();
    holder.lock_audit_conversation(chat).await.unwrap();
    let opt_out = {
        let world = Arc::clone(&world);
        tokio::spawn(async move { world.svc.set_audit_opt_out(bob.user, Some(true)).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    world
        .svc
        .add_members(alice.user, group, &[bob.user])
        .await
        .unwrap();
    assert_eq!(
        recorded(&world, group).await,
        Some(true),
        "Bob made it recorded"
    );
    holder.rollback().await.unwrap();
    opt_out.await.unwrap().unwrap();

    assert_eq!(
        recorded(&world, group).await,
        Some(false),
        "everyone opted out"
    );
    assert_eq!(recorded(&world, chat).await, Some(false));
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![an_opt_out_checks_a_group_joined_while_it_waited]
}
