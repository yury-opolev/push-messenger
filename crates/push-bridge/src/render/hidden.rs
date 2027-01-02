//! What somebody approves, with every hidden character in sight. One that is dropped without a word
//! can change what a command does, and one that turns the direction can change how it reads.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use push_domain::templates::check_value;
use regex::Regex;

use crate::mask::{MASK, mask, mask_named};

/// Parts of an emoji: they are dropped there, as in every other text.
const JOINER: char = '\u{200D}';
const EMOJI_STYLE: char = '\u{FE0F}';
const KEY_CAP: char = '\u{20E3}';
/// Emoji that count as letters.
const LETTERS: [char; 7] = ['ℹ', 'Ⓜ', '🅰', '🅱', '🅾', '🅿', '㊗'];

/// The marks that a program made itself: `<U+200B>`, and a picture such as `␛` for a control.
static MARKS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"<U\+[0-9A-F]{4,6}>|[\x{2400}-\x{2421}]").expect("a valid pattern")
});

/// A text with more characters is not masked and sent, and nobody approves it here. Only its beginning
/// is shown.
pub(crate) const LONGEST: usize = 100_000;
/// More lines than this, or as many spaces in a row as [`GAP`], can push the end out of sight.
const MANY_LINES: usize = 20;
const GAP: usize = 100;

/// A text that somebody approves.
#[derive(Clone)]
pub(crate) struct Approved {
    /// Cleaned and masked, with a mark such as `<U+202E>` for each hidden character.
    pub(crate) text: String,
    /// Characters of it, before anything was hidden.
    pub(crate) length: usize,
    /// How many places are hidden. A command can stand at each of them, so nobody approves a text
    /// with one.
    pub(crate) places: usize,
    /// Its lines, when its end can be out of sight.
    pub(crate) lines: Option<usize>,
}

impl Approved {
    /// The program sent nothing to read.
    pub(crate) fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }

    /// `301 lines and 315 characters`, when its end can be out of sight.
    pub(crate) fn size(&self) -> Option<String> {
        let lines = self.lines?;
        let word = if lines == 1 { "line" } else { "lines" };
        Some(format!("{lines} {word} and {} characters", self.length))
    }
}

/// An empty line counts, as it means something in some texts. So none is left out.
fn lines_out_of_sight(text: &str) -> Option<usize> {
    let lines = text.trim_end().split('\n').count();
    let mut spaces = 0;
    let has_gap = text.trim_end().chars().any(|c| {
        spaces = if c == ' ' { spaces + 1 } else { 0 };
        spaces == GAP
    });
    (lines > MANY_LINES || has_gap).then_some(lines)
}

/// `text` for an approval. What has a mark already gets no other.
pub(crate) fn approved_text(text: &str) -> Approved {
    let length = text.chars().count();
    let marked = match text.char_indices().nth(LONGEST) {
        Some((end, _)) => with_marks(&text[..end]),
        None => with_marks(text),
    };
    let lines = lines_out_of_sight(&marked);
    let shown = mask(&marked);
    let bare = mask(&MARKS.replace_all(&marked, ""));
    let places = |text: &str| text.matches(MASK).count();
    if MARKS.replace_all(&shown, "") == bare {
        return Approved {
            places: places(&shown),
            text: shown,
            length,
            lines,
        };
    }
    // A mark in the name of a secret would show the secret.
    let marks: BTreeSet<&str> = MARKS.find_iter(&marked).map(|mark| mark.as_str()).collect();
    let marks: Vec<_> = marks.into_iter().collect();
    Approved {
        places: places(&bare).max(1),
        text: format!("{bare}\n\n(Hidden characters in it: {}.)", marks.join(", ")),
        length,
        lines,
    }
}

/// The same on one line.
pub(crate) fn approved_line(text: &str) -> Approved {
    let approved = approved_text(text);
    Approved {
        text: approved.text.replace('\n', " "),
        ..approved
    }
}

/// The folder of the session. It is the session's own, and a path can look random.
pub(crate) fn shown_folder(folder: &str) -> String {
    mask_named(&with_marks(folder)).replace('\n', " ")
}

fn with_marks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut before = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let after = chars.peek().copied();
        match c {
            '\n' => out.push(c),
            '\t' => out.push_str("    "),
            c if is_known(c, before, after) => {}
            c if is_hidden(c) => out.push_str(&format!("<U+{:04X}>", u32::from(c))),
            c => out.push(c),
        }
        before = Some(c);
    }
    out
}

/// Whether `c` goes without a mark: a part of a line break or of an emoji, between its neighbours.
fn is_known(c: char, before: Option<char>, after: Option<char>) -> bool {
    match c {
        '\r' => after == Some('\n'),
        EMOJI_STYLE => before.is_some_and(is_symbol) || after == Some(KEY_CAP),
        JOINER => {
            before.is_some_and(|c| is_symbol(c) || c == EMOJI_STYLE) && after.is_some_and(is_symbol)
        }
        _ => false,
    }
}

fn is_hidden(c: char) -> bool {
    check_value(c.encode_utf8(&mut [0; 4]), 1, false).is_err()
}

fn is_symbol(c: char) -> bool {
    let is_letter = c.is_alphanumeric() && !LETTERS.contains(&c);
    !c.is_ascii() && !is_letter && !c.is_whitespace() && !is_hidden(c)
}
