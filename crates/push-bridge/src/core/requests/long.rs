//! The text of a long approval on its way to the chat. Its card comes when the server has every
//! part. When one is refused, or too late, a card comes that cannot be approved.

use std::collections::HashSet;
use std::time::Duration;

use push_sdk::ClientMsgId;
use tokio::time::Instant;

use super::OpenRequest;
use crate::backend::Answer;
use crate::cards::{Above, CardPlan, REFUSE};
use crate::core::Core;
use crate::messenger::Messenger;
use crate::voice::confirm::{self, VoiceAnswer};

/// How long the parts may take, for example without a connection.
const MAY_TAKE: Duration = Duration::from_secs(60);
/// How long they wait until the server takes as many messages.
const MAY_WAIT: Duration = Duration::from_secs(3 * 60);

pub(super) struct Parts {
    /// Those that wait for room.
    unsent: Vec<String>,
    /// Those that the server does not have yet.
    left: HashSet<ClientMsgId>,
    until: Instant,
    whole: CardPlan,
    /// For when not all of them get there. `None`: `whole` cannot be approved anyway.
    instead: Option<Box<CardPlan>>,
}

/// Said when words would allow what was not said.
const READ_IT: &str =
    "I said only the beginning. Read it in the chat and answer there, or say refuse.";

impl OpenRequest {
    /// What the spoken `text` answers.
    pub(in crate::core) fn heard(&self, text: &str) -> VoiceAnswer {
        let heard = confirm::match_answer(&self.kind, text);
        let refuses =
            |answer: &Answer| matches!(answer, Answer::Question(label) if label == REFUSE);
        match heard {
            VoiceAnswer::Answer { answer, .. } if self.needs_eyes && !refuses(&answer) => {
                VoiceAnswer::Again(READ_IT)
            }
            heard => heard,
        }
    }
}

impl Parts {
    /// What goes above the card of `whole`, when there is something.
    pub(super) fn of(whole: &mut CardPlan) -> Option<Self> {
        let Above { parts, instead } = std::mem::take(&mut whole.above);
        let waiting = CardPlan {
            above: Above::default(),
            card: None,
            follow_ups: Vec::new(),
            offered: Vec::new(),
            max_values: 0,
            kind: whole.kind.clone(),
            waiting_label: whole.waiting_label,
            title: whole.title.clone(),
            spoken: "A long text is on its way to the chat.".to_owned(),
            needs_eyes: false,
        };
        (!parts.is_empty()).then(|| Self {
            unsent: parts,
            left: HashSet::new(),
            until: Instant::now() + MAY_WAIT,
            whole: std::mem::replace(whole, waiting),
            instead,
        })
    }

    fn is_unsent(&self) -> bool {
        !self.unsent.is_empty()
    }

    fn is_on_its_way(&self) -> bool {
        !self.left.is_empty()
    }

    fn is_late(&self) -> bool {
        self.until <= Instant::now()
    }
}

impl<M: Messenger> Core<M> {
    /// Sends the long text that waits longest, when the server takes it. The next one waits until the
    /// card of this one is there, so that they do not mix.
    pub(super) async fn send_parts(&mut self) {
        while self.position_of_parts(Parts::is_on_its_way).is_none() {
            let Some(at) = self.position_of_parts(Parts::is_unsent) else {
                return;
            };
            let Some(parts) = self.open[at].parts.as_mut() else {
                return;
            };
            if !self.messenger.outgoing().has_room(parts.unsent.len()) {
                return;
            }
            let bodies = std::mem::take(&mut parts.unsent);
            parts.until = Instant::now() + MAY_TAKE;
            let sent: Vec<_> = bodies.iter().map(|body| self.send_rich(body)).collect();
            if sent.contains(&None) {
                self.show_after_parts(at, false).await;
            } else if let Some(parts) = self.open[at].parts.as_mut() {
                parts.left = sent.into_iter().flatten().collect();
            }
        }
    }

    fn position_of_parts(&self, is_it: fn(&Parts) -> bool) -> Option<usize> {
        let mut open = self.open.iter();
        open.position(|request| request.parts.as_ref().is_some_and(is_it))
    }

    /// The server has the message `id`, or refused it. Whether it was a part of a long approval.
    pub(in crate::core) async fn part_is_out(&mut self, id: ClientMsgId, is_stored: bool) -> bool {
        let mut parts = self.open.iter_mut().map(|request| request.parts.as_mut());
        let has_it = |parts: Option<&mut Parts>| parts.is_some_and(|parts| parts.left.remove(&id));
        let Some(at) = parts.position(has_it) else {
            return false;
        };
        let parts = self.open[at].parts.as_ref();
        if !is_stored || parts.is_some_and(|parts| parts.left.is_empty()) {
            self.show_after_parts(at, is_stored).await;
            self.send_parts().await;
        }
        true
    }

    /// Nobody waits for parts that do not get through.
    pub(super) async fn give_late_parts_up(&mut self) {
        while let Some(at) = self.position_of_parts(Parts::is_late) {
            self.show_after_parts(at, false).await;
        }
        self.send_parts().await;
    }

    async fn show_after_parts(&mut self, at: usize, is_whole: bool) {
        let mut request = self.open.remove(at);
        let Some(parts) = request.parts.take() else {
            return;
        };
        tracing::info!(event = "long_request_sent", is_whole);
        let instead = parts.instead.filter(|_| !is_whole);
        let plan = instead.map_or(parts.whole, |instead| *instead);
        self.show_card(request, plan, false).await;
    }
}
