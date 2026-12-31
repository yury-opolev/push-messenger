//! Asks the server, in the background, what must be known about the texts of a chat.

use std::sync::Arc;

use push_sdk::{ContactState, SdkError, UserId};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::{ContactDone, Key};
use crate::core::contacts::CONTACT_FRESH;
use crate::core::own_agents::session_texts::fresh_for;
use crate::core::{Internal, RETRY_LONGEST, retry_delay};
use crate::messenger::{Messenger, Peer};

/// What is known about the sender and the chat of a text; `None`: not yet.
pub(in crate::core) struct Facts {
    /// The relationship, and when the server was asked for it.
    pub(super) state: Option<(ContactState, Instant)>,
    /// Whether the chat is the sender's direct chat.
    pub(super) direct: Option<bool>,
    pub(super) peer: Option<Profile>,
}

/// A sender's profile (`None`: hidden), and when the server was asked for it.
pub(in crate::core) type Profile = (Option<Peer>, Instant);

/// How often a profile is read when the answers take too long.
const PROFILE_READS: usize = 3;

impl Facts {
    /// Whether the sender was an accepted contact a short while ago; `None`: ask.
    fn is_accepted(&self) -> Option<bool> {
        let (state, asked_at) = self.state?;
        (asked_at.elapsed() < CONTACT_FRESH).then_some(state == ContactState::Accepted)
    }
}

pub(super) struct Question {
    pub(super) key: Key,
    /// The inbound policy cannot be applied without the profile.
    pub(super) needs_profile: bool,
    /// The profile to use when it cannot be read and is not needed.
    pub(super) fallback: Option<Peer>,
    /// The owner of the sessions that may write here.
    pub(super) owner: Option<UserId>,
}

impl Question {
    /// Asks until everything is known, and gives up as soon as the bridge has ended.
    pub(super) fn ask<M: Messenger>(
        self,
        facts: Facts,
        messenger: Arc<M>,
        bridge: mpsc::UnboundedSender<Internal>,
    ) {
        tokio::spawn(async move {
            let facts = tokio::select! {
                () = bridge.closed() => return,
                facts = self.answered(facts, messenger.as_ref()) => facts,
            };
            let key = self.key;
            let _ = bridge.send(Internal::Contact(ContactDone::Asked { key, facts }));
        });
    }

    /// `None` once the server has answered without an answer for as long as a busy backend
    /// is retried. While it is away the question stays.
    async fn answered<M: Messenger>(&self, mut facts: Facts, messenger: &M) -> Option<Facts> {
        let (mut unsaid, mut missed) = (0, 0);
        loop {
            let pause = match self.look(&mut facts, messenger).await {
                Ok(true) => return Some(facts),
                Err(error) if is_away(&error) => {
                    missed += 1;
                    tracing::info!(event = "contact_text_waits", code = error.code(), missed);
                    retry_delay(missed).unwrap_or(RETRY_LONGEST)
                }
                unknown => {
                    unsaid += 1;
                    let code = unknown.as_ref().map_or_else(SdkError::code, |_| "unknown");
                    tracing::warn!(event = "contact_question_failed", code, unsaid);
                    retry_delay(unsaid)?
                }
            };
            tokio::time::sleep(pause).await;
        }
    }

    /// Asks for what is missing; whether everything is known now. The profile is read last,
    /// because it may change at any time, and the relationship is looked at again after it.
    async fn look<M: Messenger>(&self, facts: &mut Facts, messenger: &M) -> Result<bool, SdkError> {
        let (user, conversation) = self.key;
        if !self.is_contact(facts, messenger).await? {
            return Ok(true);
        }
        if facts.direct.is_none() {
            facts.direct = messenger.is_direct(conversation, user).await?;
        }
        match facts.direct {
            None => return Ok(false),
            Some(false) => return Ok(true),
            Some(true) => {}
        }
        self.read_profile(facts, messenger).await?;
        Ok(true)
    }

    /// Reads the profile until it says what is true now, a few times at most.
    async fn read_profile<M: Messenger>(
        &self,
        facts: &mut Facts,
        messenger: &M,
    ) -> Result<(), SdkError> {
        for _ in 0..PROFILE_READS {
            if !self.is_fresh(facts) {
                let asked_at = Instant::now();
                facts.peer = Some((self.profile(messenger).await?, asked_at));
            }
            self.is_contact(facts, messenger).await?;
            if self.is_fresh(facts) {
                return Ok(());
            }
        }
        // Each answer took too long to say what is true now. The text does not wait for ever, and
        // does not count as one of a session.
        if let Some((peer, asked_at)) = &mut facts.peer {
            *asked_at = Instant::now();
            if let Some(peer) = peer {
                peer.connected_since_ms = None;
            }
        }
        Ok(())
    }

    fn is_fresh(&self, facts: &Facts) -> bool {
        let known = facts.peer.as_ref();
        known.is_some_and(|(peer, asked_at)| {
            asked_at.elapsed() < fresh_for(peer.as_ref(), self.owner)
        })
    }

    async fn is_contact<M: Messenger>(
        &self,
        facts: &mut Facts,
        messenger: &M,
    ) -> Result<bool, SdkError> {
        if let Some(accepted) = facts.is_accepted() {
            return Ok(accepted);
        }
        let asked_at = Instant::now();
        let state = messenger.contact_state(self.key.0).await?;
        facts.state = Some((state, asked_at));
        Ok(state == ContactState::Accepted)
    }

    async fn profile<M: Messenger>(&self, messenger: &M) -> Result<Option<Peer>, SdkError> {
        let user = self.key.0;
        match messenger.peers(vec![user]).await {
            Ok(peers) => Ok(peers.into_iter().find(|peer| peer.user_id == user)),
            Err(error) if self.needs_profile && is_away(&error) => Err(error),
            Err(error) => {
                tracing::warn!(event = "profile_failed", code = error.code());
                Ok(self.fallback.clone())
            }
        }
    }
}

/// The server gave no answer, and may give one later. A question changes nothing there,
/// so one without an answer in time is asked again too.
pub(in crate::core) fn is_away(error: &SdkError) -> bool {
    error.is_retryable() || *error == SdkError::Timeout
}
