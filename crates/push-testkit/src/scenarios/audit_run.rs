//! Turning audit off after it was on (C14): the sweep that tells each recorded conversation,
//! its fencing by a newer run with audit on, older replicas that still record, and
//! deployments from before runs remembered.

use push_audit::AuditConfig;
use push_domain::audit::{
    AuditDisclosure, AuditReason, AuditSweep, AuditTx, OffCheck, RecordingState, Swept,
};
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

/// Whether the run row says audit is on.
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

/// The sweep that a check of a run with audit off claims.
async fn sweep_of<S: Store>(world: &World<S>, known: Option<i64>) -> AuditSweep {
    match world.svc.check_audit_off(known).await.unwrap() {
        OffCheck::Sweep(sweep) => sweep,
        other => panic!("no sweep: {other:?}"),
    }
}

/// Audit on, a restart with it off, then a restart with it on again: each restart marks
/// the change once in every recorded conversation.
async fn turning_audit_off_and_on_again_marks_each_change<B: Backend>(backend: &B) {
    let world = audited(backend, kept(enabled())).await;
    world.svc.register_audit_on().await.unwrap();
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let queued = every_record(&world).await.len();

    let world = reconfigured(world, AuditConfig::default());
    let sweep = sweep_of(&world, None).await;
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
    let again = world.svc.check_audit_off(None).await.unwrap();
    assert_eq!(again, OffCheck::Clear(sweep.generation()), "told once");

    let world = reconfigured(world, kept(enabled()));
    world.svc.register_audit_on().await.unwrap();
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

/// An older replica with audit on records a conversation just after the sweep finished:
/// the next check of the run with audit off sweeps it, swept flag or not.
async fn an_older_replica_recording_after_the_sweep_is_swept_again<B: Backend>(backend: &B) {
    let world = audited(backend, kept(enabled())).await;
    world.svc.register_audit_on().await.unwrap();
    recorded_chats(&world, 1).await;
    let off = reconfigured(world, AuditConfig::default());
    let sweep = sweep_of(&off, None).await;
    assert_eq!(
        off.svc.reconcile_audit_off(sweep).await.unwrap(),
        Swept::Done
    );

    let older = reconfigured(off, kept(enabled()));
    let late = recorded_chats(&older, 1).await[0];
    assert_eq!(stored(&older, late).await, Some(true));
    let off = reconfigured(older, AuditConfig::default());
    let again = sweep_of(&off, Some(sweep.generation())).await;
    assert_eq!(again, sweep, "the same generation");
    assert_eq!(
        off.svc.reconcile_audit_off(again).await.unwrap(),
        Swept::Done
    );
    assert_eq!(stored(&off, late).await, Some(false));
}

/// A run with audit on starts in the middle of a sweep: the sweep stops at its next step
/// and leaves the rest recorded, and the run with audit off stops checking.
async fn a_run_with_audit_on_stops_a_sweep_midway<B: Backend>(backend: &B) {
    let world = audited(backend, kept(enabled())).await;
    let chats = recorded_chats(&world, 3).await;
    let world = reconfigured(world, AuditConfig::default());
    let sweep = sweep_of(&world, None).await;
    assert_eq!(world.svc.stop_recorded(sweep, 1).await.unwrap().told, 1);

    let on = reconfigured(world, kept(enabled()));
    on.svc.register_audit_on().await.unwrap();
    let off = reconfigured(on, AuditConfig::default());
    let stopped = off.svc.stop_recorded(sweep, 10).await.unwrap();
    assert_eq!((stopped.told, stopped.fenced), (0, true));
    assert_eq!(
        off.svc.reconcile_audit_off(sweep).await.unwrap(),
        Swept::Fenced
    );
    let next = off.svc.check_audit_off(Some(sweep.generation())).await;
    assert_eq!(next.unwrap(), OffCheck::AuditOn, "skipped, not ended");
    let states = [
        stored(&off, chats[0]).await,
        stored(&off, chats[1]).await,
        stored(&off, chats[2]).await,
    ];
    assert_eq!(states, [Some(false), Some(true), Some(true)]);
    assert_eq!(run_enabled(&off).await, Some(true));
}

/// An old replica restarts with audit on during an off rollout and records: the watching
/// run with audit off skips its checks while that run is the latest. A run with audit off
/// that starts later claims the new generation and sweeps, and the watching run resumes.
async fn a_restarted_replica_with_audit_on_is_swept_by_a_later_run<B: Backend>(backend: &B) {
    let world = audited(backend, kept(enabled())).await;
    world.svc.register_audit_on().await.unwrap();
    recorded_chats(&world, 1).await;
    let off = reconfigured(world, AuditConfig::default());
    let first = sweep_of(&off, None).await;
    assert_eq!(
        off.svc.reconcile_audit_off(first).await.unwrap(),
        Swept::Done
    );

    let restarted = reconfigured(off, kept(enabled()));
    restarted.svc.register_audit_on().await.unwrap();
    let late = recorded_chats(&restarted, 1).await[0];
    let off = reconfigured(restarted, AuditConfig::default());
    let watching = off.svc.check_audit_off(Some(first.generation())).await;
    assert_eq!(watching.unwrap(), OffCheck::AuditOn);
    assert_eq!(stored(&off, late).await, Some(true));

    let later = sweep_of(&off, None).await;
    assert!(later.generation() > first.generation());
    let resumed = sweep_of(&off, Some(first.generation())).await;
    assert_eq!(
        resumed, later,
        "the watching run resumes in that generation"
    );
    assert_eq!(
        off.svc.reconcile_audit_off(resumed).await.unwrap(),
        Swept::Done
    );
    assert_eq!(stored(&off, late).await, Some(false));
}

/// A run with audit off starts while nothing is recorded and a replica with audit on is
/// still running. That replica then records in the same generation: the next check sweeps.
async fn a_recording_in_the_same_generation_after_a_clear_check_is_swept<B: Backend>(backend: &B) {
    let world = audited(backend, kept(enabled())).await;
    world.svc.register_audit_on().await.unwrap();
    let off = reconfigured(world, AuditConfig::default());
    let clear = off.svc.check_audit_off(None).await.unwrap();
    let OffCheck::Clear(generation) = clear else {
        panic!("nothing was recorded yet: {clear:?}");
    };

    let running = reconfigured(off, kept(enabled()));
    let late = recorded_chats(&running, 1).await[0];
    let off = reconfigured(running, AuditConfig::default());
    let sweep = sweep_of(&off, Some(generation)).await;
    assert_eq!(sweep.generation(), generation, "the same generation");
    assert_eq!(
        off.svc.reconcile_audit_off(sweep).await.unwrap(),
        Swept::Done
    );
    assert_eq!(stored(&off, late).await, Some(false));
}

/// A run with audit on starts after a sweep told every conversation and before it marks
/// itself done: the sweep is not marked.
async fn a_run_with_audit_on_just_before_the_end_keeps_the_sweep_open<B: Backend>(backend: &B) {
    let world = audited(backend, kept(enabled())).await;
    recorded_chats(&world, 2).await;
    let world = reconfigured(world, AuditConfig::default());
    let sweep = sweep_of(&world, None).await;
    assert_eq!(world.svc.stop_recorded(sweep, 10).await.unwrap().told, 2);

    let on = reconfigured(world, kept(enabled()));
    on.svc.register_audit_on().await.unwrap();
    let off = reconfigured(on, AuditConfig::default());
    assert_eq!(
        off.svc.finish_audit_sweep(sweep).await.unwrap(),
        Swept::Fenced
    );
    assert_eq!(run_enabled(&off).await, Some(true));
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

    let sweep = sweep_of(&world, None).await;
    assert_eq!(
        world.svc.reconcile_audit_off(sweep).await.unwrap(),
        Swept::Done
    );
    assert_eq!(stored(&world, chat).await, Some(false));
}

/// A deployment that never turned audit on only reads, once.
async fn a_run_that_never_had_audit_on_reads_once_and_writes_nothing<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    assert_eq!(
        world.svc.check_audit_off(None).await.unwrap(),
        OffCheck::Never
    );
    world.svc.register_audit_on().await.unwrap();
    assert_eq!(run_enabled(&world).await, None);
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        turning_audit_off_and_on_again_marks_each_change,
        an_older_replica_recording_after_the_sweep_is_swept_again,
        a_run_with_audit_on_stops_a_sweep_midway,
        a_restarted_replica_with_audit_on_is_swept_by_a_later_run,
        a_recording_in_the_same_generation_after_a_clear_check_is_swept,
        a_run_with_audit_on_just_before_the_end_keeps_the_sweep_open,
        recorded_state_without_a_run_is_swept,
        a_run_that_never_had_audit_on_reads_once_and_writes_nothing,
    ]
}
