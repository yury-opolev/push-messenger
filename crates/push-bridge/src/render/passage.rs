//! The text of a message while it grows, and where it may be cut.

use tokio::time::Instant;

use super::fence::{Fence, fence_after};
use super::markdown::acceptable;
use super::{EDIT_INTERVAL, TEXT_PAGE, Words, clean};
use crate::backend::TextFormat;
use crate::mask::mask;

mod whole;

use whole::{Begin, Whole};

/// A page break looks this far back for a line break or a space.
const BREAK_WINDOW: usize = 200;
/// Page breaks a text tries before it takes one that is not clean.
const MAX_BREAK_TRIES: usize = 64;
/// The first line of a key is `-----BEGIN … KEY-----`.
const KEY_MARK: &str = "-----";
const KEY_WORD: &str = "BEGIN";
/// From here on, scripts write words without spaces between them.
const FIRST_WITHOUT_SPACES: char = '\u{2E80}';

/// A stretch of text, cleaned and not masked. Every part of it is shown masked and, in Markdown,
/// with whole code fences.
#[derive(Clone)]
pub(crate) struct Passage {
    chars: Vec<char>,
    is_markdown: bool,
    /// The code fence that is open where it begins.
    fence: Option<Fence>,
    is_at_line_start: bool,
    /// The header of the table that goes on here, when the cut was between two rows of it.
    table: Option<String>,
    /// The end of the text above: a secret can go on in this one.
    above: String,
    /// The last delta ended with `\r`: its `\n` may follow.
    has_return: bool,
    grew: Option<Instant>,
    begun: Instant,
}

impl Passage {
    pub(crate) fn new(format: TextFormat, now: Instant) -> Self {
        Self {
            chars: Vec::new(),
            is_markdown: format == TextFormat::Markdown,
            fence: None,
            is_at_line_start: true,
            table: None,
            above: String::new(),
            has_return: false,
            grew: None,
            begun: now,
        }
    }

    pub(crate) fn push(&mut self, delta: &str, now: Instant) {
        let joined = if std::mem::take(&mut self.has_return) {
            format!("\r{delta}")
        } else {
            delta.to_owned()
        };
        let whole = joined.strip_suffix('\r');
        self.has_return = whole.is_some();
        let cleaned = clean(whole.unwrap_or(&joined), true);
        self.chars.extend(cleaned.chars());
        self.grew = Some(now);
    }

    pub(crate) fn len(&self) -> usize {
        self.chars.len()
    }

    /// Nothing in its first `len` characters can be read: there is none, or they are the rest of a
    /// secret that is hidden above.
    pub(crate) fn is_blank(&self, len: usize) -> bool {
        let raw = string(&self.chars[..len]);
        let is_hidden = || {
            let (_, text) = self.parts(&raw);
            text.trim().is_empty()
        };
        raw.trim().is_empty() || (self.goes_on() && is_hidden())
    }

    /// Its first `len` characters as the body of a message has them.
    pub(crate) fn words(&self, len: usize) -> Words {
        let typed = self.shown(len);
        let markdown = self.is_markdown.then(|| acceptable(&typed)).flatten();
        Words { typed, markdown }
    }

    /// Its first `len` characters as they are shown.
    fn shown(&self, len: usize) -> String {
        let raw = string(&self.chars[..len]);
        let (head, text) = self.parts(&raw);
        self.closed(head + &text, &raw)
    }

    /// Something stands above it.
    fn goes_on(&self) -> bool {
        self.fence.is_some() || !self.above.is_empty()
    }

    /// What is repeated above `raw`, so that it reads as it did, and `raw` itself.
    fn parts(&self, raw: &str) -> (String, String) {
        let text = self.masked(raw);
        let first = raw.lines().next().unwrap_or_default();
        if let Some(fence) = &self.fence {
            let is_over = self.is_at_line_start
                && fence_after(Some(fence.clone()), first, true).is_none()
                && text.starts_with(first);
            if is_over {
                // All of the code stands above.
                let text = text[first.len()..].trim_start_matches('\n');
                return (String::new(), text.to_owned());
            }
            return (format!("{}\n", fence.opening()), text);
        }
        let header = self.table.as_ref();
        let header = header.filter(|_| self.is_at_line_start && whole::is_row(first));
        (header.map(|header| mask(header)).unwrap_or_default(), text)
    }

    /// `text` with the end of the fence that is still open after `raw`.
    fn closed(&self, mut text: String, raw: &str) -> String {
        let Some(fence) = self.fence_after(raw) else {
            return text;
        };
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text + &fence.closing()
    }

    fn fence_after(&self, raw: &str) -> Option<Fence> {
        let open = self.fence.clone().filter(|_| self.is_markdown);
        self.is_markdown
            .then(|| fence_after(open, raw, self.is_at_line_start))?
    }

    /// What its first `end` characters are made of.
    fn whole(&self, end: usize) -> Whole {
        let begin = Begin {
            fence: self.fence.clone(),
            is_at_line_start: self.is_at_line_start,
            is_in_table: self.table.is_some(),
        };
        Whole::of(&self.chars[..end], begin)
    }

    /// Where the last whole row, line of code or word ends that begins before `end`.
    fn whole_end(&self, end: usize) -> usize {
        if self.is_markdown {
            self.whole(end).end()
        } else {
            end
        }
    }

    fn masked(&self, raw: &str) -> String {
        if self.above.is_empty() {
            return mask(raw);
        }
        let (whole, above) = (mask(&format!("{}{raw}", self.above)), mask(&self.above));
        // Where the cut went through a secret, the two differ from its begin on: it is hidden here
        // as a whole.
        let pairs = whole.char_indices().zip(above.chars());
        let same = pairs.take_while(|((_, whole), above)| whole == above);
        let same = same.last().map_or(0, |((at, c), _)| at + c.len_utf8());
        whole[same..].to_owned()
    }

    /// It began a while ago.
    pub(crate) fn is_slow(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.begun) >= 2 * EDIT_INTERVAL
    }

    /// Where the text can be read so far, at least `from`: after its last whole word, or all of it
    /// once it stopped growing. A row of a table, a line of code and a heading wait for their end:
    /// the text can be cut wherever it was read.
    pub(crate) fn readable(&self, from: usize, now: Instant) -> usize {
        let is_still = |grew: Instant| now.saturating_duration_since(grew) >= EDIT_INTERVAL / 4;
        let ends_word = |c: &char| c.is_whitespace() || *c >= FIRST_WITHOUT_SPACES;
        let end = match self.grew.is_some_and(is_still) {
            true => self.len(),
            false => self
                .chars
                .iter()
                .rposition(ends_word)
                .map_or(0, |last| last + 1),
        };
        self.whole_end(self.before_key(end)).max(from)
    }

    /// `end`, or where the first line of a key begins that is not complete there.
    fn before_key(&self, end: usize) -> usize {
        let line = self.chars[..end].iter().rposition(|c| *c == '\n');
        let line = line.map_or(0, |at| at + 1);
        let text = string(&self.chars[line..end]);
        let Some((before, rest)) = text.split_once(KEY_MARK) else {
            return end;
        };
        let is_begun = match rest.strip_prefix(KEY_WORD) {
            Some(name) => !name.contains(KEY_MARK),
            None => KEY_WORD.starts_with(rest),
        };
        if is_begun {
            line + before.chars().count()
        } else {
            end
        }
    }

    /// Where its first page ends, when its first `len` characters do not fit one.
    pub(crate) fn page_end(&self, len: usize) -> Option<usize> {
        let count = |at: usize| self.words(at).text().chars().count();
        let is_whole = |at: usize| self.whole_end(at) == at;
        (count(len) > TEXT_PAGE).then(|| raw_page_break(&self.chars, &count, &is_whole))
    }

    /// Ends after `at` characters; what follows becomes a passage of its own.
    pub(crate) fn split_off(&mut self, at: usize) -> Self {
        let above = tail(self.above.clone() + &string(&self.chars[..at]));
        let table = self.table_at(at);
        let rest = self.chars.split_off(at);
        let raw = string(&self.chars);
        let last = self.chars.last();
        Self {
            chars: rest,
            is_markdown: self.is_markdown,
            fence: self.fence_after(&raw),
            is_at_line_start: last.map_or(self.is_at_line_start, |last| *last == '\n'),
            table,
            above,
            has_return: std::mem::take(&mut self.has_return),
            grew: self.grew,
            begun: self.begun,
        }
    }

    /// The header of the table that the text is in after `at` characters.
    fn table_at(&self, at: usize) -> Option<String> {
        let header = self.whole(at).header().filter(|_| self.is_markdown)?;
        if header.is_empty() {
            return self.table.clone();
        }
        Some(string(&self.chars[header]))
    }

    /// As [`Self::split_off`], at a place that the text did not choose: a message came in between.
    pub(crate) fn interrupt(&mut self, at: usize) -> Self {
        let mut rest = self.split_off(at);
        rest.trim_start();
        rest
    }

    /// A new message begins with a word, or in a code block with a line.
    fn trim_start(&mut self) {
        let is_gap = |c: &&char| match self.fence {
            Some(_) => **c == '\n',
            None => c.is_whitespace(),
        };
        let gaps = self.chars.iter().take_while(is_gap).count();
        let gaps = if self.fence.is_some() {
            gaps.min(1)
        } else {
            gaps
        };
        if gaps == 0 || (self.fence.is_some() && self.is_at_line_start) {
            return;
        }
        let gap = string(&self.chars[..gaps]);
        self.above.push_str(&gap);
        self.chars.drain(..gaps);
        if gap.contains('\n') {
            self.is_at_line_start = true;
            self.table = None;
        }
    }
}

/// The end of `text`, enough to see what of it is a secret: a page, or all of a key that did not
/// end.
fn tail(mut text: String) -> String {
    let key = text.rfind("-----BEGIN");
    let key = key.filter(|&at| !text[at..].contains("-----END"));
    let page = text.char_indices().rev().nth(TEXT_PAGE);
    let page = page.map_or(0, |(at, _)| at);
    text.split_off(key.map_or(page, |key| key.min(page)))
}

/// Where a full page of the raw (cleaned, unmasked) text `rest` ends; `rest` as it is shown is
/// longer than a page.
///
/// The page ends as far down as it fits ([`fitting`]): after a line break in its last
/// [`BREAK_WINDOW`] characters, else after a space there, else after any whitespace further up. Of
/// these (at most [`MAX_BREAK_TRIES`]), the first where
/// - the page fits (a mask can be longer than what it hides, as in `pwd=x`);
/// - something other than whitespace follows (so a `password: ` or `Bearer ` ending the
///   page already shows its value), and no secret pattern spans the cut: masking both
///   sides apart gives what masking them together gives;
/// - the page holds no `-----BEGIN` without its `-----END` (a key block still arriving).
///
/// When none passes, the latest whitespace, and in a run without any the last character that fits.
/// A secret that is cut there stays hidden on both pages: the next one knows the text above.
///
/// `len(at)` is how many characters the page cut at `at` shows: masked, and in Markdown escaped and
/// with the fence lines around it.
/// `is_whole(at)`: it cuts no row of a table and no line of code, as long as there is such a place.
fn raw_page_break(
    rest: &[char],
    len: &dyn Fn(usize) -> usize,
    is_whole: &dyn Fn(usize) -> bool,
) -> usize {
    let size = fitting(TEXT_PAGE.min(rest.len()), len);
    let window = size - BREAK_WINDOW.min(size);
    let newlines = (window + 1..=size).rev().filter(|&at| rest[at - 1] == '\n');
    let spaces = (window + 1..=size)
        .rev()
        .filter(|&at| rest[at - 1] != '\n' && rest[at - 1].is_whitespace());
    let earlier = (1..=window)
        .rev()
        .filter(|&at| rest[at - 1].is_whitespace());
    let breaks: Vec<usize> = newlines.chain(spaces).chain(earlier).collect();
    let (whole, broken): (Vec<usize>, Vec<usize>) =
        breaks.into_iter().partition(|&at| is_whole(at));
    let breaks = if whole.is_empty() { broken } else { whole };
    let mut breaks = breaks.into_iter().take(MAX_BREAK_TRIES);
    let mut breaks = breaks.by_ref().filter(|&at| fits(len(at)));
    let Some(latest) = breaks.next() else {
        return size;
    };
    std::iter::once(latest)
        .chain(breaks)
        .find(|&at| clean_cut(rest, at))
        .unwrap_or(latest)
}

fn fits(len: usize) -> bool {
    len <= TEXT_PAGE
}

/// About the most characters that fit a page, at most `at`.
fn fitting(mut at: usize, len: &dyn Fn(usize) -> usize) -> usize {
    loop {
        let shown = len(at);
        if fits(shown) || at <= 1 {
            return at;
        }
        at = (at * TEXT_PAGE / shown).clamp(1, at - 1);
    }
}

/// No secret spans a cut of `rest` at `at`, as far as the text so far shows.
fn clean_cut(rest: &[char], at: usize) -> bool {
    let page = string(&rest[..at]);
    let next = string(&rest[at..rest.len().min(at + TEXT_PAGE)]);
    if next.trim().is_empty() {
        return false;
    }
    if let Some(begin) = page.rfind("-----BEGIN")
        && !page[begin..].contains("-----END")
    {
        return false;
    }
    mask(&format!("{page}{next}")) == mask(&page) + &mask(&next)
}

fn string(chars: &[char]) -> String {
    chars.iter().collect()
}

#[cfg(test)]
mod tests;
