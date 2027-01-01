//! The agents of a computer's sessions (docs/computers.md). They work for one person: they reach
//! that person and the person's own agents, whatever the policies say.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::agents::Resolution;
use crate::clock::Clock;
use crate::error::{DomainError, DomainResult};
use crate::hiding::set_hidden_on;
use crate::ids::{ComputerId, ConversationId, UserId};
use crate::model::{ContentType, Conversation, Member, OutgoingKind, direct_key};
use crate::notify::{Event, FinishedWork, Notifier};
use crate::send::SendMessage;
use crate::service::Messaging;
use crate::stops::may_talk;
use crate::store::{Store, Tx};

/// Which accounts are agents, whose they are and which of them are of a session; part of
/// [`Tx`].
#[async_trait]
pub trait AgentOwnerTx: Send {
    /// Records the immutable owner once. Returns true only on the first enrollment;
    /// replay must not restore contacts subsequently blocked by either party.
    /// Both users must exist; a different existing owner is a storage error.
    async fn record_agent_owner(&mut self, agent: UserId, owner: UserId) -> DomainResult<bool>;
    /// Marks a recorded agent as the agent of a session on `computer`. A repeat changes
    /// nothing; a user who is no recorded agent is a storage error.
    async fn record_session_agent(
        &mut self,
        agent: UserId,
        computer: ComputerId,
    ) -> DomainResult<()>;
    /// Notes that auth-svc archived this session, or brought it back, at `at`. `false` when a
    /// later change is noted already, or the user is no session agent: then nothing changes.
    async fn note_archive_change(&mut self, agent: UserId, at: DateTime<Utc>)
    -> DomainResult<bool>;
    /// The computer of a session agent; `None` for anyone else, unknown users included.
    async fn session_computer(&mut self, user: UserId) -> DomainResult<Option<ComputerId>>;
}

/// Records the owner of an agent and, for the agent of a session, its computer. Returns
/// whether the owner is new.
pub(crate) async fn record_agent<T: Tx>(
    tx: &mut T,
    (owner, agent): (UserId, UserId),
    computer: Option<ComputerId>,
) -> DomainResult<bool> {
    let is_new = tx.record_agent_owner(agent, owner).await?;
    if let Some(computer) = computer {
        tx.record_session_agent(agent, computer).await?;
    }
    Ok(is_new)
}

/// Whether `user` is the agent of a session.
pub(crate) async fn is_session<T: Tx>(tx: &mut T, user: UserId) -> DomainResult<bool> {
    Ok(tx.session_computer(user).await?.is_some())
}

/// Whether an action of `agent` skips its owner's policy: a session agent that turns to
/// another agent of its owner. Everything else a session agent starts with somebody who is not
/// its owner is `NotAllowed`; that says nothing about whether `target` exists. `false` for an
/// ordinary agent.
pub(crate) async fn passes_as_session<T: Tx>(
    tx: &mut T,
    agent: UserId,
    (kind, target): (OutgoingKind, Option<UserId>),
) -> DomainResult<bool> {
    if !is_session(tx, agent).await? {
        return Ok(false);
    }
    let is_talk = matches!(kind, OutgoingKind::Request | OutgoingKind::Chat);
    if let Some(target) = target.filter(|_| is_talk)
        && tx.agent_owner(target).await? == tx.agent_owner(agent).await?
    {
        return Ok(true);
    }
    Err(DomainError::NotAllowed)
}

/// What `command` says about the approvals of its sender. Only the agent of a session is heard,
/// with a text that nobody but its owner's other agents can read. Anything else is dropped without
/// a word: an answer would tell who is a session.
pub(crate) async fn stated_approvals<T: Tx>(
    tx: &mut T,
    command: &SendMessage,
    members: &[Member],
) -> DomainResult<Option<bool>> {
    let is_text = command.content_type == ContentType::Text;
    let Some(stated) = command.approvals_off.filter(|_| is_text) else {
        return Ok(None);
    };
    if !is_session(tx, command.sender).await? {
        return Ok(None);
    }
    let owner = tx.agent_owner(command.sender).await?;
    for member in members {
        if tx.agent_owner(member.user_id).await? != owner {
            return Ok(None);
        }
    }
    Ok(Some(stated))
}

/// `NotAllowed` when one of `users` is a session agent: it is in no group.
pub(crate) async fn refuse_sessions<T: Tx>(tx: &mut T, users: &[UserId]) -> DomainResult<()> {
    for user in users {
        if is_session(tx, *user).await? {
            return Err(DomainError::NotAllowed);
        }
    }
    Ok(())
}

/// `NotAllowed` when the agent of a session calls somebody who is not its owner.
pub(crate) async fn refuse_session_call<T: Tx>(
    tx: &mut T,
    caller: UserId,
    callee: UserId,
) -> DomainResult<()> {
    if tx.agent_owner(caller).await? == Some(callee) {
        return Ok(());
    }
    refuse_sessions(tx, &[caller]).await
}

/// What becomes of a request to the agent of a session of `owner`: `owner` and the owner's
/// other agents are accepted, and everybody else is refused, whatever the policy says.
pub(crate) async fn resolve_for_session<T: Tx>(
    tx: &mut T,
    (from, agent): (UserId, UserId),
    owner: UserId,
) -> DomainResult<Resolution> {
    let is_own = from == owner || tx.agent_owner(from).await? == Some(owner);
    if is_own && !tx.is_user_deleted(agent).await? {
        Ok(Resolution::Accept)
    } else {
        Ok(Resolution::Refuse)
    }
}

impl<S: Store, C: Clock, N: Notifier> Messaging<S, C, N> {
    /// auth-svc changed something about the computers of `owner` (`computers.changed`): their
    /// devices read them again.
    pub async fn computers_changed(&self, owner: UserId) {
        self.publish(vec![Event::ComputersChanged { owner }]).await;
    }

    /// Whether `user` is the agent of a session.
    pub async fn is_session_agent(&self, user: UserId) -> DomainResult<bool> {
        let mut tx = self.store.begin().await?;
        let is_session = is_session(&mut tx, user).await?;
        tx.rollback().await?;
        Ok(is_session)
    }

    /// auth-svc archived a session agent at `at`, or brought it back then. The owner's chat with
    /// it leaves the owner's list, or comes back to it. The events may come late and in any
    /// order: an older one changes nothing, and a chat with a newer message stays.
    pub async fn session_archived(
        &self,
        (owner, agent): (UserId, UserId),
        archived: bool,
        at: DateTime<Utc>,
    ) -> DomainResult<()> {
        let mut tx = self.store.begin().await?;
        let mut events = Vec::new();
        if tx.note_archive_change(agent, at).await?
            && let Some(chat) = direct_chat(&mut tx, owner, agent).await?
            && !(archived && chat.updated_at > at)
        {
            events = set_hidden_on(&mut tx, (owner, chat.id), archived, self.moment()).await?;
        }
        tx.commit().await?;
        self.publish(events).await;
        Ok(())
    }

    /// `session` says that it ended its work and waits for its owner or, when it `asks`, for their
    /// answer to a question that went out as a text. Whether it is a session,
    /// whose it is and in which chat they talk comes from what is stored. From anybody else, and
    /// while the two may not talk, this is dropped without a word.
    pub async fn work_finished(&self, session: UserId, asks: bool) -> DomainResult<()> {
        let mut tx = self.store.begin().await?;
        let heard = owner_to_tell(&mut tx, session).await?;
        tx.rollback().await?;
        if let Some((owner, conversation)) = heard {
            self.notifier.work_finished(FinishedWork {
                conversation,
                session,
                owner,
                asks,
                at: self.clock.now(),
            });
        }
        Ok(())
    }

    /// The users among `peers` whose direct chat with `user` got a message after the time
    /// beside them.
    pub async fn written_since(
        &self,
        user: UserId,
        peers: &[(UserId, DateTime<Utc>)],
    ) -> DomainResult<Vec<UserId>> {
        let mut tx = self.store.begin().await?;
        let mut written = Vec::new();
        for (peer, since) in peers {
            let chat = direct_chat(&mut tx, user, *peer).await?;
            if chat.is_some_and(|chat| chat.updated_at > *since) {
                written.push(*peer);
            }
        }
        tx.rollback().await?;
        Ok(written)
    }
}

/// The owner of `session` and the chat of the two, when it is a session and they may talk.
async fn owner_to_tell<T: Tx>(
    tx: &mut T,
    session: UserId,
) -> DomainResult<Option<(UserId, ConversationId)>> {
    if !is_session(tx, session).await? {
        return Ok(None);
    }
    let Some(owner) = tx.agent_owner(session).await? else {
        return Ok(None);
    };
    if !may_talk(tx, session, owner).await? {
        return Ok(None);
    }
    let chat = direct_chat(tx, owner, session).await?;
    Ok(chat.map(|chat| (owner, chat.id)))
}

async fn direct_chat<T: Tx>(
    tx: &mut T,
    one: UserId,
    other: UserId,
) -> DomainResult<Option<Conversation>> {
    match tx.find_direct(direct_key(one, other)).await? {
        Some(id) => tx.get_conversation(id).await,
        None => Ok(None),
    }
}
