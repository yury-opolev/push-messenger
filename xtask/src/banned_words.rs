//! Words and phrases that a document should say more plainly.

use std::sync::LazyLock;

/// A banned word as it was written, and what to say instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BannedWord {
    pub found: String,
    pub instead: &'static str,
}

/// The banned words and phrases, and what to say instead. A phrase has no endings.
const BANNED: [(&str, &str); 18] = [
    ("utilize", "use"),
    ("leverage", "use"),
    ("facilitate", "help"),
    ("commence", "start"),
    ("terminate", "end"),
    ("subsequently", "then"),
    ("aforementioned", "this"),
    ("in order to", "to"),
    ("prior to", "before"),
    ("due to the fact that", "because"),
    ("functionality", "feature"),
    ("numerous", "many"),
    ("endeavor", "try"),
    ("ascertain", "find out"),
    ("robust", "reliable"),
    ("seamless", "smooth"),
    ("comprehensive", "full"),
    ("plethora", "many"),
];

/// Every spelling of every banned entry, as lowercase words.
static SPELLINGS: LazyLock<Vec<(Vec<String>, &'static str)>> = LazyLock::new(|| {
    let mut spellings = Vec::new();
    for (entry, instead) in BANNED {
        for spelling in spell_with_endings(entry) {
            let words = spelling.split(' ').map(str::to_string).collect();
            spellings.push((words, instead));
        }
    }
    spellings
});

/// The entry with the endings -s, -es, -ed and -ing. A final "e" is not doubled
/// ("utilizing") and a final "y" becomes "ies" or "ied" ("functionalities").
fn spell_with_endings(entry: &str) -> Vec<String> {
    if entry.contains(' ') {
        return vec![entry.to_string()];
    }
    let with = |ending: &str| format!("{entry}{ending}");
    if let Some(stem) = entry.strip_suffix('e') {
        return vec![with(""), with("s"), with("d"), format!("{stem}ing")];
    }
    if let Some(stem) = entry.strip_suffix('y') {
        return vec![
            with(""),
            format!("{stem}ies"),
            format!("{stem}ied"),
            with("ing"),
        ];
    }
    vec![with(""), with("s"), with("es"), with("ed"), with("ing")]
}

/// The banned words and phrases found in `text`, in order. Only whole words count, so
/// "utilization" and "terminal" pass. Inline code is already one neutral word by the time a
/// sentence gets here.
pub fn find_banned_words(text: &str) -> Vec<BannedWord> {
    let words: Vec<String> = text
        .split(|mark: char| !(mark.is_alphanumeric() || mark == '_'))
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect();
    let mut found = Vec::new();
    let mut index = 0;
    while index < words.len() {
        let Some((spelling, instead)) = find_spelling_at(&words[index..]) else {
            index += 1;
            continue;
        };
        found.push(BannedWord {
            found: spelling.join(" "),
            instead,
        });
        index += spelling.len();
    }
    found
}

fn find_spelling_at(words: &[String]) -> Option<(&'static [String], &'static str)> {
    SPELLINGS
        .iter()
        .find(|(spelling, _)| words.starts_with(spelling))
        .map(|(spelling, instead)| (spelling.as_slice(), *instead))
}
#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<(String, &'static str)> {
        find_banned_words(text)
            .into_iter()
            .map(|word| (word.found, word.instead))
            .collect()
    }

    fn only(text: &str) -> (String, &'static str) {
        let mut all = found(text);
        assert_eq!(all.len(), 1, "{text}: {all:?}");
        all.remove(0)
    }

    #[test]
    fn knows_every_word_and_phrase_of_the_list() {
        let list = [
            ("utilize", "use"),
            ("leverage", "use"),
            ("facilitate", "help"),
            ("commence", "start"),
            ("terminate", "end"),
            ("subsequently", "then"),
            ("aforementioned", "this"),
            ("in order to", "to"),
            ("prior to", "before"),
            ("due to the fact that", "because"),
            ("functionality", "feature"),
            ("numerous", "many"),
            ("endeavor", "try"),
            ("ascertain", "find out"),
            ("robust", "reliable"),
            ("seamless", "smooth"),
            ("comprehensive", "full"),
            ("plethora", "many"),
        ];
        for (word, instead) in list {
            assert_eq!(only(&format!("We {word} it.")), (word.to_string(), instead));
        }
    }

    #[test]
    fn matches_in_any_case() {
        assert_eq!(only("UTILIZE it. "), ("utilize".to_string(), "use"));
        assert_eq!(only("Prior To that."), ("prior to".to_string(), "before"));
    }

    #[test]
    fn matches_the_endings_s_es_ed_and_ing() {
        for word in ["utilizes", "utilized", "utilizing"] {
            assert_eq!(only(&format!("It {word} that.")), (word.to_string(), "use"));
        }
        for word in ["terminates", "terminated", "terminating", "terminate"] {
            assert_eq!(only(&format!("It {word} that.")), (word.to_string(), "end"));
        }
        for word in ["endeavors", "endeavored", "endeavoring"] {
            assert_eq!(only(&format!("It {word} that.")), (word.to_string(), "try"));
        }
        for word in ["ascertains", "ascertained", "ascertaining"] {
            assert_eq!(
                only(&format!("It {word} that.")),
                (word.to_string(), "find out")
            );
        }
    }

    #[test]
    fn matches_a_final_y_that_becomes_ies() {
        assert_eq!(
            only("Many functionalities exist."),
            ("functionalities".to_string(), "feature")
        );
        assert_eq!(
            only("A functionality exists."),
            ("functionality".to_string(), "feature")
        );
    }

    #[test]
    fn passes_words_that_only_contain_a_banned_word() {
        for text in [
            "The utilization is high.",
            "The terminal is open.",
            "The result is determinate.",
            "An indeterminate state.",
            "The robustness is fine.",
            "A seamlessly smooth ride.",
            "Prior art exists.",
            "A comprehensively tested part.",
        ] {
            assert!(found(text).is_empty(), "{text}: {:?}", found(text));
        }
    }

    #[test]
    fn counts_each_occurrence_in_order() {
        assert_eq!(
            found("We utilize it, then leverage it in order to win."),
            [
                ("utilize".to_string(), "use"),
                ("leverage".to_string(), "use"),
                ("in order to".to_string(), "to")
            ]
        );
    }

    #[test]
    fn finds_a_word_next_to_punctuation() {
        assert_eq!(only("(utilize), please."), ("utilize".to_string(), "use"));
        assert_eq!(only("Well-utilize it."), ("utilize".to_string(), "use"));
    }

    #[test]
    fn finds_nothing_in_plain_text() {
        assert!(found("").is_empty());
        assert!(found("We use it to win, because it helps.").is_empty());
        assert!(found("in order").is_empty());
    }
}
