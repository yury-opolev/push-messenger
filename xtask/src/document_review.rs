//! What is wrong with the prose of one document.

use crate::banned_words::{BannedWord, find_banned_words};
use crate::limits::{Measure, Scope};
use crate::sentences::read_sentences;

/// A banned word and the line of its sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BannedWordAt {
    pub line: usize,
    pub word: BannedWord,
}

/// A sentence over the word limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LongSentence {
    pub line: usize,
    pub words: usize,
}

/// Every plain-language problem of a document.
#[derive(Debug, Default)]
pub struct DocumentReview {
    pub long_sentences: Vec<LongSentence>,
    pub banned_words: Vec<BannedWordAt>,
    pub sentence_count: usize,
    pub word_count: usize,
}

/// The most words in one sentence.
pub fn sentence_limit() -> usize {
    limit_of(Measure::DocSentence)
}

/// The most words per sentence, on average.
pub fn average_limit() -> usize {
    limit_of(Measure::DocAverage)
}

fn limit_of(measure: Measure) -> usize {
    let limit = measure.limit(Scope::Product).unwrap_or_default();
    usize::try_from(limit).unwrap_or(usize::MAX)
}

impl DocumentReview {
    pub fn of(markdown: &str) -> DocumentReview {
        let mut review = DocumentReview::default();
        for sentence in read_sentences(markdown) {
            review.sentence_count += 1;
            review.word_count += sentence.words;
            if sentence.words > sentence_limit() {
                review.long_sentences.push(LongSentence {
                    line: sentence.line,
                    words: sentence.words,
                });
            }
            for word in find_banned_words(&sentence.text) {
                review.banned_words.push(BannedWordAt {
                    line: sentence.line,
                    word,
                });
            }
        }
        review
    }

    /// The average words per sentence, rounded up to a tenth, in tenths: 18.1 is 181. `None`
    /// when it is not over the limit, or when there is no sentence.
    pub fn average_over_limit(&self) -> Option<usize> {
        if self.word_count <= average_limit() * self.sentence_count {
            return None;
        }
        Some((self.word_count * 10).div_ceil(self.sentence_count))
    }
}
