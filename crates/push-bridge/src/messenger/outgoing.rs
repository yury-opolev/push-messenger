//! What the agent's account puts into its chats: which message is the newest in each, and how many
//! writes the server takes from it.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use push_sdk::{ClientMsgId, ConversationId, SdkError};
use tokio::time::Instant;

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);
/// The server takes 120 writes of an account in a minute and 3,000 in an hour. Above these the
/// changes that are not needed stay out, so there is room for what must be sent.
const BUSY_MINUTE: usize = 80;
const BUSY_HOUR: usize = 2_500;

/// Where a message of the agent stands in its chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// Nothing stands below it.
    Newest,
    /// Another message came, and the server did not say yet which one is the newer.
    Unknown,
    Passed,
}

/// The last message that the agent sent to a chat, and what came there.
#[derive(Default)]
struct End {
    own: Option<ClientMsgId>,
    own_seq: Option<i64>,
    is_passed: bool,
    /// The newest message of somebody else.
    other_seq: Option<i64>,
    /// It came while the server had not placed the own one.
    is_open: bool,
}

impl End {
    fn place(&self, id: ClientMsgId) -> Place {
        if self.own != Some(id) || self.is_passed {
            Place::Passed
        } else if self.is_open {
            Place::Unknown
        } else {
            Place::Newest
        }
    }

    fn compare(&mut self) {
        if let (Some(own), Some(other)) = (self.own_seq, self.other_seq) {
            self.is_open = false;
            self.is_passed |= other > own;
        }
    }
}

/// The one place that knows whether a message is still the newest one of its chat. Each way into a
/// chat tells it.
#[derive(Default)]
pub struct Outgoing {
    ends: Mutex<HashMap<ConversationId, End>>,
    writes: Mutex<VecDeque<Instant>>,
}

impl Outgoing {
    /// Sends a message, which is the newest one of `conversation` then.
    pub fn send(
        &self,
        conversation: ConversationId,
        send: impl FnOnce() -> Result<ClientMsgId, SdkError>,
    ) -> Result<ClientMsgId, SdkError> {
        self.wrote();
        let mut ends = lock(&self.ends);
        let sent = send();
        if let Ok(id) = &sent {
            let end = ends.entry(conversation).or_default();
            *end = End {
                own: Some(*id),
                other_seq: end.other_seq,
                ..End::default()
            };
        }
        sent
    }

    /// Sends a message with images or files. It takes its place in the chat some time while `send`
    /// runs, so nothing above it changes from the start to the end.
    pub async fn attached(
        &self,
        conversation: ConversationId,
        send: impl Future<Output = Result<ClientMsgId, SdkError>>,
    ) -> Result<ClientMsgId, SdkError> {
        self.wrote();
        self.is_passed(conversation);
        let sent = send.await;
        self.is_passed(conversation);
        sent
    }

    /// A message that never changes is on its way, below all that is there.
    fn is_passed(&self, conversation: ConversationId) {
        let mut ends = lock(&self.ends);
        ends.entry(conversation).or_default().is_passed = true;
    }

    /// A message of somebody else stands at `seq`.
    pub fn came(&self, conversation: ConversationId, seq: Option<i64>) {
        let mut ends = lock(&self.ends);
        let end = ends.entry(conversation).or_default();
        let Some(seq) = seq else {
            end.is_passed = true;
            return;
        };
        end.other_seq = end.other_seq.max(Some(seq));
        end.is_open = true;
        end.compare();
    }

    /// The server placed the message `id` at `seq`. At the write limit it can stand below what came
    /// after it was sent.
    pub fn is_stored(&self, conversation: ConversationId, id: ClientMsgId, seq: Option<i64>) {
        let mut ends = lock(&self.ends);
        let end = ends.entry(conversation).or_default();
        if end.own == Some(id) {
            end.own_seq = seq;
            end.compare();
        }
    }

    pub fn place(&self, conversation: ConversationId, id: ClientMsgId) -> Place {
        let ends = lock(&self.ends);
        ends.get(&conversation)
            .map_or(Place::Passed, |end| end.place(id))
    }

    /// Runs `edit` when `id` is the newest message of `conversation`, and no other can be sent
    /// meanwhile. `None`: it is not.
    pub fn edit_newest<T>(
        &self,
        conversation: ConversationId,
        id: ClientMsgId,
        edit: impl FnOnce() -> T,
    ) -> Option<T> {
        let ends = lock(&self.ends);
        let place = ends.get(&conversation)?.place(id);
        (place == Place::Newest).then(edit)
    }

    /// One more write for the server to count.
    pub fn wrote(&self) {
        let mut writes = lock(&self.writes);
        writes.push_back(Instant::now());
        while writes.front().is_some_and(|at| at.elapsed() >= HOUR) {
            writes.pop_front();
        }
    }

    pub fn is_near_limit(&self) -> bool {
        !self.has_room(1)
    }

    /// Whether `count` more writes leave the room that others need.
    pub fn has_room(&self, count: usize) -> bool {
        let writes = lock(&self.writes);
        let in_minute = writes.iter().rev();
        let in_minute = in_minute.take_while(|at| at.elapsed() < MINUTE).count();
        let in_hour = writes.iter().filter(|at| at.elapsed() < HOUR).count();
        in_minute + count <= BUSY_MINUTE && in_hour + count <= BUSY_HOUR
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn only_the_newest_message_of_a_chat_can_be_edited() {
        let outgoing = Outgoing::default();
        let (chat, other) = (ConversationId::new(), ConversationId::new());
        let first = ClientMsgId::new();
        outgoing.send(chat, || Ok(first)).unwrap();
        outgoing.send(other, || Ok(ClientMsgId::new())).unwrap();
        assert_eq!(outgoing.edit_newest(chat, first, || 1), Some(1));
        let refused = outgoing.send(chat, || Err(SdkError::NotSignedIn));
        assert!(refused.is_err() && outgoing.place(chat, first) == Place::Newest);
        outgoing.is_stored(chat, first, Some(5));
        outgoing.came(chat, Some(3));
        assert_eq!(outgoing.place(chat, first), Place::Newest, "an old one");
        outgoing.came(chat, Some(6));
        assert_eq!(outgoing.edit_newest(chat, first, || 1), None);
        outgoing.send(chat, || Ok(ClientMsgId::new())).unwrap();
        assert_eq!(outgoing.place(chat, first), Place::Passed);
    }

    #[tokio::test(start_paused = true)]
    async fn the_server_says_which_of_two_messages_is_the_newer() {
        let outgoing = Outgoing::default();
        for (seq, place) in [(8, Place::Newest), (6, Place::Passed)] {
            let (chat, id) = (ConversationId::new(), ClientMsgId::new());
            outgoing.send(chat, || Ok(id)).unwrap();
            outgoing.came(chat, Some(7));
            assert_eq!(outgoing.place(chat, id), Place::Unknown);
            outgoing.is_stored(chat, id, Some(seq));
            assert_eq!(outgoing.place(chat, id), place);
        }
        let (chat, id) = (ConversationId::new(), ClientMsgId::new());
        outgoing.send(chat, || Ok(id)).unwrap();
        let image = outgoing.attached(chat, async { Ok(ClientMsgId::new()) });
        image.await.unwrap();
        outgoing.is_stored(chat, id, Some(9));
        assert_eq!(outgoing.place(chat, id), Place::Passed);
        outgoing.came(chat, None);
        assert_eq!(outgoing.place(chat, id), Place::Passed);
    }

    #[tokio::test(start_paused = true)]
    async fn many_writes_in_a_minute_or_an_hour_are_near_the_limit() {
        let outgoing = Outgoing::default();
        for _ in 0..BUSY_MINUTE {
            assert!(!outgoing.is_near_limit());
            outgoing.wrote();
        }
        assert!(outgoing.is_near_limit());
        tokio::time::sleep(MINUTE).await;
        assert!(!outgoing.is_near_limit());
        for _ in BUSY_MINUTE..BUSY_HOUR {
            outgoing.wrote();
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        tokio::time::sleep(MINUTE).await;
        assert!(outgoing.is_near_limit());
        tokio::time::sleep(HOUR).await;
        assert!(!outgoing.is_near_limit());
    }
}
