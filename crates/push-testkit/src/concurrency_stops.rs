//! Stops of an agent's chat that race what they end. They need a store whose transactions
//! run concurrently.

use std::sync::Arc;
use std::time::Duration;

use push_domain::{
    Clock, ConversationId, DomainError, DomainResult, OutgoingPolicy, OutgoingPolicyChange, StopTx,
    Store, Tx, UserId,
};
use tokio::task::JoinHandle;

use crate::{Backend, Case, Person, World, case_list, text};

const RACES: usize = 20;
/// Far more messages than fit beside one stop, so that a stop without effect ends the test.
const MAX_SENDS: usize = 1000;

/// An owner, their agent and a person who is the agent's contact.
struct Pair<S> {
    world: Arc<World<S>>,
    owner: Person,
    agent: Person,
    person: Person,
}

impl<S: Store + Clone + 'static> Pair<S> {
    async fn new(world: &Arc<World<S>>) -> Self {
        let [owner, person] = [world.person().await, world.person().await];
        let agent = world.free_agent(&owner).await;
        let change = OutgoingPolicyChange {
            groups: Some(OutgoingPolicy::Allowed),
            calls: Some(OutgoingPolicy::Allowed),
            ..OutgoingPolicyChange::default()
        };
        world
            .svc
            .set_outgoing_policy(owner.user, agent.user, change)
            .await
            .unwrap();
        world.befriend(&agent, &person).await;
        Self {
            world: Arc::clone(world),
            owner,
            agent,
            person,
        }
    }

    /// The two in both orders of who acts on whom.
    fn sides(&self) -> [(Person, Person); 2] {
        [(self.agent, self.person), (self.person, self.agent)]
    }

    async fn stop(&self) {
        self.world
            .svc
            .stop_agent_peer(self.owner.user, self.agent.user, self.person.user)
            .await
            .unwrap();
    }

    /// Starts `action` while a stop holds both users' locks, lets it reach them, commits
    /// the stop and returns the action's answer.
    async fn answer_behind_a_stop<T: Send + 'static>(
        &self,
        action: impl Future<Output = DomainResult<T>> + Send + 'static,
    ) -> DomainResult<T> {
        let mut holder = self.world.store.begin().await.unwrap();
        let (agent, person) = (self.agent.user, self.person.user);
        holder.lock_users(&[agent, person]).await.unwrap();
        holder
            .put_stop(agent, person, self.world.clock.now())
            .await
            .unwrap();
        let action = tokio::spawn(action);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!action.is_finished(), "the action waits for the stop");
        holder.commit().await.unwrap();
        action.await.unwrap()
    }
}

/// Makes a group of `me` and `peer`.
fn make_group<S: Store + Clone + 'static>(
    world: &Arc<World<S>>,
    me: Person,
    peer: Person,
) -> impl Future<Output = DomainResult<ConversationId>> + Send + 'static {
    let world = Arc::clone(world);
    async move { world.svc.create_group(me.user, "Race", &[peer.user]).await }
}

/// Adds `peer` to `group`, for its admin `me`.
fn add_member<S: Store + Clone + 'static>(
    world: &Arc<World<S>>,
    me: Person,
    group: ConversationId,
    peer: Person,
) -> impl Future<Output = DomainResult<()>> + Send + 'static {
    let world = Arc::clone(world);
    async move { world.svc.add_members(me.user, group, &[peer.user]).await }
}

async fn own_group<S: Store + Clone>(world: &World<S>, me: &Person) -> ConversationId {
    world.svc.create_group(me.user, "Own", &[]).await.unwrap()
}

async fn conversations<S: Store + Clone>(world: &World<S>, user: UserId) -> usize {
    let listed = world.svc.list_conversations(user, None).await.unwrap();
    listed.len()
}

/// The action was carried out, or refused as between strangers.
fn assert_done_or_refused<T: std::fmt::Debug>(answer: DomainResult<T>) {
    assert!(
        matches!(answer, Ok(_) | Err(DomainError::NotContact)),
        "{answer:?}"
    );
}

/// Sends messages one after the other until one is refused, and returns that answer; `None`
/// if none of [`MAX_SENDS`] is.
fn send_until_refused<S: Store + Clone + 'static>(
    world: &Arc<World<S>>,
    from: Person,
    chat: ConversationId,
) -> JoinHandle<Option<DomainError>> {
    let world = Arc::clone(world);
    tokio::spawn(async move {
        for _ in 0..MAX_SENDS {
            if let Err(refused) = world.svc.send_text(text(&from, chat, "again")).await {
                return Some(refused);
            }
        }
        None
    })
}

async fn a_send_beside_a_stop_is_stored_before_it_or_refused<B: Backend>(backend: &B) {
    let world = Arc::new(World::new(backend).await);
    for round in 0..RACES {
        let pair = Pair::new(&world).await;
        let (from, to) = pair.sides()[round % 2];
        let chat = world.svc.open_direct(from.user, to.user).await.unwrap();
        let sender = send_until_refused(&world, from, chat);
        pair.stop().await;
        let stored = world.conversation(chat).await.last_seq;
        assert_eq!(sender.await.unwrap(), Some(DomainError::NotContact));
        assert_eq!(world.conversation(chat).await.last_seq, stored);
    }
}

async fn a_group_made_beside_a_stop_is_made_before_it_or_refused<B: Backend>(backend: &B) {
    let world = Arc::new(World::new(backend).await);
    for round in 0..RACES {
        let pair = Pair::new(&world).await;
        let (me, peer) = pair.sides()[round % 2];
        let own = own_group(&world, &me).await;
        let made = tokio::spawn(make_group(&world, me, peer));
        let added = tokio::spawn(add_member(&world, me, own, peer));
        pair.stop().await;
        let joined = conversations(&world, peer.user).await;
        assert_done_or_refused(made.await.unwrap());
        assert_done_or_refused(added.await.unwrap());
        assert_eq!(conversations(&world, peer.user).await, joined);
    }
}

/// The contact was read before the stop committed: the check under the locks refuses it.
async fn a_group_that_waits_for_a_stop_is_refused<B: Backend>(backend: &B) {
    let world = Arc::new(World::new(backend).await);
    for side in 0..2 {
        let pair = Pair::new(&world).await;
        let (me, peer) = pair.sides()[side];
        let made = pair
            .answer_behind_a_stop(make_group(&world, me, peer))
            .await;
        assert_eq!(made, Err(DomainError::NotContact));

        let pair = Pair::new(&world).await;
        let (me, peer) = pair.sides()[side];
        let own = own_group(&world, &me).await;
        let added = pair
            .answer_behind_a_stop(add_member(&world, me, own, peer))
            .await;
        assert_eq!(added, Err(DomainError::NotContact));
        assert_eq!(world.member(own, &peer).await, None);
    }
}

async fn a_call_that_waits_for_a_stop_is_refused<B: Backend>(backend: &B) {
    let world = Arc::new(World::new(backend).await);
    let pair = Pair::new(&world).await;
    let (agent, person) = (pair.agent.user, pair.person.user);
    let call = {
        let world = Arc::clone(&world);
        async move { world.svc.call_permission(agent, person).await }
    };
    assert_eq!(
        pair.answer_behind_a_stop(call).await,
        Err(DomainError::NotContact)
    );
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        a_send_beside_a_stop_is_stored_before_it_or_refused,
        a_group_made_beside_a_stop_is_made_before_it_or_refused,
        a_group_that_waits_for_a_stop_is_refused,
        a_call_that_waits_for_a_stop_is_refused,
    ]
}
