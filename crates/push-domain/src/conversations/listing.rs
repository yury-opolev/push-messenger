//! The list of a user's conversations.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};

use crate::clock::Clock;
use crate::error::DomainResult;
use crate::ids::{ConversationId, UserId};
use crate::model::{
    ContactState, ConversationFlags, ConversationKind, ConversationOverview, ConversationSummary,
    Receipts,
};
use crate::notify::Notifier;
use crate::read::visible_group_positions;
use crate::service::Messaging;
use crate::store::{Store, Tx};
use crate::validation::MAX_UNREAD;

/// Which conversations a listing has besides the ones that everybody sees in their own.
#[derive(Debug, Clone, Copy)]
struct Extra {
    /// The hidden ones.
    hidden: bool,
    /// The direct ones with somebody the user blocked.
    blocked: bool,
}

/// What the store keeps beside a user's conversations: their flags, and whom the user blocked.
struct Marks {
    flags: HashMap<ConversationId, ConversationFlags>,
    blocked: HashSet<UserId>,
}

impl Marks {
    async fn read<T: Tx>(tx: &mut T, user: UserId) -> DomainResult<Self> {
        let flags = tx.conversation_flags(user).await?.into_iter();
        let contacts = tx.contacts_of(user).await?.into_iter();
        Ok(Self {
            flags: flags.map(|flags| (flags.conversation_id, flags)).collect(),
            blocked: contacts
                .filter(|(_, state)| *state == ContactState::Blocked)
                .map(|(peer, _)| peer)
                .collect(),
        })
    }

    fn is_hidden(&self, id: ConversationId) -> bool {
        self.flags.get(&id).is_some_and(|flags| flags.hidden)
    }

    fn is_blocked(&self, overview: &ConversationOverview) -> bool {
        let peer = overview.peer.as_ref();
        peer.is_some_and(|(peer, _)| self.blocked.contains(&peer.user_id))
    }

    fn changed_since(&self, id: ConversationId, since: DateTime<Utc>) -> bool {
        let flags = self.flags.get(&id);
        flags.is_some_and(|flags| flags.changed_at > since)
    }

    fn any_changed_since(&self, since: DateTime<Utc>) -> bool {
        self.flags.values().any(|flags| flags.changed_at > since)
    }
}

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// Every conversation `user` is or was a member of, with positions and unread counts,
    /// sorted by id. With `changed_since`, only those whose `updated_at` is later.
    ///
    /// `changed_since` reflects content changes only: a conversation created or an entry
    /// appended. Receipt positions (`receipts`) do not move
    /// `updated_at`, so the busy conversation row is not written on every ack and read. A
    /// reconnecting client refreshes its ticks with one listing without `changed_since`.
    ///
    /// Clients should pass as `changed_since` the time of their previous listing minus a
    /// safety window (a few seconds plus allowed clock drift): `updated_at` is stamped when
    /// a change starts, before it commits, so a change can commit after a listing that ran
    /// later than its stamp.
    ///
    /// A direct conversation with someone `user` has blocked is left out: blocking hides it
    /// from the blocker (spec §5.5). The blocked user still sees it.
    ///
    /// A group `user` has left is listed as they last saw it: up to the entry at which they
    /// left, with its time as `updated_at`, with the title of that time, and without members or
    /// admins. It has no title when a version before 0.1.19 recorded the leave. Its group-wide
    /// positions are current, capped at where they left. Once no current members remain, the
    /// group-wide positions are reported as 0.
    ///
    /// A direct conversation `user` hid is left out; see
    /// [`Self::list_conversations_with`] to list it too.
    pub async fn list_conversations(
        &self,
        user: UserId,
        changed_since: Option<DateTime<Utc>>,
    ) -> DomainResult<Vec<ConversationSummary>> {
        self.list_conversations_with(user, changed_since, false)
            .await
    }

    /// [`Self::list_conversations`], also listing the direct conversations `user` hid when
    /// `include_hidden` is set. Every summary carries `hidden` and `peer_deleted`.
    ///
    /// A flag change (a hide or unhide, a new message un-hiding it, the peer's deletion)
    /// counts as a change for `changed_since`, though it does not move `updated_at`.
    pub async fn list_conversations_with(
        &self,
        user: UserId,
        changed_since: Option<DateTime<Utc>>,
        include_hidden: bool,
    ) -> DomainResult<Vec<ConversationSummary>> {
        let extra = Extra {
            hidden: include_hidden,
            blocked: false,
        };
        self.listing(user, changed_since, extra).await
    }

    /// Every conversation `user` is or was a member of, also the hidden ones and those with
    /// somebody `user` blocked, as [`Self::list_conversations`] shows them.
    pub(crate) async fn every_conversation(
        &self,
        user: UserId,
    ) -> DomainResult<Vec<ConversationSummary>> {
        let all = Extra {
            hidden: true,
            blocked: true,
        };
        self.listing(user, None, all).await
    }

    async fn listing(
        &self,
        user: UserId,
        changed_since: Option<DateTime<Utc>>,
        extra: Extra,
    ) -> DomainResult<Vec<ConversationSummary>> {
        let mut tx = self.store.begin().await?;
        let marks = Marks::read(&mut tx, user).await?;
        // The store filters by content changes only; when a flag changed since, every
        // overview is read and filtered here (rare: flags change seldom).
        let store_since = changed_since.filter(|since| !marks.any_changed_since(*since));
        let mut overviews = tx
            .conversation_overviews(user, store_since, MAX_UNREAD)
            .await?;
        tx.rollback().await?;
        overviews.sort_by_key(|overview| overview.conversation.id);

        let is_listed = |overview: &ConversationOverview| {
            let id = overview.conversation.id;
            (extra.blocked || !marks.is_blocked(overview))
                && (extra.hidden || !marks.is_hidden(id))
                && changed_since.is_none_or(|since| {
                    updated_at(overview) > since || marks.changed_since(id, since)
                })
        };
        Ok(overviews
            .into_iter()
            .filter(is_listed)
            .map(|overview| summary(overview, &marks))
            .collect())
    }
}

/// When what the user sees of it last changed. A former member sees the conversation as it was
/// when they left.
fn updated_at(overview: &ConversationOverview) -> DateTime<Utc> {
    let conversation = &overview.conversation;
    if overview.member.is_current() {
        conversation.updated_at
    } else {
        overview.left_at.unwrap_or(conversation.created_at)
    }
}

fn summary(overview: ConversationOverview, marks: &Marks) -> ConversationSummary {
    let updated_at = updated_at(&overview);
    let receipts = receipts(&overview);
    let ConversationOverview {
        mut conversation,
        member,
        mut members,
        mut admins,
        unread,
        ..
    } = overview;
    if !member.is_current() {
        conversation.title = member.left_title.clone();
        members.clear();
        admins.clear();
    }
    let flags = marks.flags.get(&conversation.id);
    ConversationSummary {
        conversation_id: conversation.id,
        kind: conversation.kind,
        title: conversation.title,
        last_seq: member.visible_upper(conversation.last_seq),
        read_seq: member.read_seq,
        unread,
        receipts,
        updated_at,
        members,
        admins,
        hidden: flags.is_some_and(|flags| flags.hidden),
        peer_deleted: flags.is_some_and(|flags| flags.peer_deleted),
        started_by_agent: conversation.started_by_agent,
    }
}

fn receipts(overview: &ConversationOverview) -> Receipts {
    if overview.conversation.kind == ConversationKind::Group {
        let group =
            visible_group_positions(overview.group, &overview.conversation, &overview.member);
        return Receipts::Group {
            all_delivered_seq: group.delivered,
            all_read_seq: group.read,
        };
    }
    let peer = overview.peer.as_ref();
    let (peer_delivered_seq, peer_read_seq) = peer.map_or((0, 0), |(peer, delivered_seq)| {
        (peer.read_seq.max(*delivered_seq), peer.read_seq)
    });
    Receipts::Direct {
        peer_delivered_seq,
        peer_read_seq,
    }
}
