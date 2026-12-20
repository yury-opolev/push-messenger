//! Audit opt-outs that race membership changes. They need a store whose transactions run
//! concurrently.

use std::sync::Arc;
use std::time::Duration;

use push_audit::{AuditConfig, OptOutRule};
use push_domain::audit::{AuditSettings, AuditTx};
use push_domain::{ConversationId, DomainError, Store, Tx};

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

/// Bob joins a new group while each attempt of his opt-out waits for a lock, three times:
/// the opt-out gives up with the retryable `Conflict` (`UNAVAILABLE` on the wire) and
/// changes nothing.
async fn an_opt_out_gives_up_after_three_attempts<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let world = Arc::new(World {
        svc: world
            .svc
            .with_audit(AuditSettings::new(people_may_opt_out())),
        ..world
    });
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;

    let mut holder = world.store.begin().await.unwrap();
    holder.lock_audit_conversation(chat).await.unwrap();
    let opt_out = {
        let world = Arc::clone(&world);
        tokio::spawn(async move { world.svc.set_audit_opt_out(bob.user, Some(true)).await })
    };
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_millis(300)).await;
        // A group the next attempt lists, whose lock it then waits for.
        let members = [bob.user];
        let group = world.svc.create_group(alice.user, "Again", &members).await;
        let group = group.unwrap();
        let mut next = world.store.begin().await.unwrap();
        next.lock_audit_conversation(group).await.unwrap();
        holder.rollback().await.unwrap();
        holder = next;
    }
    let refused = opt_out.await.unwrap();
    holder.rollback().await.unwrap();

    assert_eq!(refused, Err(DomainError::Conflict));
    assert!(DomainError::Conflict.is_retryable());
    let status = world.svc.audit_self(bob.user).await.unwrap().unwrap();
    assert!(!status.opted_out, "nothing changed");
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        an_opt_out_checks_a_group_joined_while_it_waited,
        an_opt_out_gives_up_after_three_attempts,
    ]
}
