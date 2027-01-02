//! The agent's requests as cards, and the owner's answers back as backend answers.

use std::fmt;
use std::path::Path;
use std::time::Duration;

use serde_json::{Map, json};

use crate::backend::Answer;
use crate::mask::cap;
use crate::render::hidden::{Approved, LONGEST, approved_line, approved_text, shown_folder};
use crate::render::rich_body;

mod long;
mod questions;

pub(crate) use questions::REFUSE;
pub use questions::{owner_question, question_card};

/// How long a card waits for its answer.
pub const CARD_TIMEOUT: Duration = Duration::from_secs(600);

/// Characters of a card's title.
const TITLE: usize = 120;
/// Characters of approval details, previews and plans.
const LONG_TEXT: usize = 4_000;
/// Characters of a question.
const QUESTION: usize = 1_000;
/// Characters of an option label (push-domain's limit for options in a body).
const OPTION_LABEL: usize = 80;
/// Characters of a question said in a call.
const SPOKEN_QUESTION: usize = 500;
/// Options a card offers; more are shown as text.
const MAX_OPTIONS: usize = 10;
const APPROVE: &str = "approve";
const REJECT: &str = "reject";
const PLAN_TITLE: &str = "Approve the plan?";
const LOCKED_QUESTION: &str =
    "This cannot be answered here, because its full text is not in the chat.";
/// Why typed or spoken words do not approve a [`CardKind::Locked`].
pub(crate) const LOCKED: &str =
    "This cannot be approved here, because its full text is not in the chat.";
const PICK_ONE: &str = "Pick one of the options";
const TYPE_ANSWER: &str = "Type an answer";

/// What an open card asks.
#[derive(Clone, PartialEq, Eq)]
pub enum CardKind {
    Permission,
    /// `options` are the agent's labels, unmasked: answers carry them back.
    Question {
        options: Vec<String>,
        multi: bool,
        free_text: bool,
    },
    Plan,
    /// Turn off approvals (`/mode bypass`).
    Bypass,
    /// A request whose text is not whole in the chat: it can only be rejected.
    Locked(Asked),
}

/// What a [`CardKind::Locked`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    Permission,
    Plan,
    Question,
}

impl fmt::Debug for CardKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Permission => formatter.write_str("Permission"),
            Self::Question {
                options,
                multi,
                free_text,
            } => formatter
                .debug_struct("Question")
                .field("options", &options.len())
                .field("multi", multi)
                .field("free_text", free_text)
                .finish(),
            Self::Plan => formatter.write_str("Plan"),
            Self::Bypass => formatter.write_str("Bypass"),
            Self::Locked(asked) => write!(formatter, "Locked({asked:?})"),
        }
    }
}

/// Where a request can be answered, and whether its text is whole.
#[derive(Debug, Clone, Copy, Default)]
pub struct Reach {
    /// A program at a computer asks too.
    pub is_at_computer: bool,
    /// The program sent a part of the text only.
    pub is_cut: bool,
    /// Stands on the parts of a long request and on its card. No program hears it, so none can write
    /// a message that passes for a part.
    pub number: u16,
}

/// What goes into the chat before a card: the full text of a long approval.
#[derive(Default)]
pub struct Above {
    /// `agent.reply@1` bodies.
    pub parts: Vec<String>,
    /// The card to post when not all of `parts` reached the server. Without one, nothing waits for
    /// them.
    pub instead: Option<Box<CardPlan>>,
}

/// A request ready to post.
pub struct CardPlan {
    pub above: Above,
    /// RICH body of the card, or `None` when the request is shown as text only (more than
    /// 10 options).
    pub card: Option<String>,
    /// `agent.reply@1` bodies to post after the card (the text-only question).
    pub follow_ups: Vec<String>,
    /// The values the card offers, for the CardBook.
    pub offered: Vec<String>,
    /// Most values one answer may hold.
    pub max_values: usize,
    pub kind: CardKind,
    /// The activity label while the card is open.
    pub waiting_label: &'static str,
    /// The card's title as shown.
    pub title: String,
    /// What the bridge says when the card opens during a call.
    pub spoken: String,
    /// Nobody can allow it by voice: a part of the request was not said.
    pub needs_eyes: bool,
}

/// `agent.approval@1` asking to use `tool` in `folder`, with the masked preview. One that is too
/// long for the card stands above it.
pub fn permission_card(
    backend: &str,
    tool: &str,
    preview: &str,
    folder: &Path,
    reach: Reach,
) -> CardPlan {
    let named = approved_line(tool);
    let tool = cap(&named.text, TITLE - "Allow  #0000?".len());
    let mut text = approved_text(preview);
    if tool != named.text {
        text.text = format!("{}\n\n{}", named.text, text.text);
    }
    text.places += named.places;
    let folder = shown_folder(&folder.display().to_string());
    let details = format!("{backend} wants to use {tool} in {folder}.");
    let card = |details: &str, preview: &str, number: &str| {
        approval(
            format!("Allow {tool}{number}?"),
            details,
            Some(preview),
            CardKind::Permission,
            format!("{backend} wants to use {tool}. Approve it in the chat, or say reject."),
        )
    };
    if fits(&text, reach) {
        let size = text.size().map(|size| format!("\n\nIt has {size}."));
        let note = match text.text.trim() {
            "{}" => "\n\nThe tool gets no input.".to_owned(),
            _ => size.unwrap_or_default(),
        };
        return card(&format!("{details}{note}"), &text.text, "");
    }
    long::LongText {
        name: &tool,
        asks: &details,
        text: &text,
        asked: Asked::Permission,
        refusal: None,
    }
    .plan(reach, |details, number| card(details, "", number))
}

fn fits(text: &Approved, reach: Reach) -> bool {
    !reach.is_cut
        && !text.is_empty()
        && text.places == 0
        && text.length <= LONGEST
        && text.text.chars().count() <= LONG_TEXT
}

/// `agent.approval@1` asking to turn approvals off until `/new`. `holds_contacts`: the
/// conversation "holds" or "may hold" texts from contacts.
pub fn bypass_card(
    backend: &str,
    holds_contacts: Option<&str>,
    lets_own_agents_in: bool,
) -> CardPlan {
    let exception = if lets_own_agents_in {
        ", except texts of your own agents"
    } else {
        ""
    };
    let contacts = holds_contacts.map(|holds| {
        format!(
            "\n\nThis conversation {holds} texts from contacts, and {backend} still reads \
             them. Send /new first to leave them out."
        )
    });
    let details = format!(
        "{backend} will run every tool without asking until /new. Until approvals are on \
         again, texts and calls from your contacts do not reach {backend}{exception}. Approve to switch \
         to bypassPermissions.{}\n\nA schedule runs with the approvals of that moment: while \
         they are off, it asks nobody. /schedule list shows the schedules.",
        contacts.unwrap_or_default()
    );
    approval(
        "Turn off approvals?".to_owned(),
        &details,
        None,
        CardKind::Bypass,
        format!(
            "Turn off approvals until you start a new session? {}Your contacts are held back \
             meanwhile. Schedules run without asking too. Approve or reject?",
            holds_contacts
                .map(|holds| format!("This conversation {holds} texts from contacts. "))
                .unwrap_or_default()
        ),
    )
}

fn approval(
    title: String,
    details: &str,
    preview: Option<&str>,
    kind: CardKind,
    spoken: String,
) -> CardPlan {
    let mut params = Map::new();
    params.insert("title".into(), json!(title));
    params.insert("details".into(), json!(cap(details, LONG_TEXT)));
    if let Some(preview) = preview.filter(|preview| !preview.trim().is_empty()) {
        params.insert("preview".into(), json!(preview));
    }
    CardPlan {
        above: Above::default(),
        card: Some(rich_body("agent.approval@1", params, &title)),
        follow_ups: Vec::new(),
        offered: vec![APPROVE.to_owned(), REJECT.to_owned()],
        max_values: 1,
        kind,
        waiting_label: "approval needed",
        title,
        spoken,
        needs_eyes: false,
    }
}

/// `agent.plan-approval@1` with the masked plan. One that is too long for the card stands above it.
pub fn plan_card(plan: &str, reach: Reach) -> CardPlan {
    let text = approved_text(plan);
    if fits(&text, reach) {
        let size = text.size().map(|size| format!(" of {size}"));
        return plan_approval(&text.text, &size.unwrap_or_default());
    }
    long::LongText {
        name: "Plan",
        asks: "",
        text: &text,
        asked: Asked::Plan,
        refusal: None,
    }
    .plan(reach, plan_approval)
}

fn plan_approval(text: &str, number: &str) -> CardPlan {
    let title = match number {
        "" => PLAN_TITLE.to_owned(),
        number => format!("Approve the plan{number}?"),
    };
    let mut params = Map::new();
    params.insert("title".into(), json!(title));
    params.insert("plan".into(), json!(text));
    CardPlan {
        above: Above::default(),
        card: Some(rich_body("agent.plan-approval@1", params, &title)),
        follow_ups: Vec::new(),
        offered: vec![APPROVE.to_owned(), REJECT.to_owned()],
        max_values: 1,
        kind: CardKind::Plan,
        waiting_label: "plan approval",
        title,
        spoken: "The plan is in the chat. Approve it there, or say reject.".to_owned(),
        needs_eyes: false,
    }
}

/// From the owner's card answer values to the backend answer.
pub fn answer_from_values(kind: &CardKind, values: &[String]) -> Answer {
    let approved = values.len() == 1 && values[0] == APPROVE;
    match kind {
        CardKind::Permission | CardKind::Bypass => Answer::Permission(approved),
        CardKind::Plan => Answer::Plan(approved),
        CardKind::Locked(asked) => rejects(*asked),
        CardKind::Question { options, .. } => {
            let chosen: Vec<usize> = values
                .iter()
                .filter_map(|value| (0..options.len()).find(|&i| option_id(i) == *value))
                .collect();
            labels(options, chosen)
        }
    }
}

fn rejects(asked: Asked) -> Answer {
    match asked {
        Asked::Permission => Answer::Permission(false),
        Asked::Plan => Answer::Plan(false),
        Asked::Question => Answer::Decline,
    }
}

/// What typed text does to the oldest open card.
#[derive(Clone, PartialEq, Eq)]
pub enum TypedOutcome {
    Answer(Answer),
    /// The text does not answer the card: reply this, and the card stays open.
    Retry(&'static str),
}

impl fmt::Debug for TypedOutcome {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Answer(answer) => write!(formatter, "Answer({answer:?})"),
            Self::Retry(reply) => write!(formatter, "Retry({reply:?})"),
        }
    }
}

/// The owner typed text while this card is the oldest open one.
pub fn answer_from_text(kind: &CardKind, text: &str) -> TypedOutcome {
    let text = text.trim();
    let yes = text.eq_ignore_ascii_case("yes") || text.eq_ignore_ascii_case("y");
    match kind {
        CardKind::Permission | CardKind::Bypass => TypedOutcome::Answer(Answer::Permission(yes)),
        CardKind::Plan => TypedOutcome::Answer(Answer::Plan(false)),
        CardKind::Locked(Asked::Question) => TypedOutcome::Retry(LOCKED_QUESTION),
        CardKind::Locked(_) if yes => TypedOutcome::Retry(LOCKED),
        CardKind::Locked(asked) => TypedOutcome::Answer(rejects(*asked)),
        CardKind::Question {
            options,
            multi,
            free_text,
        } => option_from_text(options, *multi, *free_text, text),
    }
}

fn option_from_text(options: &[String], multi: bool, free_text: bool, text: &str) -> TypedOutcome {
    let takes_any = free_text || options.is_empty();
    let retry = if takes_any { TYPE_ANSWER } else { PICK_ONE };
    if text.is_empty() {
        return TypedOutcome::Retry(retry);
    }
    let chosen = match pick(options, text) {
        Some(i) => Some(vec![i]),
        None if multi => text
            .split(',')
            .map(|part| pick(options, part.trim()))
            .collect::<Option<Vec<usize>>>(),
        None => None,
    };
    match chosen {
        Some(chosen) => TypedOutcome::Answer(labels(options, chosen)),
        None if takes_any => TypedOutcome::Answer(Answer::Question(text.to_owned())),
        None => TypedOutcome::Retry(retry),
    }
}

/// What the backend gets when the card times out; `None`: nothing (bypass stays off).
pub fn timeout_answer(kind: &CardKind) -> Option<Answer> {
    match kind {
        CardKind::Permission => Some(Answer::Permission(false)),
        CardKind::Plan => Some(Answer::Plan(false)),
        CardKind::Locked(asked) => Some(rejects(*asked)),
        CardKind::Question { .. } => Some(Answer::Decline),
        CardKind::Bypass => None,
    }
}

/// Whether `text` says yes or no and nothing else.
pub fn is_yes_or_no(text: &str) -> bool {
    let text = text.trim();
    ["yes", "y", "no", "n"]
        .iter()
        .any(|word| text.eq_ignore_ascii_case(word))
}

/// Numbers one to ten as words, as options are said and heard.
pub(crate) const NUMBER_WORDS: [&str; MAX_OPTIONS] = [
    "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
];

/// The value of the option at `index`: `o1`, `o2`, ….
pub(crate) fn option_id(index: usize) -> String {
    format!("o{}", index + 1)
}

/// The option whose label is `text` (case-insensitive), else whose 1-based number it is.
fn pick(options: &[String], text: &str) -> Option<usize> {
    let lower = text.to_lowercase();
    options
        .iter()
        .position(|label| label.trim().to_lowercase() == lower)
        .or_else(|| {
            text.parse::<usize>()
                .ok()
                .filter(|n| (1..=options.len()).contains(n))
                .map(|n| n - 1)
        })
}

/// The chosen labels in option order, joined with ", "; declined when nothing is left.
fn labels(options: &[String], mut chosen: Vec<usize>) -> Answer {
    chosen.sort_unstable();
    chosen.dedup();
    let joined = chosen
        .iter()
        .map(|&i| options[i].as_str())
        .collect::<Vec<_>>()
        .join(", ");
    if joined.trim().is_empty() {
        Answer::Decline
    } else {
        Answer::Question(joined)
    }
}

fn non_empty(text: String) -> String {
    if text.trim().is_empty() {
        "…".to_owned()
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use push_domain::templates::{ParamValue, RichBody, builtins};

    use super::*;
    use crate::render::tests::{param, valid};

    fn offered(body: &str, tpl: &str) -> Vec<String> {
        let definition = builtins()
            .into_iter()
            .find(|d| d.template_ref().to_string() == tpl)
            .unwrap();
        RichBody::parse(body.as_bytes())
            .unwrap()
            .offered(&definition)
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn question(answer: &str) -> Answer {
        Answer::Question(answer.to_owned())
    }

    #[test]
    fn a_permission_card_is_a_valid_approval_with_its_preview() {
        let plan = permission_card(
            "Coda",
            "bash",
            "export REGION=eu\r\nmake\tdeploy",
            Path::new("/work/app"),
            Reach::default(),
        );
        let card = plan.card.as_deref().unwrap();
        let body = valid(card, "agent.approval@1");
        assert_eq!(param(&body, "title").as_deref(), Some("Allow bash?"));
        assert_eq!(
            param(&body, "details").as_deref(),
            Some("Coda wants to use bash in /work/app.")
        );
        assert_eq!(
            param(&body, "preview").as_deref(),
            Some("export REGION=eu\nmake    deploy")
        );
        assert_eq!(plan.offered, offered(card, "agent.approval@1"));
        assert_eq!(
            (plan.max_values, plan.waiting_label),
            (1, "approval needed")
        );
        assert_eq!(plan.kind, CardKind::Permission);
        assert!(plan.follow_ups.is_empty());
        assert_eq!(plan.title, "Allow bash?");
        assert_eq!(
            plan.spoken,
            "Coda wants to use bash. Approve it in the chat, or say reject."
        );
    }

    #[test]
    fn the_folder_is_shown_whole() {
        let folder = "/home/Me/SHOP1/Data2/Other3/More4/And5/Last6XyZ9";
        let plan = permission_card("Coda", "bash", "ls", Path::new(folder), Reach::default());
        let body = valid(plan.card.as_deref().unwrap(), "agent.approval@1");
        let details = param(&body, "details").unwrap();
        assert_eq!(details, format!("Coda wants to use bash in {folder}."));
    }

    #[test]
    fn a_bypass_card_is_a_valid_approval() {
        let plan = bypass_card("Coda", None, false);
        let card = plan.card.as_deref().unwrap();
        let body = valid(card, "agent.approval@1");
        assert_eq!(
            param(&body, "title").as_deref(),
            Some("Turn off approvals?")
        );
        let details = param(&body, "details").unwrap();
        assert!(details.contains("until /new"));
        assert!(details.contains("texts and calls from your contacts do not reach Coda"));
        assert_eq!(plan.offered, offered(card, "agent.approval@1"));
        assert_eq!(plan.kind, CardKind::Bypass);
        assert_eq!(plan.title, "Turn off approvals?");
        assert_eq!(
            plan.spoken,
            "Turn off approvals until you start a new session? Your contacts are held back \
             meanwhile. Schedules run without asking too. Approve or reject?"
        );
    }

    #[test]
    fn a_single_choice_question_is_an_agent_question() {
        let plan = question_card(
            "Which region?",
            &strings(&["EU", "US"]),
            false,
            false,
            false,
        );
        let card = plan.card.as_deref().unwrap();
        let body = valid(card, "agent.question@1");
        assert_eq!(param(&body, "question").as_deref(), Some("Which region?"));
        assert_eq!(plan.offered, ["o1", "o2"]);
        assert_eq!(plan.offered, offered(card, "agent.question@1"));
        assert_eq!((plan.max_values, plan.waiting_label), (1, "question"));
        assert_eq!(plan.title, "Which region?");
        assert_eq!(plan.spoken, "Which region? Option one: EU. Option two: US.");
        let free = question_card("Which region?", &strings(&["EU"]), false, true, false);
        assert_eq!(
            free.spoken,
            "Which region? Option one: EU. Or say your own answer."
        );
    }

    #[test]
    fn a_multi_select_question_is_an_agent_choose() {
        let options: Vec<String> = (1..=10).map(|i| format!("Check {i}")).collect();
        let plan = question_card("Which checks?", &options, true, false, false);
        let card = plan.card.as_deref().unwrap();
        valid(card, "agent.choose@1");
        assert_eq!(plan.offered, offered(card, "agent.choose@1"));
        assert_eq!(plan.offered.last().map(String::as_str), Some("o10"));
        assert_eq!(plan.max_values, 10);
        assert!(
            plan.spoken
                .starts_with("Which checks? Option one: Check 1. ")
        );
        assert!(
            plan.spoken
                .ends_with("Option ten: Check 10. You can pick several.")
        );
    }

    #[test]
    fn option_labels_are_masked_and_capped() {
        let options = strings(&["token=s3cr3t", &"long ".repeat(40), ""]);
        let plan = question_card("Pick", &options, false, false, false);
        let body = valid(plan.card.as_deref().unwrap(), "agent.question@1");
        let Some(ParamValue::List(items)) = body.params.get("options") else {
            panic!("options");
        };
        let labels: Vec<String> = items
            .iter()
            .map(|item| match item {
                push_domain::templates::ListItem::Option { label, .. } => label.clone(),
                _ => panic!("an option"),
            })
            .collect();
        assert_eq!(labels[0], "token=«masked»");
        assert_eq!(labels[1].chars().count(), OPTION_LABEL);
        assert_eq!(labels[2], "…");
        assert!(plan.spoken.contains("Option one: token=«masked»."));
        assert!(!plan.spoken.contains("s3cr3t"));
        let secret = question_card("Use password=hunter2?", &options, false, false, false);
        assert!(!secret.spoken.contains("hunter2"));
        assert!(!secret.title.contains("hunter2"));
    }

    #[test]
    fn eleven_options_are_shown_as_text() {
        let options: Vec<String> = (1..=11).map(|i| format!("Option {i}")).collect();
        let plan = question_card("Which one?", &options, false, false, false);
        assert!(plan.card.is_none());
        assert!(plan.offered.is_empty());
        assert_eq!(plan.follow_ups.len(), 1);
        let body = valid(&plan.follow_ups[0], "agent.reply@1");
        let text = param(&body, "text").unwrap();
        assert!(text.starts_with("Which one?\n\n1. Option 1\n"));
        assert!(text.contains("11. Option 11\n"));
        assert!(text.ends_with("Reply with the option's number or label."));
        let multi = question_card("Which?", &options, true, false, false);
        let body = valid(&multi.follow_ups[0], "agent.reply@1");
        assert!(
            param(&body, "text")
                .unwrap()
                .ends_with("separated by commas.")
        );
        assert_eq!(plan.title, "Question");
        assert_eq!(plan.spoken, "Which one? The options are in the chat.");
        let open = question_card("What name?\nAny.", &[], false, true, false);
        assert_eq!(
            (open.title.as_str(), open.spoken.as_str()),
            ("Question", "What name? Any.")
        );
    }

    #[test]
    fn a_short_plan_is_shown_whole() {
        let plan = plan_card("1. Refactor\n2. Test", Reach::default());
        let card = plan.card.as_deref().unwrap();
        let body = valid(card, "agent.plan-approval@1");
        assert_eq!(
            param(&body, "plan").as_deref(),
            Some("1. Refactor\n2. Test")
        );
        assert_eq!(param(&body, "title").as_deref(), Some("Approve the plan?"));
        assert_eq!(plan.offered, offered(card, "agent.plan-approval@1"));
        assert!(plan.follow_ups.is_empty());
        assert_eq!(plan.waiting_label, "plan approval");
        assert_eq!(plan.title, "Approve the plan?");
        assert_eq!(
            plan.spoken,
            "The plan is in the chat. Approve it there, or say reject."
        );
    }

    #[test]
    fn a_long_name_of_a_tool_is_whole_in_the_text() {
        let tool = format!("mcp__{}__drop", "xy".repeat(75));
        let plan = permission_card("Coda", &tool, "{}", Path::new("/w"), Reach::default());
        let body = valid(plan.card.as_deref().unwrap(), "agent.approval@1");
        assert_eq!(param(&body, "preview"), Some(format!("{tool}\n\n{{}}")));
        assert_eq!(param(&body, "title").unwrap().chars().count(), TITLE - 6);
    }

    #[test]
    fn card_values_become_answers() {
        let approve = strings(&["approve"]);
        let reject = strings(&["reject"]);
        assert_eq!(
            answer_from_values(&CardKind::Permission, &approve),
            Answer::Permission(true)
        );
        assert_eq!(
            answer_from_values(&CardKind::Permission, &reject),
            Answer::Permission(false)
        );
        assert_eq!(
            answer_from_values(&CardKind::Bypass, &approve),
            Answer::Permission(true)
        );
        assert_eq!(
            answer_from_values(&CardKind::Plan, &approve),
            Answer::Plan(true)
        );
        assert_eq!(
            answer_from_values(&CardKind::Plan, &reject),
            Answer::Plan(false)
        );
    }

    #[test]
    fn a_multi_answer_lists_labels_in_option_order() {
        let kind = question_card("?", &strings(&["Lint", "Unit", "E2E"]), true, false, false).kind;
        assert_eq!(
            answer_from_values(&kind, &strings(&["o3", "o1"])),
            question("Lint, E2E")
        );
        assert_eq!(
            answer_from_values(&kind, &strings(&["o2"])),
            question("Unit")
        );
        assert_eq!(
            answer_from_values(&kind, &strings(&["o9"])),
            Answer::Decline
        );
    }

    #[test]
    fn typed_yes_approves_and_anything_else_rejects() {
        for text in ["yes", " Y ", "YES"] {
            assert_eq!(
                answer_from_text(&CardKind::Permission, text),
                TypedOutcome::Answer(Answer::Permission(true))
            );
        }
        for text in ["no", "sure", ""] {
            assert_eq!(
                answer_from_text(&CardKind::Bypass, text),
                TypedOutcome::Answer(Answer::Permission(false))
            );
        }
        assert_eq!(
            answer_from_text(&CardKind::Plan, "yes"),
            TypedOutcome::Answer(Answer::Plan(false))
        );
    }

    #[test]
    fn typed_text_picks_options_by_label_or_number() {
        let options = strings(&["EU", "US", "Asia, Pacific"]);
        let single = question_card("?", &options, false, false, false).kind;
        let answer = |kind: &CardKind, text| answer_from_text(kind, text);
        assert_eq!(
            answer(&single, " eu "),
            TypedOutcome::Answer(question("EU"))
        );
        assert_eq!(answer(&single, "2"), TypedOutcome::Answer(question("US")));
        assert_eq!(
            answer(&single, "asia, pacific"),
            TypedOutcome::Answer(question("Asia, Pacific"))
        );
        assert_eq!(answer(&single, "4"), TypedOutcome::Retry(PICK_ONE));
        assert_eq!(answer(&single, "Mars"), TypedOutcome::Retry(PICK_ONE));
        assert_eq!(answer(&single, "  "), TypedOutcome::Retry(PICK_ONE));

        let multi = question_card("?", &options, true, false, false).kind;
        assert_eq!(
            answer(&multi, "us, 1"),
            TypedOutcome::Answer(question("EU, US"))
        );
        assert_eq!(answer(&multi, "us, Mars"), TypedOutcome::Retry(PICK_ONE));

        let free = question_card("?", &options, false, true, false).kind;
        assert_eq!(
            answer(&free, " Mars "),
            TypedOutcome::Answer(question("Mars"))
        );
        assert_eq!(answer(&free, "2"), TypedOutcome::Answer(question("US")));
        assert_eq!(answer(&free, ""), TypedOutcome::Retry(TYPE_ANSWER));
    }

    #[test]
    fn timeouts_reject_decline_or_leave_alone() {
        assert_eq!(
            timeout_answer(&CardKind::Permission),
            Some(Answer::Permission(false))
        );
        assert_eq!(timeout_answer(&CardKind::Plan), Some(Answer::Plan(false)));
        let kind = question_card("?", &strings(&["a"]), false, true, false).kind;
        assert_eq!(timeout_answer(&kind), Some(Answer::Decline));
        assert_eq!(timeout_answer(&CardKind::Bypass), None);
    }
}
