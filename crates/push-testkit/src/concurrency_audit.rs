//! Audit opt-outs that race membership changes. They need a store whose transactions run
//! concurrently.

use std::sync::Arc;
use std::time::Duration;

use push_audit::{AuditConfig, OptOutRule};
use push_domain::audit::{AuditSettings, AuditTx, OptOutChange};
use push_domain::{ConversationId, DomainError, Redeem, Store, Tx};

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

/// Alice opts back in while Carol redeems her invite having confirmed "not recorded". The
/// opt-in holds Alice's lock and commits while the redeem waits for it: the redeem reads
/// the notice after it and is refused.
async fn a_redeem_reads_the_notice_after_a_concurrent_opt_in<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let world = Arc::new(World {
        svc: world
            .svc
            .with_audit(AuditSettings::new(people_may_opt_out())),
        ..world
    });
    let (alice, carol) = (world.person().await, world.person().await);
    for person in [&alice, &carol] {
        world
            .svc
            .set_audit_opt_out(person.user, Some(true))
            .await
            .unwrap();
    }
    let lifetime = chrono::TimeDelta::days(1);
    let code = world
        .svc
        .create_invite(alice.user, lifetime, 1)
        .await
        .unwrap()
        .code;

    // The opt-in's own transaction: Alice's lock, then her choice, not committed yet.
    let mut opt_in = world.store.begin().await.unwrap();
    opt_in.lock_users(&[alice.user]).await.unwrap();
    let choice = OptOutChange {
        user: alice.user,
        opted_out: false,
        changed_by: alice.user,
        at: world.svc.now(),
    };
    opt_in.set_audit_opt_out(choice).await.unwrap();
    let redeem = {
        let world = Arc::clone(&world);
        tokio::spawn(async move {
            let seen = Some(false);
            world.svc.redeem_invite_seen(carol.user, &code, seen).await
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    opt_in.commit().await.unwrap();

    let redeemed = redeem.await.unwrap().unwrap();
    assert!(
        matches!(redeemed, Redeem::NoticeChanged(now) if now.recorded),
        "the redeem read the notice before the opt-in: {redeemed:?}"
    );
    assert!(
        world
            .svc
            .list_contacts(carol.user)
            .await
            .unwrap()
            .is_empty()
    );
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        an_opt_out_checks_a_group_joined_while_it_waited,
        an_opt_out_gives_up_after_three_attempts,
        a_redeem_reads_the_notice_after_a_concurrent_opt_in,
    ]
}
