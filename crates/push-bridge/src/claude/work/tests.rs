use super::*;
use crate::backend::ContactInfo;
use crate::coda::frame::marked_frame;

const SESSION: OwnAgentTools = OwnAgentTools::Session;

struct Text {
    prompt: String,
    mark: String,
    guest: Guest,
}

fn text(handle: &str, is_own_agent: bool) -> Text {
    let info = ContactInfo {
        handle: Some(handle.into()),
        is_own_agent,
        ..ContactInfo::default()
    };
    let (prompt, mark) = marked_frame(&info, "hi");
    let guest = Guest {
        is_confirmed: is_own_agent,
        ..Guest::from(&info)
    };
    Text {
        prompt,
        mark,
        guest,
    }
}

/// A process that knows that Claude rests.
fn at_rest() -> Work {
    let mut work = Work::default();
    work.begin("the owner's first prompt");
    work.stop();
    work
}

fn give_up(work: &mut Work, text: &Text) {
    work.push(&text.mark, text.guest.clone());
    assert_eq!(work.stop().as_ref(), Some(&text.mark));
    work.close();
}

/// Whom a tool is for, and whether the session's own rules decide.
fn told(work: &Work) -> (Option<&str>, bool) {
    let (guest, rule) = work.rule(SESSION);
    let is_free = guest.is_none_or(|guest| guest.is_confirmed && rule == SESSION);
    (guest.map(Guest::name), is_free)
}

#[test]
fn a_message_that_begins_late_is_still_its_sender_s() {
    let (mut work, bob) = (at_rest(), text("bob", false));
    give_up(&mut work, &bob);
    assert_eq!(told(&work), (Some("@bob"), false), "it may begin unseen");
    work.begin("the owner's own work");
    assert_eq!(told(&work), (None, true));
    work.stop();
    work.begin(&bob.prompt);
    assert_eq!(told(&work), (Some("@bob"), false));
    work.stop();
    work.begin("the owner's own work");
    assert_eq!(told(&work), (None, true));
    work.stop();
    assert_eq!(told(&work), (None, true), "it has ended");
}

#[test]
fn each_message_has_the_rule_of_its_own_sender() {
    let (mut work, bob, own) = (at_rest(), text("bob", false), text("own", true));
    give_up(&mut work, &bob);
    work.push(&own.mark, own.guest.clone());
    assert_eq!(told(&work), (Some("@own"), false), "it has not begun");
    work.begin(&bob.prompt);
    assert_eq!(told(&work), (Some("@bob"), false));
    work.stop();
    work.begin(&own.prompt);
    assert_eq!(told(&work), (Some("@own"), true));
    work.begin(&own.prompt);
    assert_eq!(told(&work), (Some("@own"), true), "a hook that is repeated");
}

#[test]
fn messages_that_are_not_told_apart_get_the_stricter_rule() {
    let (bob, own) = (text("bob", false), text("own", true));
    for prompts in [
        vec![format!("{}\n{}", own.prompt, bob.prompt)],
        vec![own.prompt.clone(), bob.prompt.clone()],
        vec![bob.prompt.clone(), own.prompt.clone()],
    ] {
        let mut work = at_rest();
        give_up(&mut work, &bob);
        give_up(&mut work, &own);
        for prompt in &prompts {
            work.begin(prompt);
        }
        assert_eq!(told(&work), (Some("@bob"), false), "{prompts:?}");
        work.begin("typed by the owner meanwhile");
        assert_eq!(told(&work), (Some("@bob"), false));
    }
}

#[test]
fn an_unknown_message_and_a_quoted_one_get_the_strict_rule() {
    let (mut work, own) = (at_rest(), text("own", true));
    for prompt in [own.prompt.clone(), format!("What is this? {}", own.prompt)] {
        work.begin(&prompt);
        assert_eq!(told(&work), (Some("a contact"), false));
        assert_eq!(work.guest(), None);
        work.stop();
    }
    work.push(&own.mark, own.guest.clone());
    work.begin(&format!("{}\n{FENCE_NOTE}", own.prompt));
    assert_eq!(
        told(&work),
        (Some("@own"), false),
        "it holds a second frame"
    );
}

#[test]
fn a_new_process_is_strict_until_a_hook_names_its_prompt() {
    let mut work = Work::default();
    let strict = (Some("a contact"), false);
    assert_eq!(told(&work), strict);
    work.stop();
    assert_eq!(told(&work), strict, "a stop says nothing about the prompt");
    for unnamed in ["", " \n", "${prompt}"] {
        work.begin(unnamed);
        assert_eq!(told(&work), strict, "{unnamed:?}");
        work.stop();
    }
    work.begin("the owner's next prompt");
    assert_eq!(told(&work), (None, true));
}

/// Also in a process that knew what Claude did.
#[test]
fn a_prompt_that_is_not_named_gets_the_strict_rule() {
    let mut work = at_rest();
    work.begin("");
    assert_eq!(told(&work), (Some("a contact"), false));
}

#[test]
fn an_own_agent_s_rule_waits_for_a_stranger_s_message_to_begin() {
    let (mut work, bob, own) = (at_rest(), text("bob", false), text("own", true));
    give_up(&mut work, &bob);
    work.push(&own.mark, own.guest.clone());
    work.begin(&own.prompt);
    assert_eq!(told(&work), (Some("@own"), false));
    work.stop();
    work.begin(&bob.prompt);
    work.stop();
    let next = text("own", true);
    work.push(&next.mark, next.guest.clone());
    work.begin(&next.prompt);
    assert_eq!(told(&work), (Some("@own"), true));
}

/// The check said no, so that sender counts like anybody else.
#[test]
fn a_message_that_was_not_confirmed_counts_as_a_stranger_s() {
    let (mut work, doubted, own) = (at_rest(), text("doubted", true), text("own", true));
    let guest = Guest {
        is_confirmed: false,
        ..doubted.guest.clone()
    };
    give_up(&mut work, &Text { guest, ..doubted });
    work.push(&own.mark, own.guest.clone());
    work.begin(&own.prompt);
    assert_eq!(told(&work), (Some("@own"), false));
}

/// An end that is reported late or twice does not free what still runs.
#[test]
fn after_a_contact_s_turn_the_next_prompt_ends_the_rule() {
    let (mut work, own) = (at_rest(), text("own", true));
    work.push(&own.mark, own.guest.clone());
    work.begin(&own.prompt);
    for _ in 0..2 {
        assert_eq!(work.stop(), None);
        assert_eq!(told(&work), (Some("@own"), false));
    }
    work.begin("the owner's next prompt");
    assert_eq!(told(&work), (None, true));
}

#[test]
fn a_full_list_takes_no_more_until_one_has_ended() {
    let mut work = at_rest();
    let texts: Vec<Text> = (0..MAX_PUSHED).map(|_| text("bob", false)).collect();
    for text in &texts {
        assert!(!work.is_full());
        give_up(&mut work, text);
    }
    assert!(work.is_full());
    work.begin(&texts[0].prompt);
    work.stop();
    assert!(!work.is_full());
}
