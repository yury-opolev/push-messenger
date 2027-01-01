//! What the notifier hears of stored messages: each message once, and nothing else.

use push_domain::{
    Clock, ContentType, ConversationId, MessageRef, NewMessage, ReactionChangeId, SendReceipt,
    SetReaction, Store,
};

use super::attachments::{images, upload};
use super::rich::{APPROVAL, answer};
use crate::{Backend, Case, Person, World, case_list, delete, message, text};

/// What the notifier should hear of a message of `from` to `to`.
fn stored<S: Store + Clone>(
    world: &World<S>,
    conversation: ConversationId,
    from: &Person,
    to: &[&Person],
    content_type: ContentType,
) -> NewMessage {
    let mut recipients: Vec<_> = to.iter().map(|person| person.user).collect();
    recipients.sort();
    NewMessage {
        conversation,
        sender: from.user,
        recipients,
        content_type,
        asks: content_type == ContentType::Rich,
        sent_at: world.clock.now(),
    }
}

async fn send_as<S: Store + Clone>(
    world: &World<S>,
    from: &Person,
    chat: ConversationId,
    content_type: ContentType,
    body: &str,
) -> SendReceipt {
    let command = message(from, chat, content_type, body);
    world.svc.send_message(command).await.unwrap()
}

async fn each_kind_of_message_is_told_once<B: Backend>(backend: &B) {
    let world = World::with_attachments(backend).await;
    world.svc.seed_builtin_templates().await.unwrap();
    let person = world.person().await;
    let agent = world.agent(&person).await;
    let opened = world.svc.open_direct(person.user, agent.user).await;
    let chat = opened.unwrap();
    assert_eq!(world.notifier.take_messages(), []);

    world.send(&person, chat, "a text").await;
    let image = upload(&world, &person).await;
    let with_image = images(&person, chat, "", &[image]);
    world.svc.send_message(with_image).await.unwrap();
    let card = send_as(&world, &agent, chat, ContentType::Rich, APPROVAL).await;
    let body = answer(&card, &["approve"]);
    send_as(&world, &person, chat, ContentType::Answer, &body).await;

    let from_person = |kind| stored(&world, chat, &person, &[&agent], kind);
    assert_eq!(
        world.notifier.take_messages(),
        [
            from_person(ContentType::Text),
            from_person(ContentType::Text),
            stored(&world, chat, &agent, &[&person], ContentType::Rich),
            from_person(ContentType::Answer),
        ]
    );
}

/// A plan only shows how far the work is: nobody has to answer it.
async fn a_card_without_a_choice_asks_nothing<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    world.svc.seed_builtin_templates().await.unwrap();
    let person = world.person().await;
    let agent = world.agent(&person).await;
    let chat = world.svc.open_direct(person.user, agent.user).await;
    let plan = r#"{"tpl":"agent.plan@1","params":{"title":"Plan","steps":[],"state":"running"},"fallback":"Plan"}"#;

    send_as(&world, &agent, chat.unwrap(), ContentType::Rich, plan).await;

    let told = world.notifier.take_messages();
    assert_eq!(told.len(), 1);
    assert!(!told[0].asks);
}

async fn a_group_message_names_the_other_current_members<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let (carol, dave) = (world.person().await, world.person().await);
    let group = world.group(&alice, &[&bob, &carol, &dave]).await;
    let left = world.svc.leave_group(dave.user, group).await;
    left.unwrap();
    assert_eq!(world.notifier.take_messages(), [], "system entries");

    world.send(&bob, group, "hi").await;

    let expected = stored(&world, group, &bob, &[&alice, &carol], ContentType::Text);
    assert_eq!(world.notifier.take_messages(), [expected]);
}

async fn a_retry_a_change_and_a_refused_message_are_not_told<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let command = text(&alice, chat, "hi");
    let sent = world.svc.send_text(command.clone()).await.unwrap();
    assert_eq!(world.notifier.take_messages().len(), 1);

    world.svc.send_text(command).await.unwrap();
    world.edit(&alice, chat, &sent, "hello").await;
    let reaction = SetReaction {
        user: bob.user,
        change: ReactionChangeId::new(),
        conversation: chat,
        message: sent.message_id,
        emoji: Some("\u{1f44d}".to_owned()),
    };
    world.svc.set_reaction(reaction).await.unwrap();
    let deletion = delete(&alice, chat, MessageRef::Id(sent.message_id));
    world.svc.delete_message(deletion).await.unwrap();
    let stranger = world.person().await;
    let refused = world.svc.send_text(text(&stranger, chat, "hi")).await;

    assert!(refused.is_err());
    assert_eq!(world.notifier.take_messages(), []);
}

pub(super) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        each_kind_of_message_is_told_once,
        a_card_without_a_choice_asks_nothing,
        a_group_message_names_the_other_current_members,
        a_retry_a_change_and_a_refused_message_are_not_told,
    ]
}
