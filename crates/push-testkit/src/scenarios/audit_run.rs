//! Turning audit off after it was on (C14): the sweep that tells each recorded conversation
//! once, its fencing by a run with audit on, and deployments from before runs remembered.

use push_audit::AuditConfig;
use push_domain::audit::{AuditDisclosure, AuditReason, AuditTx, RecordingState, Swept};
use push_domain::{ConversationId, Store, SystemEvent, Tx, UserId};

use super::audit::{audited, enabled, every_record};
use super::audit_changes::reconfigured;
use super::audit_disclosure::{entry, flags, kept, recording_entries};
use crate::{Backend, Case, World, case_list};

/// The recording state stored for a conversation.
async fn stored<S: Store>(world: &World<S>, conversation: ConversationId) -> Option<bool> {
    let mut tx = world.store.begin().await.unwrap();
    let state = tx.audit_recording(conversation).await.unwrap();
    tx.rollback().await.unwrap();
    state.map(|state| state.recorded)
}

/// Whether the runs remember audit on.
async fn run_enabled<S: Store>(world: &World<S>) -> Option<bool> {
    let mut tx = world.store.begin().await.unwrap();
    let run = tx.audit_run().await.unwrap();
    tx.rollback().await.unwrap();
    run.map(|run| run.enabled)
}

/// `count` recorded direct chats, by id, in a world with audit on.
async fn recorded_chats<S: Store + Clone>(world: &World<S>, count: usize) -> Vec<ConversationId> {
    let mut chats = Vec::new();
    for _ in 0..count {
        let (alice, bob) = (world.person().await, world.person().await);
        chats.push(world.direct_chat(&alice, &bob).await);
    }
    chats.sort();
    chats
}

/// Audit on, a restart with it off, then a restart with it on again: each restart marks
/// the change once in every recorded conversation.
async fn turning_audit_off_and_on_again_marks_each_change<B: Backend>(backend: &B) {
    let world = audited(backend, kept(enabled())).await;
    assert_eq!(world.svc.start_audit_run().await.unwrap(), None, "audit on");
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let queued = every_record(&world).await.len();

    let world = reconfigured(world, AuditConfig::default());
    let sweep = world.svc.start_audit_run().await.unwrap().unwrap();
    world.notifier.take();
    assert_eq!(
        world.svc.reconcile_audit_off(sweep).await.unwrap(),
        Swept::Done
    );
    assert_eq!(stored(&world, chat).await, Some(false));
    let off = AuditDisclosure {
        recorded: false,
        retention_days: 0,
        reason: AuditReason::AuditOff,
        self_opted_out: false,
    };
    let mut told = flags(&world);
    told.sort_by_key(|(user, _)| *user);
    let mut expected = vec![(alice.user, off), (bob.user, off)];
    expected.sort_by_key(|(user, _)| *user);
    assert_eq!(told, expected);
    assert_eq!(
        every_record(&world).await.len(),
        queued,
        "audit off queues nothing"
    );
    assert_eq!(
        world.svc.start_audit_run().await.unwrap(),
        None,
        "swept once"
    );

    let world = reconfigured(world, kept(enabled()));
    assert_eq!(world.svc.start_audit_run().await.unwrap(), None);
    world.send(&alice, chat, "recorded again").await;
    let nobody = UserId(uuid::Uuid::nil());
    let stopped = SystemEvent::AuditRecording {
        actor: nobody,
        recorded: false,
        retention_days: 0,
        reason: AuditReason::AuditOff,
    };
    assert_eq!(
        recording_entries(&world, &bob).await,
        [
            entry(alice.user, true, AuditReason::MemberAudited).unwrap(),
            stopped,
            entry(nobody, true, AuditReason::MemberAudited).unwrap(),
        ]
    );
}

/// A run with audit on starts in the middle of a sweep: the sweep stops at its next step
/// and leaves the rest recorded.
async fn a_run_with_audit_on_stops_a_sweep_midway<B: Backend>(backend: &B) {
    let world = audited(backend, kept(enabled())).await;
    let chats = recorded_chats(&world, 3).await;
    let world = reconfigured(world, AuditConfig::default());
    let sweep = world.svc.start_audit_run().await.unwrap().unwrap();
    assert_eq!(world.svc.stop_recorded(sweep, 1).await.unwrap().told, 1);

    let on = reconfigured(world, kept(enabled()));
    assert_eq!(on.svc.start_audit_run().await.unwrap(), None);
    let off = reconfigured(on, AuditConfig::default());
    let stopped = off.svc.stop_recorded(sweep, 10).await.unwrap();
    assert_eq!((stopped.told, stopped.fenced), (0, true));
    assert_eq!(
        off.svc.reconcile_audit_off(sweep).await.unwrap(),
        Swept::Fenced
    );
    let states = [
        stored(&off, chats[0]).await,
        stored(&off, chats[1]).await,
        stored(&off, chats[2]).await,
    ];
    assert_eq!(states, [Some(false), Some(true), Some(true)]);
    assert_eq!(run_enabled(&off).await, Some(true));
}

/// A run with audit on starts after a sweep told every conversation and before it marks
/// itself done: the sweep is not marked, so the next run with audit off sweeps again.
async fn a_run_with_audit_on_just_before_the_end_keeps_the_sweep_open<B: Backend>(backend: &B) {
    let world = audited(backend, kept(enabled())).await;
    recorded_chats(&world, 2).await;
    let world = reconfigured(world, AuditConfig::default());
    let sweep = world.svc.start_audit_run().await.unwrap().unwrap();
    assert_eq!(world.svc.stop_recorded(sweep, 10).await.unwrap().told, 2);

    let on = reconfigured(world, kept(enabled()));
    assert_eq!(on.svc.start_audit_run().await.unwrap(), None);
    let off = reconfigured(on, AuditConfig::default());
    assert_eq!(
        off.svc.finish_audit_sweep(sweep).await.unwrap(),
        Swept::Fenced
    );
    assert_eq!(run_enabled(&off).await, Some(true));
    let next = off.svc.start_audit_run().await.unwrap();
    assert!(
        next.is_some_and(|next| next != sweep),
        "the new generation is swept"
    );
}

/// Recording state from before runs remembered audit, with audit now off: the sweep runs.
async fn recorded_state_without_a_run_is_swept<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let mut tx = world.store.begin().await.unwrap();
    let recorded = RecordingState {
        recorded: true,
        snapshot_due: false,
    };
    tx.set_audit_recording(chat, recorded, world.svc.now())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let sweep = world.svc.start_audit_run().await.unwrap().unwrap();
    assert_eq!(
        world.svc.reconcile_audit_off(sweep).await.unwrap(),
        Swept::Done
    );
    assert_eq!(stored(&world, chat).await, Some(false));
    assert_eq!(world.svc.start_audit_run().await.unwrap(), None);
}

/// A deployment that never turned audit on only reads, once.
async fn a_run_that_never_had_audit_on_reads_once_and_writes_nothing<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    assert_eq!(world.svc.start_audit_run().await.unwrap(), None);
    assert_eq!(run_enabled(&world).await, None);
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        turning_audit_off_and_on_again_marks_each_change,
        a_run_with_audit_on_stops_a_sweep_midway,
        a_run_with_audit_on_just_before_the_end_keeps_the_sweep_open,
        recorded_state_without_a_run_is_swept,
        a_run_that_never_had_audit_on_reads_once_and_writes_nothing,
    ]
}
