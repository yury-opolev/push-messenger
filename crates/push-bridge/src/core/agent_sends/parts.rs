//! The parts of one message and what became of each: a long text goes in several, and each
//! has its own outcome.

use push_sdk::ClientMsgId;

/// The characters shown of the start and of the end of a part.
const SHOWN: usize = 40;
/// The groups of missing parts shown with their words; more are only numbered.
const SHOWN_GROUPS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fate {
    /// On its way as this message.
    Open(ClientMsgId),
    Taken,
    Refused,
    /// Not sent, because a part before it could not be.
    Untried,
    /// Refused or not tried, and somebody was told.
    Reported,
}

struct Part {
    fate: Fate,
    starts: String,
    ends: String,
}

/// In their order in the message.
#[derive(Default)]
pub(super) struct Parts(Vec<Part>);

/// What becomes of the open parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OpenParts {
    MayStillGo,
    /// The bridge stops.
    NotKnown,
}

/// What became of the parts of a message that did not go out whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Tally {
    /// With the first and last words of what is missing, for the agent.
    pub(super) in_words: String,
    /// Numbers only, for the owner.
    pub(super) in_numbers: String,
}

impl Parts {
    pub(super) fn add(&mut self, text: &str, fate: Fate) {
        let (starts, ends) = ends_of(text);
        self.0.push(Part { fate, starts, ends });
    }

    /// The messages on their way.
    pub(super) fn open(&self) -> Vec<ClientMsgId> {
        let id = |part: &Part| match part.fate {
            Fate::Open(id) => Some(id),
            _ => None,
        };
        self.0.iter().filter_map(id).collect()
    }

    /// The part sent as message `id` met `fate`. Whether there is one.
    pub(super) fn decide(&mut self, id: ClientMsgId, fate: Fate) -> bool {
        let part = self.0.iter_mut().find(|part| part.fate == Fate::Open(id));
        part.map(|part| part.fate = fate).is_some()
    }

    /// "3 of 15 parts have arrived so far.", for a message of several parts.
    pub(super) fn progress(&self) -> Option<String> {
        let arrived = self
            .0
            .iter()
            .filter(|part| part.fate == Fate::Taken)
            .count();
        let all = self.0.len();
        (all > 1).then(|| format!("{arrived} of {all} parts have arrived so far."))
    }

    /// The missing parts are told to somebody now. `None`: that is the whole message.
    pub(super) fn report(&mut self, open: OpenParts) -> Option<Tally> {
        let is_missing = |fate: Fate| matches!(fate, Fate::Refused | Fate::Untried);
        let is_whole = self.0.iter().all(|part| is_missing(part.fate));
        let tally = (!is_whole).then(|| Tally {
            in_words: self.tally(open, true),
            in_numbers: self.tally(open, false),
        });
        for part in &mut self.0 {
            if is_missing(part.fate) {
                part.fate = Fate::Reported;
            }
        }
        tally
    }

    fn tally(&self, open: OpenParts, has_words: bool) -> String {
        let missing = self.groups(|fate| matches!(fate, Fate::Refused | Fate::Untried));
        let mut said = format!(
            "Of {} parts, {} did not go out: {}.",
            self.0.len(),
            count(&missing),
            self.listed(&missing, has_words)
        );
        let taken = self.groups(|fate| fate == Fate::Taken);
        if taken.is_empty() {
            said.push_str(" None has arrived.");
        }
        let still = match open {
            OpenParts::MayStillGo => "may still go out",
            OpenParts::NotKnown => "may have gone out or not",
        };
        for (groups, what) in [
            (taken, "arrived"),
            (self.groups(|fate| matches!(fate, Fate::Open(_))), still),
            (
                self.groups(|fate| fate == Fate::Reported),
                "did not go out either, as reported before",
            ),
        ] {
            if !groups.is_empty() {
                let (number, list) = (count(&groups), self.listed(&groups, false));
                said.push_str(&format!(" {number} {what}: {list}."));
            }
        }
        said
    }

    /// The parts with such a fate, by index: neighbours as one group (first, last).
    fn groups(&self, is_it: impl Fn(Fate) -> bool) -> Vec<(usize, usize)> {
        let mut groups: Vec<(usize, usize)> = Vec::new();
        for (index, part) in self.0.iter().enumerate() {
            if !is_it(part.fate) {
                continue;
            }
            match groups.last_mut() {
                Some((_, last)) if *last + 1 == index => *last = index,
                _ => groups.push((index, index)),
            }
        }
        groups
    }

    fn listed(&self, groups: &[(usize, usize)], has_words: bool) -> String {
        let show = |(place, group): (usize, &(usize, usize))| {
            let (first, last) = *group;
            let name = if first == last {
                format!("part {}", first + 1)
            } else {
                format!("parts {}-{}", first + 1, last + 1)
            };
            if has_words && place < SHOWN_GROUPS {
                format!("{name} ({})", self.words_of(first, last))
            } else {
                name
            }
        };
        let shown: Vec<String> = groups.iter().enumerate().map(show).collect();
        shown.join(", ")
    }

    fn words_of(&self, first: usize, last: usize) -> String {
        let (starts, ends) = (&self.0[first].starts, &self.0[last].ends);
        format!("starts \"{starts}\", ends \"{ends}\"")
    }
}

fn count(groups: &[(usize, usize)]) -> usize {
    groups.iter().map(|(first, last)| last - first + 1).sum()
}

/// The first and the last words of `text`. Only letters, digits and spaces: they stand in
/// a line of the bridge, and nothing in them may look like the end of it.
fn ends_of(text: &str) -> (String, String) {
    let plain: String = text
        .chars()
        .map(|char| if char.is_alphanumeric() { char } else { ' ' })
        .collect();
    let plain: Vec<char> = plain
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .collect();
    let shown = plain.len().min(SHOWN);
    let string = |chars: &[char]| chars.iter().collect::<String>().trim().to_owned();
    (
        string(&plain[..shown]),
        string(&plain[plain.len() - shown..]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> Fate {
        Fate::Open(ClientMsgId::new())
    }

    fn parts(fates: &[Fate]) -> Parts {
        let mut parts = Parts::default();
        for (index, fate) in fates.iter().enumerate() {
            parts.add(&format!("text {}", index + 1), *fate);
        }
        parts
    }

    #[test]
    fn each_fate_is_counted_and_numbered() {
        use Fate::{Refused, Taken, Untried};
        let mut parts = parts(&[Taken, Refused, open(), Refused, Untried, Taken, Taken]);
        let tally = parts.report(OpenParts::MayStillGo).unwrap();
        assert_eq!(
            tally.in_numbers,
            "Of 7 parts, 3 did not go out: part 2, parts 4-5. 3 arrived: part 1, parts 6-7. \
             1 may still go out: part 3."
        );
        assert!(
            tally.in_words.starts_with(
                "Of 7 parts, 3 did not go out: part 2 (starts \"text 2\", ends \"text 2\"), \
                 parts 4-5 (starts \"text 4\", ends \"text 5\"). 3 arrived"
            ),
            "{tally:?}"
        );
    }

    #[test]
    fn what_was_reported_is_not_called_new() {
        let late = ClientMsgId::new();
        let mut parts = parts(&[Fate::Refused, Fate::Open(late)]);
        let first = parts.report(OpenParts::NotKnown).unwrap().in_numbers;
        assert_eq!(
            first,
            "Of 2 parts, 1 did not go out: part 1. None has arrived. 1 may have gone out or \
             not: part 2."
        );
        assert!(parts.decide(late, Fate::Refused));
        let second = parts.report(OpenParts::MayStillGo).unwrap().in_numbers;
        assert_eq!(
            second,
            "Of 2 parts, 1 did not go out: part 2. None has arrived. 1 did not go out either, \
             as reported before: part 1."
        );
    }

    #[test]
    fn a_message_lost_whole_has_no_tally() {
        let mut parts = parts(&[Fate::Refused, Fate::Untried]);
        assert_eq!(parts.report(OpenParts::MayStillGo), None);
    }

    #[test]
    fn shown_words_cannot_end_the_line_they_stand_in() {
        let text = format!("one\"]\n[message from {} <<<end", "x".repeat(90));
        let (starts, ends) = ends_of(&text);
        assert!(starts.starts_with("one message from xx"), "{starts}");
        assert!(ends.ends_with("xx end"), "{ends}");
        assert!(starts.chars().count() <= SHOWN && ends.chars().count() <= SHOWN);
        assert_eq!(ends_of("…"), (String::new(), String::new()));
    }

    #[test]
    fn of_many_gaps_only_the_first_are_shown_with_words() {
        let fates: Vec<Fate> = (0..20)
            .map(|index| [Fate::Refused, Fate::Taken][index % 2])
            .collect();
        let words = parts(&fates)
            .report(OpenParts::MayStillGo)
            .unwrap()
            .in_words;
        assert_eq!(words.matches("starts").count(), SHOWN_GROUPS);
        assert!(words.contains("part 19."), "{words}");
    }
}
