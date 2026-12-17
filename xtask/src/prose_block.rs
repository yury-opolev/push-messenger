//! Words of one block of prose, and how the block splits into sentences.

use crate::sentences::Sentence;

/// Marks that may follow the full stop that ends a sentence.
const CLOSING_MARKS: [char; 6] = [')', ']', '"', '\'', '”', '’'];

/// Marks that may come before a word.
const OPENING_MARKS: [char; 6] = ['(', '[', '"', '\'', '“', '‘'];

/// Words that end in a full stop and never end a sentence.
const NEVER_ENDING: [&str; 3] = ["e.g.", "i.e.", "vs."];

struct Word {
    text: String,
    line: usize,
}

/// The words of the block that is being read. Pieces of text that touch each other, such as
/// `A` and `*B` after an escape, make one word.
#[derive(Default)]
pub struct ProseBlock {
    words: Vec<Word>,
    /// The last piece of text did not end with a space.
    is_open: bool,
}

impl ProseBlock {
    /// Adds text that starts on `line`.
    pub fn push_text(&mut self, text: &str, line: usize) {
        let mut pieces = text.split_ascii_whitespace();
        let Some(first) = pieces.next() else {
            if !text.is_empty() {
                self.is_open = false;
            }
            return;
        };
        let continues = self.is_open && !text.starts_with(|mark: char| mark.is_ascii_whitespace());
        self.add_word(first, line, continues);
        for piece in pieces {
            self.add_word(piece, line, false);
        }
        self.is_open = !text.ends_with(|mark: char| mark.is_ascii_whitespace());
    }

    /// A line break: the next text starts a new word.
    pub fn push_break(&mut self) {
        self.is_open = false;
    }

    /// The sentences of the words so far. The block is empty afterwards.
    pub fn take_sentences(&mut self) -> Vec<Sentence> {
        self.is_open = false;
        let words = std::mem::take(&mut self.words);
        let mut sentences = Vec::new();
        let mut start = 0;
        for (index, word) in words.iter().enumerate() {
            let next = words.get(index + 1).map(|next| next.text.as_str());
            if ends_sentence(&word.text, next) {
                sentences.push(build_sentence(&words[start..=index]));
                start = index + 1;
            }
        }
        if start < words.len() {
            sentences.push(build_sentence(&words[start..]));
        }
        sentences
    }

    fn add_word(&mut self, text: &str, line: usize, continues: bool) {
        match self.words.last_mut() {
            Some(last) if continues => last.text.push_str(text),
            _ => self.words.push(Word {
                text: text.to_string(),
                line,
            }),
        }
    }
}

fn build_sentence(words: &[Word]) -> Sentence {
    let texts: Vec<&str> = words.iter().map(|word| word.text.as_str()).collect();
    Sentence {
        text: texts.join(" "),
        line: words[0].line,
        words: words.len(),
    }
}

/// Whether a sentence ends after `word`; `next` is the word after it, if there is one.
fn ends_sentence(word: &str, next: Option<&str>) -> bool {
    let word = word.trim_end_matches(CLOSING_MARKS);
    if word.ends_with(['!', '?']) {
        return true;
    }
    if !word.ends_with('.') {
        return false;
    }
    let lowercase = word.trim_start_matches(OPENING_MARKS).to_lowercase();
    if NEVER_ENDING.contains(&lowercase.as_str()) {
        return false;
    }
    lowercase != "etc." || next.is_none_or(starts_with_capital)
}

fn starts_with_capital(word: &str) -> bool {
    word.trim_start_matches(OPENING_MARKS)
        .chars()
        .next()
        .is_some_and(char::is_uppercase)
}
