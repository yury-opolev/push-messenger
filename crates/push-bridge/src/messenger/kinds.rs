//! What kind of conversation a text is in. A delivery comes before the listing that names
//! the conversation's kind, so a stored conversation may be of an unknown kind: that is
//! never a "no".

use push_sdk::{Client, Conversation, ConversationId, ConversationKind, SdkError, UserId};
use tokio::sync::Mutex;
use tokio::time::Instant;

/// When the last listing was answered, and how. Whoever asked before that shares it.
#[derive(Default)]
pub(super) struct Listing(Mutex<Option<(Instant, Result<(), SdkError>)>>);

impl Listing {
    /// Runs `list`, unless a listing was answered since the call: one listing serves all
    /// chats that wait, also when it failed.
    async fn refresh(
        &self,
        list: impl Future<Output = Result<(), SdkError>>,
    ) -> Result<(), SdkError> {
        let asked = Instant::now();
        let mut last = self.0.lock().await;
        if let Some((at, answer)) = last.as_ref()
            && *at >= asked
        {
            return answer.clone();
        }
        let answer = list.await;
        *last = Some((Instant::now(), answer.clone()));
        answer
    }

    /// [`super::Messenger::is_direct`]: what is stored when that says it, else what the
    /// server lists.
    pub(super) async fn is_direct(
        &self,
        client: &Client,
        conversation: ConversationId,
        peer: UserId,
    ) -> Result<Option<bool>, SdkError> {
        if let Some(direct) = direct_with(client.conversation(conversation)?, peer) {
            return Ok(Some(direct));
        }
        let list = async { client.list_conversations().await.map(drop) };
        self.refresh(list).await?;
        Ok(direct_with(client.conversation(conversation)?, peer))
    }
}

/// Whether `known` is the direct conversation with `peer`; `None` while its kind (or the
/// other member) is not known.
fn direct_with(known: Option<Conversation>, peer: UserId) -> Option<bool> {
    let known = known?;
    match known.kind {
        ConversationKind::Direct => known.peer.map(|member| member == peer),
        ConversationKind::Group => Some(false),
        ConversationKind::Unknown => None,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::Duration;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn who_asks_at_the_same_time_shares_an_answer_and_a_failure() {
        for answer in [Ok(()), Err(SdkError::Timeout)] {
            let listing = Listing::default();
            let asked = Cell::new(0);
            let ask = || {
                listing.refresh(async {
                    asked.set(asked.get() + 1);
                    tokio::time::sleep(Duration::from_secs(15)).await;
                    answer.clone()
                })
            };
            let answers = tokio::join!(ask(), ask(), ask());
            assert_eq!(answers, (answer.clone(), answer.clone(), answer.clone()));
            assert_eq!(asked.get(), 1);
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(ask().await, answer);
            assert_eq!(asked.get(), 2, "a later question is asked again");
        }
    }
}
