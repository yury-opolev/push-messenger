//! The agent's questions, as cards or as text.

use serde_json::{Map, json};

use super::long::LongText;
use super::{
    Above, Asked, CardKind, CardPlan, MAX_OPTIONS, NUMBER_WORDS, OPTION_LABEL, QUESTION, Reach,
    SPOKEN_QUESTION, TITLE, non_empty, option_id,
};
use crate::mask::cap;
use crate::render::hidden::{Approved, LONGEST, approved_line, approved_text};
use crate::render::{pages, reply_body, rich_body, shown_line};

/// Coda's option for the request of another session. It allows nothing, so a cut text takes none
/// of its meaning.
pub(crate) const REFUSE: &str = "Refuse";
/// Characters of a question that stand on the card although its options are above it.
const SHORT: usize = 500;

/// `agent.question@1` (single choice) or `agent.choose@1` (multi-select) with option ids
/// `o1`..`o10`; with more than 10 options (or none), a text-only `agent.reply@1` instead.
/// A question that is cut says so.
pub fn question_card(
    question: &str,
    options: &[String],
    multi: bool,
    free_text: bool,
    is_cut: bool,
) -> CardPlan {
    Question::new(question, options, multi, free_text).with_a_note(is_cut)
}

/// The same for the owner. What is too long for the card stands above it.
pub fn owner_question(
    question: &str,
    options: &[String],
    multi: bool,
    free_text: bool,
    reach: Reach,
) -> CardPlan {
    let question = Question::new(question, options, multi, free_text);
    let whole = question.whole();
    let is_clear = whole.places == 0 && whole.length <= LONGEST && !whole.is_empty();
    if question.fits() && is_clear && !reach.is_cut {
        return question.card_or_text();
    }
    let is_short = !reach.is_cut && question.text.text.chars().count() <= SHORT;
    LongText {
        name: "Question",
        asks: if is_short { &question.text.text } else { "" },
        text: &whole,
        asked: Asked::Question,
        refusal: options.iter().find(|option| *option == REFUSE),
    }
    .plan(reach, |says, _| {
        if question.has_card() {
            question.card(says)
        } else {
            question.in_text(&format!("{says} {}", question.how()))
        }
    })
}

struct Question<'a> {
    raw: &'a str,
    /// As it is shown.
    text: Approved,
    options: &'a [String],
    multi: bool,
    free_text: bool,
}

impl<'a> Question<'a> {
    fn new(raw: &'a str, options: &'a [String], multi: bool, free_text: bool) -> Self {
        Self {
            raw,
            text: approved_text(raw),
            options,
            multi,
            free_text,
        }
    }

    fn has_card(&self) -> bool {
        (1..=MAX_OPTIONS).contains(&self.options.len())
    }

    fn card_or_text(&self) -> CardPlan {
        self.with_a_note(false)
    }

    /// On one card or in replies, for somebody who gets no parts above it. `is_cut`: the program sent
    /// only a part.
    fn with_a_note(&self, is_cut: bool) -> CardPlan {
        let length = self.text.text.chars().count();
        let note = if is_cut {
            "\n\n(This is only a part of the question.)".to_owned()
        } else if self.has_card() && length > QUESTION {
            format!("\n\n(The question is cut here. It has {length} characters.)")
        } else if self.has_card() && !self.has_short_options() {
            "\n\n(Some of the options are cut.)".to_owned()
        } else {
            String::new()
        };
        if self.has_card() {
            let room = QUESTION - note.chars().count();
            self.card(&format!("{}{note}", cap(&self.text.text, room)))
        } else {
            self.in_text(&format!("{}{note}\n{}", self.whole().text, self.how()))
        }
    }

    fn has_short_options(&self) -> bool {
        let is_short = |label: &String| approved_line(label).text.chars().count() <= OPTION_LABEL;
        self.options.iter().all(is_short)
    }

    fn fits(&self) -> bool {
        if self.has_card() {
            self.text.text.chars().count() <= QUESTION
                && self.text.lines.is_none()
                && self.has_short_options()
        } else {
            self.card_or_text().follow_ups.len() == 1
        }
    }

    /// The question and its numbered options.
    fn whole(&self) -> Approved {
        if self.text.is_empty() {
            return self.text.clone();
        }
        let mut whole = Approved {
            text: self.text.text.clone(),
            ..self.text
        };
        if !self.options.is_empty() {
            whole.text.push_str("\n\n");
        }
        for (i, label) in self.options.iter().enumerate() {
            let label = approved_line(label);
            let line = format!("{}. {}\n", i + 1, label.text);
            whole.text.push_str(&line);
            whole.length += label.length;
            whole.places += label.places;
        }
        whole
    }

    /// How a text answers it.
    fn how(&self) -> String {
        let how = match (self.options.is_empty(), self.multi) {
            (true, _) => "Reply with your answer.",
            (false, false) => "Reply with the option's number or label.",
            (false, true) => "Reply with the options' numbers or labels, separated by commas.",
        };
        let more = if self.free_text && !self.options.is_empty() {
            " Or type your own answer."
        } else {
            ""
        };
        format!("{how}{more}")
    }

    /// `text` and the options as buttons.
    fn card(&self, text: &str) -> CardPlan {
        let text = non_empty(text.to_owned());
        let options = self.options.iter().enumerate();
        let items: Vec<_> = options
            .map(|(i, label)| {
                let label = non_empty(cap(&approved_line(label).text, OPTION_LABEL));
                json!({ "id": option_id(i), "label": label })
            })
            .collect();
        let mut params = Map::new();
        params.insert("question".into(), json!(text));
        params.insert("options".into(), json!(items));
        let tpl = if self.multi {
            "agent.choose@1"
        } else {
            "agent.question@1"
        };
        CardPlan {
            card: Some(rich_body(tpl, params, &text)),
            offered: (0..items.len()).map(option_id).collect(),
            max_values: if self.multi { items.len() } else { 1 },
            title: shown_line(self.raw, TITLE),
            ..self.plan(self.spoken_options())
        }
    }

    /// `text` in replies.
    fn in_text(&self, text: &str) -> CardPlan {
        let pages = pages(text);
        let replies = pages.iter();
        let replies = replies.map(|page| reply_body(Some("Question"), page, None, &[]));
        let options = if self.options.is_empty() {
            ""
        } else {
            " The options are in the chat."
        };
        let said = self.said();
        CardPlan {
            follow_ups: replies.collect(),
            ..self.plan(format!("{said}{options}"))
        }
    }

    fn plan(&self, spoken: String) -> CardPlan {
        CardPlan {
            above: Above::default(),
            card: None,
            follow_ups: Vec::new(),
            offered: Vec::new(),
            max_values: 0,
            kind: CardKind::Question {
                options: self.options.to_vec(),
                multi: self.multi,
                free_text: self.free_text,
            },
            waiting_label: "question",
            title: "Question".to_owned(),
            spoken,
            needs_eyes: self.is_cut_in_call() && self.options.iter().any(|option| option == REFUSE),
        }
    }

    /// A call says only the beginning of it.
    fn is_cut_in_call(&self) -> bool {
        shown_line(self.raw, usize::MAX).chars().count() > SPOKEN_QUESTION
    }

    /// The question as a call says it.
    fn said(&self) -> String {
        let said = shown_line(self.raw, SPOKEN_QUESTION);
        if self.is_cut_in_call() {
            format!("{said} That is only the beginning. The full text is in the chat.")
        } else {
            said
        }
    }

    fn spoken_options(&self) -> String {
        let mut spoken = self.said();
        for (i, label) in self.options.iter().enumerate() {
            let label = shown_line(label, OPTION_LABEL);
            let label = label.trim().trim_end_matches('.');
            spoken.push_str(&format!(" Option {}: {label}.", NUMBER_WORDS[i]));
        }
        if self.free_text {
            spoken.push_str(" Or say your own answer.");
        }
        if self.multi {
            spoken.push_str(" You can pick several.");
        }
        spoken.trim().to_owned()
    }
}
