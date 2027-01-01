//! Who gets a push, and for what.

use push_domain::{
    ContentType, DeleteMessage, EditText, MessageRef, PushKinds, ReactionChangeId, SetReaction,
};

use super::{Env, MESSAGES, Party, message, names};

const APPROVAL: &str = r#"{"tpl":"agent.approval@1","params":{"title":"Deploy v2","details":"Ship it?"},"fallback":"Deploy v2?"}"#;

#[tokio::test]
async fn every_device_of_the_other_that_wants_messages_gets_one() {
    let env = Env::new().await;
    let (alice, bob, chat) = env.chat().await;
    let device = env.device_of(bob.user).await;
    let tablet = env.device_of(bob.user).await;
    let calls_only = PushKinds {
        calls: true,
        missed_calls: true,
        ..PushKinds::default()
    };
    env.subscribe(alice, "alice", MESSAGES).await;
    env.subscribe(bob, "phone", MESSAGES).await;
    env.subscribe(Party { device, ..bob }, "laptop", MESSAGES)
        .await;
    let tablet = Party {
        device: tablet,
        ..bob
    };
    env.subscribe(tablet, "tablet", calls_only).await;

    env.send(alice, chat).await;

    assert_eq!(names(&env.requests(2).await), ["laptop", "phone"]);
}

#[tokio::test]
async fn a_group_message_goes_to_the_other_current_people_but_to_no_agent() {
    let env = Env::new().await;
    let (alice, bob) = env.friends().await;
    let (carol, agent) = (env.user().await, env.user().await);
    env.befriend(alice, carol).await;
    let enrolled = env.messaging.enroll_agent(alice.user, agent.user).await;
    enrolled.unwrap();
    let members = [bob.user, carol.user, agent.user];
    let group = env.messaging.create_group(alice.user, "Group", &members);
    let group = group.await.unwrap();
    for (person, name) in [
        (alice, "alice"),
        (bob, "bob"),
        (carol, "carol"),
        (agent, "agent"),
    ] {
        env.subscribe(person, name, MESSAGES).await;
    }

    env.send(alice, group).await;
    assert_eq!(names(&env.requests(2).await), ["bob", "carol"]);

    env.messaging.leave_group(carol.user, group).await.unwrap();
    env.after_the_window().await;
    env.send(agent, group).await;
    let requests = env.requests(4).await;
    assert_eq!(names(&requests[2..]), ["alice", "bob"]);
}

#[tokio::test]
async fn a_card_of_an_agent_makes_a_push_and_its_answer_none() {
    let env = Env::new().await;
    env.messaging.seed_builtin_templates().await.unwrap();
    let (owner, agent, bob) = (env.user().await, env.user().await, env.user().await);
    env.befriend(owner, bob).await;
    let enrolled = env.messaging.enroll_agent(owner.user, agent.user).await;
    enrolled.unwrap();
    let members = [agent.user, bob.user];
    let group = env.messaging.create_group(owner.user, "Group", &members);
    let group = group.await.unwrap();
    env.subscribe(owner, "owner", MESSAGES).await;
    env.subscribe(bob, "bob", MESSAGES).await;

    let card = message(agent, group, ContentType::Rich, APPROVAL);
    let card = env.messaging.send_message(card).await.unwrap();
    env.requests(2).await;
    env.after_the_window().await;
    let answer = format!(
        r#"{{"card":"{}","values":["approve"],"fallback":"Yes"}}"#,
        card.message_id
    );
    let answer = message(owner, group, ContentType::Answer, &answer);
    env.messaging.send_message(answer).await.unwrap();

    env.requests(2).await;
}

/// The window is over each time, so only the kind of the change keeps the push away.
#[tokio::test]
async fn a_retry_an_edit_a_deletion_and_a_reaction_make_no_push() {
    let env = Env::new().await;
    let (alice, bob, chat) = env.chat().await;
    env.subscribe(alice, "alice", MESSAGES).await;
    env.subscribe(bob, "phone", MESSAGES).await;
    let command = message(alice, chat, ContentType::Text, "hi");
    let sent = env.messaging.send_message(command.clone()).await.unwrap();
    env.requests(1).await;
    env.after_the_window().await;

    let retry = env.messaging.send_message(command).await.unwrap();
    assert_eq!(retry, sent);
    let target = MessageRef::Id(sent.message_id);
    let edit = EditText {
        sender: alice.user,
        device: alice.device,
        conversation: chat,
        client_msg_id: push_domain::ClientMsgId::new(),
        target,
        body: b"hello".to_vec(),
        client_ts: None,
    };
    env.messaging.edit_text(edit).await.unwrap();
    let reaction = SetReaction {
        user: bob.user,
        change: ReactionChangeId::new(),
        conversation: chat,
        message: sent.message_id,
        emoji: Some("\u{1f44d}".to_owned()),
    };
    env.messaging.set_reaction(reaction).await.unwrap();
    let deletion = DeleteMessage {
        sender: alice.user,
        device: alice.device,
        conversation: chat,
        client_msg_id: push_domain::ClientMsgId::new(),
        target,
    };
    env.messaging.delete_message(deletion).await.unwrap();

    env.requests(1).await;
}
