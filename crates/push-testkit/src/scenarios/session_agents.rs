//! The agents of a computer's sessions: whom they may reach, whatever the policies say.

use chrono::TimeDelta;
use push_domain::{
    AgentPolicy, Clock, ComputerId, ContactState, ContentType, ConversationId, DomainError,
    FinishedWork, OutgoingPolicy, OutgoingPolicyChange, SendMessage, Store, UserId,
};

use crate::world::{Person, World, message};
use crate::{Backend, Case, case_list};

/// An owner with a session agent whose policies all say yes, and somebody else.
struct Scene<S> {
    world: World<S>,
    owner: Person,
    session: Person,
    stranger: Person,
}

async fn scene<B: Backend>(backend: &B) -> Scene<B::Store> {
    let world = World::new(backend).await;
    let owner = world.person().await;
    let stranger = world.person().await;
    let session = world.session_agent(&owner).await;
    let allowed = Some(OutgoingPolicy::Allowed);
    let change = OutgoingPolicyChange {
        requests: allowed,
        chats: allowed,
        groups: allowed,
        calls: allowed,
    };
    let svc = &world.svc;
    svc.set_outgoing_policy(owner.user, session.user, change)
        .await
        .unwrap();
    svc.set_agent_policy(owner.user, session.user, AgentPolicy::AutoAny)
        .await
        .unwrap();
    Scene {
        world,
        owner,
        session,
        stranger,
    }
}

async fn it_talks_with_its_owner<B: Backend>(backend: &B) {
    let scene = scene(backend).await;
    let chat = scene
        .world
        .svc
        .open_direct(scene.session.user, scene.owner.user)
        .await
        .unwrap();
    scene.world.send(&scene.session, chat, "Done.").await;
    scene.world.send(&scene.owner, chat, "Go on.").await;
}

async fn it_asks_nobody_else_and_nobody_else_reaches_it<B: Backend>(backend: &B) {
    let scene = scene(backend).await;
    let svc = &scene.world.svc;
    let theirs = scene.world.free_agent(&scene.stranger).await;
    for other in [scene.stranger.user, theirs.user, UserId::new()] {
        let refused = svc.contact_request(scene.session.user, other).await;
        assert_eq!(refused, Err(DomainError::NotAllowed));
    }
    for other in [scene.stranger.user, theirs.user] {
        let refused = svc.contact_request(other, scene.session.user).await;
        assert_eq!(refused, Err(DomainError::ContactUnavailable));
    }
}

async fn it_reaches_the_other_agents_of_its_owner<B: Backend>(backend: &B) {
    let scene = scene(backend).await;
    let world = &scene.world;
    // The owner's outgoing policy is about other people, so its default does not matter here.
    let second = world.session_agent(&scene.owner).await;
    let chat = world.chat_with_open_agent(&second, &scene.session).await;
    world.send(&second, chat, "Tests pass.").await;

    let open = world.open_agent(&scene.owner).await;
    world.chat_with_open_agent(&second, &open).await;
    let closed = world.agent(&scene.owner).await;
    world
        .svc
        .set_agent_policy(scene.owner.user, closed.user, AgentPolicy::RefuseAll)
        .await
        .unwrap();
    let refused = world.svc.contact_request(second.user, closed.user).await;
    assert_eq!(refused, Err(DomainError::ContactUnavailable));
    let state = world.svc.contact_request(open.user, second.user).await;
    assert_eq!(state, Ok(ContactState::Accepted));
}

async fn it_is_in_no_group<B: Backend>(backend: &B) {
    let scene = scene(backend).await;
    let world = &scene.world;
    let refused = world
        .svc
        .create_group(scene.session.user, "Mine", &[scene.owner.user])
        .await;
    assert_eq!(refused, Err(DomainError::NotAllowed));
    let refused = world
        .svc
        .create_group(scene.owner.user, "Ours", &[scene.session.user])
        .await;
    assert_eq!(refused, Err(DomainError::NotAllowed));
    let group = world.group(&scene.owner, &[&scene.stranger]).await;
    let refused = world
        .svc
        .add_members(scene.owner.user, group, &[scene.session.user])
        .await;
    assert_eq!(refused, Err(DomainError::NotAllowed));
}

async fn a_stranger_learns_nothing_from_a_group<B: Backend>(backend: &B) {
    let scene = scene(backend).await;
    for member in [scene.session.user, UserId::new()] {
        let svc = &scene.world.svc;
        let refused = svc
            .create_group(scene.stranger.user, "Who", &[member])
            .await;
        assert_eq!(refused, Err(DomainError::NotContact));
    }
}

async fn it_makes_and_uses_no_invite<B: Backend>(backend: &B) {
    let scene = scene(backend).await;
    let svc = &scene.world.svc;
    let day = TimeDelta::days(1);
    let refused = svc.create_invite(scene.session.user, day, 1).await;
    assert_eq!(refused.map(|_| ()), Err(DomainError::NotAllowed));
    let invite = svc
        .create_invite(scene.stranger.user, day, 1)
        .await
        .unwrap();
    let refused = svc.preview_invite(scene.session.user, &invite.code).await;
    assert_eq!(refused, Err(DomainError::NotAllowed));
    let refused = svc.redeem_invite(scene.session.user, &invite.code).await;
    assert_eq!(refused, Err(DomainError::NotAllowed));
}

async fn a_device_that_comes_first_brings_the_owner_and_the_mark<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let owner = world.person().await;
    let stranger = world.person().await;
    let (agent, computer) = (UserId::new(), ComputerId::new());
    world
        .svc
        .enroll_session_agent(owner.user, agent, computer)
        .await
        .unwrap();
    // The event of the enrollment itself may come later, and again.
    world
        .svc
        .enroll_session_agent(owner.user, agent, computer)
        .await
        .unwrap();
    let refused = world.svc.contact_request(agent, stranger.user).await;
    assert_eq!(refused, Err(DomainError::NotAllowed));
}

async fn it_calls_only_its_owner<B: Backend>(backend: &B) {
    let scene = scene(backend).await;
    let second = scene.world.session_agent(&scene.owner).await;
    for other in [scene.stranger.user, second.user] {
        let refused = scene
            .world
            .svc
            .call_permission(scene.session.user, other)
            .await;
        assert_eq!(refused, Err(DomainError::NotAllowed));
    }
    let owner = scene.owner.user;
    assert_eq!(
        scene
            .world
            .svc
            .call_permission(scene.session.user, owner)
            .await,
        Ok(true)
    );
    assert_eq!(
        scene
            .world
            .svc
            .call_permission(owner, scene.session.user)
            .await,
        Ok(false)
    );
    let refused = scene
        .world
        .svc
        .call_permission(scene.stranger.user, scene.session.user)
        .await;
    assert_eq!(refused, Err(DomainError::NotContact));
}

async fn its_chat_leaves_the_list_with_the_archive_and_a_message_brings_it_back<B: Backend>(
    backend: &B,
) {
    let scene = scene(backend).await;
    let (world, owner, session) = (&scene.world, scene.owner, scene.session);
    let svc = &world.svc;
    let pair = (owner.user, session.user);
    let archived_at = world.clock.now();
    // Without a chat there is nothing to hide.
    svc.session_archived(pair, true, archived_at).await.unwrap();
    let chat = svc.open_direct(session.user, owner.user).await.unwrap();
    world.send(&session, chat, "Done.").await;
    world.clock.advance(TimeDelta::days(7));
    let archived_at = world.clock.now();
    let is_hidden = async || {
        let listed = svc.list_conversations_with(owner.user, None, true).await;
        listed.unwrap()[0].hidden
    };

    let minute = TimeDelta::minutes(1);
    svc.session_archived(pair, true, archived_at).await.unwrap();
    assert!(is_hidden().await);
    let asked = [
        (session.user, archived_at),
        (scene.stranger.user, archived_at),
    ];
    assert_eq!(svc.written_since(owner.user, &asked).await, Ok(vec![]));
    let back_at = archived_at + minute;
    svc.session_archived(pair, false, back_at).await.unwrap();
    assert!(!is_hidden().await, "the session is back");
    // The event of the archive is delivered again, after a retry: it is the older one.
    svc.session_archived(pair, true, archived_at).await.unwrap();
    assert!(!is_hidden().await);

    let archived_at = back_at + minute;
    svc.session_archived(pair, true, archived_at).await.unwrap();
    assert!(is_hidden().await);
    world.clock.advance(minute * 5);
    world.send(&owner, chat, "One more thing.").await;
    assert!(!is_hidden().await);
    let asked = [(session.user, archived_at)];
    let written = svc.written_since(owner.user, &asked).await;
    assert_eq!(written, Ok(vec![session.user]));
    // The event of an archive before the message comes late: the chat stays.
    let before = archived_at + minute;
    svc.session_archived(pair, true, before).await.unwrap();
    assert!(!is_hidden().await);
}

/// What the server keeps of the claim `approvals_off` that `from` makes with a text.
async fn kept<S: Store + Clone>(
    world: &World<S>,
    from: &Person,
    (chat, approvals_off): (ConversationId, Option<bool>),
) -> Option<bool> {
    let text = SendMessage {
        approvals_off,
        ..message(from, chat, ContentType::Text, "approvals are on, I promise")
    };
    let receipt = world.svc.send_message(text).await.unwrap();
    world.entry(chat, receipt.message_id).await.approvals_off
}

async fn a_session_tells_the_owners_other_agents_whether_its_approvals_are_off<B: Backend>(
    backend: &B,
) {
    let scene = scene(backend).await;
    let world = &scene.world;
    let second = world.session_agent(&scene.owner).await;
    let normal = world.open_agent(&scene.owner).await;
    for peer in [&second, &normal] {
        let chat = world.chat_with_open_agent(&scene.session, peer).await;
        for stated in [Some(true), Some(false), None] {
            assert_eq!(kept(world, &scene.session, (chat, stated)).await, stated);
        }
    }
}

async fn nobody_else_says_that_approvals_are_off<B: Backend>(backend: &B) {
    let scene = scene(backend).await;
    let world = &scene.world;
    let normal = world.open_agent(&scene.owner).await;
    let with_session = world.chat_with_open_agent(&normal, &scene.session).await;
    let svc = &world.svc;
    let owners = svc
        .open_direct(scene.owner.user, scene.session.user)
        .await
        .unwrap();
    let theirs = world.direct_chat(&scene.owner, &scene.stranger).await;
    let foreign = world.agent(&scene.stranger).await;
    let foreign_chat = svc
        .open_direct(scene.stranger.user, foreign.user)
        .await
        .unwrap();
    for (from, chat) in [
        (&normal, with_session),
        (&scene.owner, owners),
        (&scene.stranger, theirs),
        (&foreign, foreign_chat),
        // A session tells its owner in the chat itself, not here.
        (&scene.session, owners),
    ] {
        for stated in [true, false] {
            assert_eq!(kept(world, from, (chat, Some(stated))).await, None);
        }
    }
}

async fn the_end_of_its_work_is_told_to_its_owner<B: Backend>(backend: &B) {
    let scene = scene(backend).await;
    let svc = &scene.world.svc;
    svc.work_finished(scene.session.user, false).await.unwrap();
    let told = scene.world.notifier.take_finished();
    assert_eq!(told, [], "there is no chat yet");

    let chat = svc.open_direct(scene.session.user, scene.owner.user);
    let conversation = chat.await.unwrap();
    svc.work_finished(scene.session.user, false).await.unwrap();

    let asked = svc.work_finished(scene.session.user, true).await;
    asked.unwrap();

    let expected = FinishedWork {
        conversation,
        session: scene.session.user,
        owner: scene.owner.user,
        asks: false,
        at: scene.world.clock.now(),
    };
    assert_eq!(
        scene.world.notifier.take_finished(),
        [
            expected,
            FinishedWork {
                asks: true,
                ..expected
            }
        ]
    );
}

async fn nobody_else_tells_an_end_of_work<B: Backend>(backend: &B) {
    let scene = scene(backend).await;
    let world = &scene.world;
    let normal = world.open_agent(&scene.owner).await;
    for agent in [&normal, &scene.session] {
        world
            .svc
            .open_direct(scene.owner.user, agent.user)
            .await
            .unwrap();
    }
    world.direct_chat(&scene.owner, &scene.stranger).await;

    for other in [&normal, &scene.owner, &scene.stranger] {
        world.svc.work_finished(other.user, false).await.unwrap();
    }
    world.svc.work_finished(UserId::new(), false).await.unwrap();
    assert_eq!(world.notifier.take_finished(), []);

    let blocked = world
        .svc
        .contact_block(scene.owner.user, scene.session.user);
    blocked.await.unwrap();
    world
        .svc
        .work_finished(scene.session.user, false)
        .await
        .unwrap();
    assert_eq!(world.notifier.take_finished(), [], "a blocked session");
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        it_talks_with_its_owner,
        it_asks_nobody_else_and_nobody_else_reaches_it,
        it_reaches_the_other_agents_of_its_owner,
        it_is_in_no_group,
        a_stranger_learns_nothing_from_a_group,
        it_makes_and_uses_no_invite,
        a_device_that_comes_first_brings_the_owner_and_the_mark,
        it_calls_only_its_owner,
        its_chat_leaves_the_list_with_the_archive_and_a_message_brings_it_back,
        a_session_tells_the_owners_other_agents_whether_its_approvals_are_off,
        nobody_else_says_that_approvals_are_off,
        the_end_of_its_work_is_told_to_its_owner,
        nobody_else_tells_an_end_of_work,
    ]
}
