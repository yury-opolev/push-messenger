//! An approval whose text fits on no card. The text goes into the chat first, whole, and the card
//! comes below it. When it cannot be there whole, the card has no button that approves.

use serde_json::{Map, json};

use super::{Above, Asked, CardKind, CardPlan, LONG_TEXT, QUESTION, Reach, TITLE, option_id};
use crate::mask::cap;
use crate::render::hidden::{Approved, LONGEST};
use crate::render::parts::parts;
use crate::render::{reply_body, rich_body};

/// More messages than this for one request would fill the chat, and the limits of the server.
const MAX_PARTS: usize = 20;
/// Characters of what the card says about who asks.
const ASKS: usize = 500;

pub(super) struct LongText<'a> {
    /// What the parts are called.
    pub(super) name: &'a str,
    /// Who asks for what.
    pub(super) asks: &'a str,
    pub(super) text: &'a Approved,
    pub(super) asked: Asked,
    /// The option of a question that allows nothing.
    pub(super) refusal: Option<&'a String>,
}

impl LongText<'_> {
    /// `card` makes the card that can be approved, from what it says and the number in its title.
    pub(super) fn plan(self, reach: Reach, card: impl Fn(&str, &str) -> CardPlan) -> CardPlan {
        let pages = parts(&self.text.text);
        let length = grouped(self.text.length);
        let number = format!(" #{}", reach.number);
        let name = format!("{}{number}", self.name);
        if self.text.is_empty() {
            return self.locked(Vec::new(), "The program sent no details.", reach);
        }
        if pages.len() > MAX_PARTS || self.text.length > LONGEST {
            let above = vec![part(&format!("{name}: the beginning"), &pages[0])];
            let why = format!(
                "The text has {length} characters, which is too long for the chat. Only the beginning is above."
            );
            return self.locked(above, &why, reach);
        }
        let count = pages.len();
        let title = |at: usize| match count {
            1 => name.clone(),
            _ => format!("{name} ({}/{count})", at + 1),
        };
        let parts = pages.iter().enumerate();
        let parts = parts.map(|(at, page)| part(&title(at), page)).collect();
        if reach.is_cut {
            let why = format!(
                "The program sent only the first {length} characters of the text. They are above, and the rest is missing."
            );
            return self.locked(parts, &why, reach);
        }
        if self.text.places > 0 {
            let why = format!(
                "The text has {length} characters. A part is hidden, because it may be a secret."
            );
            return self.locked(parts, &why, reach);
        }
        let why = format!(
            "The text has {length} characters, and not all of it reached the chat in time."
        );
        let messages = if count == 1 { "message" } else { "messages" };
        let lines = match self.text.lines {
            None => String::new(),
            Some(1) => " in 1 line".to_owned(),
            Some(lines) => format!(" in {lines} lines"),
        };
        let says = format!(
            "{}The text has {length} characters{lines}. All of it is in the {count} {messages} above with{number} in the title. {}",
            self.asks(),
            only_these(&number)
        );
        let whole = card(&says, &number);
        CardPlan {
            above: Above {
                parts,
                instead: Some(Box::new(self.locked(Vec::new(), &why, reach))),
            },
            spoken: format!("The full text is in the chat. {}", whole.spoken),
            ..whole
        }
    }

    fn places(&self) -> String {
        match self.text.places {
            0 => String::new(),
            places => format!(" Hidden places: {places}."),
        }
    }

    fn asks(&self) -> String {
        if self.asks.is_empty() {
            String::new()
        } else {
            format!("{}\n\n", cap(self.asks, LONG_TEXT / 2))
        }
    }

    /// What the person can do.
    fn way(&self, reach: Reach) -> &'static str {
        match (self.asked, reach.is_at_computer) {
            (Asked::Question, true) => "Read and answer it at the computer.",
            (Asked::Question, false) => "Choose \"Not now\", and ask for a shorter one.",
            (_, true) => "Read and approve it at the computer, or reject it here.",
            (_, false) if self.text.places > 0 => "Reject it, and ask for it without the secret.",
            (_, false) if self.text.is_empty() => "Reject it, and ask what it does.",
            (_, false) => "Reject it, and ask for smaller steps.",
        }
    }

    /// The card that can only be rejected.
    fn locked(&self, above: Vec<String>, why: &str, reach: Reach) -> CardPlan {
        let (mut what, waiting_label, mut button) = match self.asked {
            Asked::Permission => ("This cannot be approved", "approval needed", "Reject"),
            Asked::Plan => ("The plan cannot be approved", "plan approval", "Reject"),
            Asked::Question => ("This question cannot be answered", "question", "Not now"),
        };
        let mut way = self.way(reach);
        let mut kind = CardKind::Locked(self.asked);
        if let Some(refusal) = self.refusal {
            (what, button) = ("This cannot be allowed", refusal);
            way = "Read and allow it at the computer, or refuse it here.";
            kind = CardKind::Question {
                options: vec![refusal.clone()],
                multi: false,
                free_text: false,
            };
        }
        let asks = cap(&self.asks().replace("\n\n", " "), ASKS);
        let number = format!(" #{}", reach.number);
        let these = if self.text.is_empty() {
            String::new()
        } else {
            format!("{} {}", self.places(), only_these(&number))
        };
        let question = format!("{asks}{why}{these}\n\n{what} here. {way}");
        let question = cap(&question, QUESTION);
        let title = cap(&format!("{}{number}: not here", self.name), TITLE);
        let mut params = Map::new();
        params.insert("question".into(), json!(question));
        let reject = json!([{ "id": option_id(0), "label": button }]);
        params.insert("options".into(), reject);
        CardPlan {
            above: Above {
                parts: above,
                instead: None,
            },
            card: Some(rich_body("agent.question@1", params, &question)),
            follow_ups: Vec::new(),
            offered: vec![option_id(0)],
            max_values: 1,
            kind,
            waiting_label,
            title,
            spoken: format!("{}: the full text is not in the chat. {way}", self.name),
            needs_eyes: false,
        }
    }
}

fn only_these(number: &str) -> String {
    format!("No message without{number} belongs to it.")
}

fn part(title: &str, text: &str) -> String {
    reply_body(Some(title), text, None, &[])
}

/// `12,345`.
fn grouped(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}
