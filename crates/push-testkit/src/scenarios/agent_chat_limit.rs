//! The limit of messages between agents: what counts, who is limited, and when the chat
//! takes messages again.

use chrono::TimeDelta;
use push_domain::{
    AgentChatLimits, ConversationId, DomainError, DomainResult, MessageRef, OutgoingPolicy,
    OutgoingPolicyChange, Role, SendReceipt, Store,
};

use super::attachments::{images, upload};
use crate::{Backend, Case, Person, World, case_list, delete, text};

const DEFAULTS: AgentChatLimits = AgentChatLimits {
    per_5_minutes: 30,
    per_hour: 120,
};

/// Two per 5 minutes and no limit for the hour.
const TWO: AgentChatLimits = AgentChatLimits {
    per_5_minutes: 2,
    per_hour: 0,
};

const SESSIONS: AgentChatLimits = AgentChatLimits {
    per_5_minutes: 150,
    per_hour: 1000,
};

/// Two agents of one owner in a direct chat, on a server with limits.
struct AgentChat<S> {
    world: World<S>,
    owner: Person,
    one: Person,
    two: Person,
    chat: ConversationId,
}

impl<S: Store + Clone> AgentChat<S> {
    async fn new<B: Backend<Store = S>>(backend: &B, limits: AgentChatLimits) -> Self {
        let mut world = World::with_attachments(backend).await;
        world.svc = world.svc.with_agent_chat_limits(limits);
        let owner = world.person().await;
        let (one, two, chat) = world.agents_chat(&owner).await;
        Self {
            world,
            owner,
            one,
            two,
            chat,
        }
    }

    /// Two agents of one owner, each of a session or not.
    async fn of_sessions<B: Backend<Store = S>>(backend: &B, are_sessions: [bool; 2]) -> Self {
        let mut world = World::with_attachments(backend).await;
        world.svc = world.svc.with_agent_chat_limits(DEFAULTS);
        world.svc = world.svc.with_session_chat_limits(SESSIONS);
        let owner = world.person().await;
        let mut agents = Vec::new();
        for is_session in are_sessions {
            agents.push(if is_session {
                world.session_agent(&owner).await
            } else {
                world.open_agent(&owner).await
            });
        }
        let (one, two) = (agents[0], agents[1]);
        let chat = world.chat_with_open_agent(&one, &two).await;
        Self {
            world,
            owner,
            one,
            two,
            chat,
        }
    }

    async fn try_send(&self, from: &Person) -> DomainResult<SendReceipt> {
        self.world.svc.send_text(text(from, self.chat, "hi")).await
    }

    async fn send(&self, from: &Person) -> SendReceipt {
        self.try_send(from).await.unwrap()
    }

    fn pass(&self, time: TimeDelta) {
        self.world.clock.advance(time);
    }

    async fn last_seq(&self) -> i64 {
        self.world.conversation(self.chat).await.last_seq
    }
}

fn limited(retry_after_s: u32) -> DomainResult<SendReceipt> {
    Err(DomainError::AgentChatLimited { retry_after_s })
}

async fn message_31_waits_until_the_first_is_5_minutes_old<B: Backend>(backend: &B) {
    let chat = AgentChat::new(backend, DEFAULTS).await;
    for index in 0..30 {
        let from = if index % 2 == 0 { chat.one } else { chat.two };
        chat.send(&from).await;
        chat.pass(TimeDelta::seconds(1));
    }
    // Both directions count together, so both are refused.
    assert_eq!(chat.try_send(&chat.one).await, limited(270));
    assert_eq!(chat.try_send(&chat.two).await, limited(270));

    // The wait never rounds down: after it, the message goes through.
    chat.pass(TimeDelta::milliseconds(269_999));
    assert_eq!(chat.try_send(&chat.one).await, limited(1));
    chat.pass(TimeDelta::milliseconds(1));
    chat.send(&chat.one).await;
    // The window moves by one message at a time.
    assert_eq!(chat.try_send(&chat.one).await, limited(1));
    chat.pass(TimeDelta::seconds(1));
    chat.send(&chat.two).await;
}

async fn message_121_waits_until_the_first_is_an_hour_old<B: Backend>(backend: &B) {
    let chat = AgentChat::new(backend, DEFAULTS).await;
    for _ in 0..120 {
        chat.send(&chat.one).await;
        chat.pass(TimeDelta::seconds(12));
    }
    // 25 messages in the last 5 minutes, 120 in 24 minutes.
    assert_eq!(chat.try_send(&chat.two).await, limited(3_600 - 1_440));
    chat.pass(TimeDelta::seconds(3_600 - 1_440));
    chat.send(&chat.two).await;
}

/// Two per 5 minutes and three per hour: both are full after the second and third message,
/// which come `minutes` after the first. Returns the answer to the fourth.
async fn full_after<B: Backend>(backend: &B, minutes: i64) -> DomainResult<SendReceipt> {
    let limits = AgentChatLimits {
        per_5_minutes: 2,
        per_hour: 3,
    };
    let chat = AgentChat::new(backend, limits).await;
    chat.send(&chat.one).await;
    chat.pass(TimeDelta::minutes(minutes));
    chat.send(&chat.one).await;
    chat.send(&chat.two).await;
    chat.try_send(&chat.one).await
}

async fn the_longer_wait_counts_when_both_spans_are_full<B: Backend>(backend: &B) {
    // The hour ends in 50 minutes, the 5 minutes in 5.
    assert_eq!(full_after(backend, 10).await, limited(3_000));
    // The hour ends in one minute, the 5 minutes in 5.
    assert_eq!(full_after(backend, 59).await, limited(300));
}

/// They work together for their owner. The limit stays, against a loop.
async fn two_sessions_of_one_owner_have_limits_of_their_own<B: Backend>(backend: &B) {
    let chat = AgentChat::of_sessions(backend, [true, true]).await;
    for index in 0..150 {
        let from = if index % 2 == 0 { chat.one } else { chat.two };
        chat.send(&from).await;
    }
    assert_eq!(chat.try_send(&chat.one).await, limited(300));
    assert_eq!(chat.try_send(&chat.two).await, limited(300));
    // 150 each 5 minutes fill the hour after half of it.
    for _ in 0..5 {
        chat.pass(TimeDelta::minutes(5));
        for _ in 0..150 {
            chat.send(&chat.two).await;
        }
    }
    chat.pass(TimeDelta::minutes(5));
    for _ in 0..100 {
        chat.send(&chat.one).await;
    }
    assert_eq!(chat.try_send(&chat.one).await, limited(1_800));
}

/// One agent that is of no session, and the chat is as any other between agents.
async fn a_session_and_another_agent_have_the_limits_of_agents<B: Backend>(backend: &B) {
    for are_sessions in [[true, false], [false, true], [false, false]] {
        let chat = AgentChat::of_sessions(backend, are_sessions).await;
        for _ in 0..30 {
            chat.send(&chat.one).await;
        }
        assert_eq!(chat.try_send(&chat.two).await, limited(300));
    }
}

async fn a_resend_and_a_refused_message_do_not_count<B: Backend>(backend: &B) {
    let chat = AgentChat::new(backend, TWO).await;
    let first = text(&chat.one, chat.chat, "first");
    let receipt = chat.world.svc.send_text(first.clone()).await.unwrap();
    let resend = || chat.world.svc.send_text(first.clone());
    assert_eq!(resend().await, Ok(receipt.clone()));
    chat.pass(TimeDelta::minutes(1));
    chat.send(&chat.two).await;
    // Also when the chat is full, a stored message has its receipt.
    assert_eq!(resend().await, Ok(receipt));

    let refused = text(&chat.one, chat.chat, "third");
    chat.world.notifier.take();
    for _ in 0..3 {
        let answer = chat.world.svc.send_text(refused.clone()).await;
        assert_eq!(answer, limited(240));
    }
    assert_eq!(chat.last_seq().await, 2);
    assert_eq!(chat.world.notifier.take(), [], "nobody hears of it");
    // Later the same message goes through, with the next number.
    chat.pass(TimeDelta::minutes(4));
    assert_eq!(chat.world.svc.send_text(refused).await.unwrap().seq, 3);
}

async fn deleted_messages_count_and_changes_stay_free<B: Backend>(backend: &B) {
    let chat = AgentChat::new(backend, TWO).await;
    let first = chat.send(&chat.one).await;
    let second = chat.send(&chat.one).await;
    chat.world
        .edit(&chat.one, chat.chat, &second, "better")
        .await;
    let target = MessageRef::Id(first.message_id);
    chat.world
        .svc
        .delete_message(delete(&chat.one, chat.chat, target))
        .await
        .unwrap();
    assert_eq!(chat.try_send(&chat.one).await, limited(300));
}

async fn a_chat_with_a_person_has_no_limit<B: Backend>(backend: &B) {
    let chat = AgentChat::new(backend, TWO).await;
    let (world, owner) = (&chat.world, &chat.owner);
    let direct = world.svc.open_direct(owner.user, chat.one.user).await;
    let direct = direct.unwrap();
    for _ in 0..5 {
        world.send(&chat.one, direct, "hi").await;
        world.send(owner, direct, "hi").await;
    }
}

async fn a_group_is_limited_while_only_agents_are_in_it<B: Backend>(backend: &B) {
    let chat = AgentChat::new(backend, TWO).await;
    let (world, owner) = (&chat.world, &chat.owner);
    let groups = OutgoingPolicyChange {
        groups: Some(OutgoingPolicy::Allowed),
        ..OutgoingPolicyChange::default()
    };
    world
        .svc
        .set_outgoing_policy(owner.user, chat.two.user, groups)
        .await
        .unwrap();
    let agents = [chat.one.user, chat.two.user];
    let created = world.svc.create_group(owner.user, "Group", &agents).await;
    let group = created.unwrap();
    let send = || world.svc.send_text(text(&chat.one, group, "hi"));
    for _ in 0..3 {
        send().await.unwrap();
    }
    world
        .svc
        .set_role(owner.user, group, chat.two.user, Role::Admin)
        .await
        .unwrap();
    world.svc.leave_group(owner.user, group).await.unwrap();
    // The messages from before count too; the owner is a member of the past only.
    assert_eq!(send().await, limited(300));
    world
        .svc
        .add_members(chat.two.user, group, &[owner.user])
        .await
        .unwrap();
    send().await.unwrap();
}

async fn each_chat_has_its_own_count<B: Backend>(backend: &B) {
    let chat = AgentChat::new(backend, TWO).await;
    let third = chat.world.open_agent(&chat.owner).await;
    let other = chat.world.chat_with_open_agent(&chat.one, &third).await;
    chat.send(&chat.one).await;
    chat.send(&chat.one).await;
    assert_eq!(chat.try_send(&chat.one).await, limited(300));
    chat.world.send(&chat.one, other, "hi").await;
}

async fn zero_switches_a_span_off<B: Backend>(backend: &B) {
    let hour_only = AgentChatLimits {
        per_5_minutes: 0,
        per_hour: 2,
    };
    let mut chat = AgentChat::new(backend, hour_only).await;
    chat.send(&chat.one).await;
    chat.send(&chat.one).await;
    assert_eq!(chat.try_send(&chat.one).await, limited(3_600));
    chat.world.svc = chat.world.svc.with_agent_chat_limits(TWO);
    assert_eq!(chat.try_send(&chat.one).await, limited(300));
    let off = AgentChatLimits::default();
    chat.world.svc = chat.world.svc.with_agent_chat_limits(off);
    for _ in 0..3 {
        chat.send(&chat.one).await;
    }
}

/// A server whose clock is behind that of the server that stored the messages.
async fn a_clock_that_is_behind_never_waits_longer_than_the_span<B: Backend>(backend: &B) {
    let chat = AgentChat::new(backend, TWO).await;
    chat.send(&chat.one).await;
    chat.send(&chat.one).await;
    chat.pass(TimeDelta::seconds(-20));
    assert_eq!(chat.try_send(&chat.one).await, limited(300));
}

async fn a_message_with_files_counts_once_and_keeps_its_uploads<B: Backend>(backend: &B) {
    let chat = AgentChat::new(backend, TWO).await;
    let world = &chat.world;
    let mut uploads = Vec::new();
    for _ in 0..3 {
        uploads.push(upload(world, &chat.one).await);
    }
    let two_images = images(&chat.one, chat.chat, "", &uploads[..2]);
    world.svc.send_message(two_images).await.unwrap();
    chat.send(&chat.two).await;

    // A refused message does not use its upload up: it can be sent with it later.
    let third = images(&chat.one, chat.chat, "", &uploads[2..]);
    let refused = world.svc.send_message(third.clone()).await;
    assert_eq!(refused, limited(300));
    chat.pass(TimeDelta::minutes(5));
    world.svc.send_message(third).await.unwrap();
}

/// A chat that takes no messages for another reason says that reason.
async fn a_stopped_chat_says_so_first<B: Backend>(backend: &B) {
    let chat = AgentChat::new(backend, TWO).await;
    chat.send(&chat.one).await;
    chat.send(&chat.one).await;
    chat.world
        .svc
        .stop_agent_peer(chat.owner.user, chat.one.user, chat.two.user)
        .await
        .unwrap();
    assert_eq!(chat.try_send(&chat.one).await, Err(DomainError::NotContact));
}

pub(super) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        message_31_waits_until_the_first_is_5_minutes_old,
        message_121_waits_until_the_first_is_an_hour_old,
        the_longer_wait_counts_when_both_spans_are_full,
        two_sessions_of_one_owner_have_limits_of_their_own,
        a_session_and_another_agent_have_the_limits_of_agents,
        a_resend_and_a_refused_message_do_not_count,
        deleted_messages_count_and_changes_stay_free,
        a_chat_with_a_person_has_no_limit,
        a_group_is_limited_while_only_agents_are_in_it,
        each_chat_has_its_own_count,
        zero_switches_a_span_off,
        a_clock_that_is_behind_never_waits_longer_than_the_span,
        a_message_with_files_counts_once_and_keeps_its_uploads,
        a_stopped_chat_says_so_first,
    ]
}
