//! A former member of a group sees the title that it had when they left.

use chrono::TimeDelta;
use push_domain::{AgentPolicy, ConversationId, Store, SystemEvent};

use crate::world::{Person, World, system_events};
use crate::{Backend, Case, case_list};

async fn title<S: Store + Clone>(
    world: &World<S>,
    person: &Person,
    group: ConversationId,
) -> Option<String> {
    let svc = &world.svc;
    let listed = svc.list_conversations(person.user, None).await.unwrap();
    let row = listed.into_iter().find(|row| row.conversation_id == group);
    row.expect("the group is listed").title
}

fn named(title: &str) -> Option<String> {
    Some(title.to_owned())
}

async fn rename<S: Store + Clone>(
    world: &World<S>,
    admin: &Person,
    group: ConversationId,
    title: &str,
) {
    world.clock.advance(TimeDelta::minutes(1));
    let svc = &world.svc;
    svc.rename_group(admin.user, group, title).await.unwrap();
}

async fn a_former_member_sees_the_title_from_when_they_left<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let [admin, leaver, removed, stays] = [
        world.person().await,
        world.person().await,
        world.person().await,
        world.person().await,
    ];
    let group = world.group(&admin, &[&leaver, &removed, &stays]).await;
    let svc = &world.svc;
    rename(&world, &admin, group, "First").await;
    svc.leave_group(leaver.user, group).await.unwrap();
    rename(&world, &admin, group, "Second").await;
    svc.remove_member(admin.user, group, removed.user)
        .await
        .unwrap();
    rename(&world, &admin, group, "Third").await;

    assert_eq!(title(&world, &leaver, group).await, named("First"));
    assert_eq!(title(&world, &removed, group).await, named("Second"));
    assert_eq!(title(&world, &stays, group).await, named("Third"));
    // Nor does what they receive or read say a later one.
    let synced = svc.sync(leaver.device, 100).await.unwrap().entries;
    let read = svc.history(leaver.user, group, None, 100).await.unwrap();
    for entries in [synced, read.entries] {
        let titles: Vec<_> = system_events(&entries)
            .into_iter()
            .filter_map(|event| match event {
                Some(SystemEvent::Renamed { title, .. }) => Some(title),
                _ => None,
            })
            .collect();
        assert_eq!(titles, ["First"]);
    }
}

async fn each_leave_keeps_the_title_of_its_own_time<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (admin, member) = (world.person().await, world.person().await);
    let group = world.group(&admin, &[&member]).await;
    let svc = &world.svc;
    svc.leave_group(member.user, group).await.unwrap();
    rename(&world, &admin, group, "Second").await;
    assert_eq!(title(&world, &member, group).await, named("Group"));
    svc.add_members(admin.user, group, &[member.user])
        .await
        .unwrap();
    assert_eq!(title(&world, &member, group).await, named("Second"));
    rename(&world, &admin, group, "Third").await;
    assert_eq!(title(&world, &member, group).await, named("Third"));
    svc.leave_group(member.user, group).await.unwrap();
    rename(&world, &admin, group, "Fourth").await;
    assert_eq!(title(&world, &member, group).await, named("Third"));
}

/// Without a stored title, the group is listed without one.
async fn without_a_noted_title_a_former_member_sees_none<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (admin, member) = (world.person().await, world.person().await);
    let group = world.group(&admin, &[&member]).await;
    world.set_visibility(group, member.user, 1, Some(1)).await;
    assert_eq!(title(&world, &member, group).await, None);
    assert_eq!(title(&world, &admin, group).await, named("Group"));
}

async fn the_owner_sees_the_title_that_the_agent_sees<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (owner, admin) = (world.person().await, world.person().await);
    let agent = world.free_agent(&owner).await;
    let svc = &world.svc;
    svc.set_agent_policy(owner.user, agent.user, AgentPolicy::AutoAny)
        .await
        .unwrap();
    svc.contact_request(admin.user, agent.user).await.unwrap();
    let group = svc
        .create_group(admin.user, "Group", &[agent.user])
        .await
        .unwrap();
    svc.leave_group(agent.user, group).await.unwrap();
    rename(&world, &admin, group, "Later").await;
    let listed = svc.owner_conversations(owner.user, agent.user).await;
    let listed = listed.unwrap();
    let row = listed.iter().find(|row| row.conversation_id == group);
    assert_eq!(row.unwrap().title, named("Group"));
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        a_former_member_sees_the_title_from_when_they_left,
        each_leave_keeps_the_title_of_its_own_time,
        without_a_noted_title_a_former_member_sees_none,
        the_owner_sees_the_title_that_the_agent_sees,
    ]
}
