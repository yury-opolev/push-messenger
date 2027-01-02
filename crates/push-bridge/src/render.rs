//! Text, thinking and steps as `agent.reply@1` RICH bodies (`agent.reply@2` when the text is
//! Markdown), masked and in pages of 4,000 characters.

use std::time::Duration;

use push_domain::templates::{MAX_RICH_BYTES, check_value};
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use crate::backend::TextFormat;
use crate::mask::{cap, mask, masked, masked_line};

mod fence;
pub(crate) mod hidden;
mod markdown;
pub(crate) mod parts;
pub(crate) mod passage;

use passage::Passage;

/// Edits of a reply are at least this far apart.
pub const EDIT_INTERVAL: Duration = Duration::from_secs(2);
/// Characters of text per reply.
pub const TEXT_PAGE: usize = 4_000;
/// Characters of thinking shown: the latest ones.
pub const THINKING_TAIL: usize = 4_000;
/// Steps per reply.
pub const MAX_STEPS: usize = 50;
/// Characters per step label.
pub const STEP_LABEL: usize = 80;

/// Characters of a reply's title.
const TITLE: usize = 120;
/// Characters of a RICH body's fallback.
const FALLBACK: usize = 2_000;
/// A page break looks this far back for a line break or a space.
const BREAK_WINDOW: usize = 200;
/// What an empty text shows.
const EMPTY: &str = "…";

/// `agent.reply@1` bodies for `text` (masked, then split into pages of [`TEXT_PAGE`]
/// characters), each titled `title`. Always at least one.
pub fn reply_bodies(title: Option<&str>, text: &str) -> Vec<String> {
    formatted_bodies(title, text, TextFormat::Plain)
}

/// [`reply_bodies`] for text in `format`: Markdown pages as a turn's do (`agent.reply@2`,
/// fences closed and opened again across pages).
pub fn formatted_bodies(title: Option<&str>, text: &str, format: TextFormat) -> Vec<String> {
    if format == TextFormat::Markdown {
        return markdown_bodies(title, text);
    }
    let title = title
        .map(|title| shown_line(title, TITLE))
        .filter(|title| !title.trim().is_empty());
    pages(&mask(&clean(text, true)))
        .iter()
        .map(|page| reply_body(title.as_deref(), page, None, &[]))
        .collect()
}

fn markdown_bodies(title: Option<&str>, text: &str) -> Vec<String> {
    let title = title.map(|title| shown_line(title, TITLE));
    let title = title.as_deref().filter(|title| !title.trim().is_empty());
    let mut passage = Passage::new(TextFormat::Markdown, Instant::now());
    passage.push(text, Instant::now());
    let mut bodies = Vec::new();
    while let Some(end) = passage.page_end(passage.len()) {
        let rest = passage.split_off(end);
        bodies.push(reply_body_in(title, &passage.words(end), None, &[]));
        passage = rest;
    }
    if bodies.is_empty() || !passage.is_blank(passage.len()) {
        let words = passage.words(passage.len());
        bodies.push(reply_body_in(title, &words, None, &[]));
    }
    bodies
}

/// `text` (already masked) in pages of at most [`TEXT_PAGE`] characters; at least one.
pub(crate) fn pages(text: &str) -> Vec<String> {
    let mut rest: &[char] = &text.chars().collect::<Vec<_>>();
    let mut pages = Vec::new();
    loop {
        let at = page_break(rest, TEXT_PAGE);
        pages.push(rest[..at].iter().collect());
        rest = &rest[at..];
        if rest.is_empty() {
            return pages;
        }
    }
}

/// Where a page of at most `size` characters ends: after the last line break in its final
/// [`BREAK_WINDOW`] characters, else after the last space there, else at `size`.
fn page_break(text: &[char], size: usize) -> usize {
    if text.len() <= size {
        return text.len();
    }
    let window = &text[size - BREAK_WINDOW.min(size)..size];
    let after = |c: char| window.iter().rposition(|&x| x == c);
    match after('\n').or_else(|| after(' ')) {
        Some(i) => size - window.len() + i + 1,
        None => size,
    }
}

/// The text of a message.
pub(crate) struct Words {
    /// As it was written.
    typed: String,
    /// As Markdown that the server takes; `None`: it is shown as typed.
    markdown: Option<String>,
}

impl Words {
    fn text(&self) -> &str {
        self.markdown.as_ref().unwrap_or(&self.typed)
    }
}

/// An `agent.reply@1` body of `text`, which is no Markdown.
pub(crate) fn reply_body(
    title: Option<&str>,
    text: &str,
    thinking: Option<&str>,
    steps: &[Value],
) -> String {
    let words = Words {
        typed: text.to_owned(),
        markdown: None,
    };
    reply_body_in(title, &words, thinking, steps)
}

/// An `agent.reply@2` body for Markdown, whose fallback is the text without its markers, else an
/// `agent.reply@1` body. When it would pass the RICH size limit, the thinking goes first, then
/// most of the fallback, then the oldest steps.
pub(crate) fn reply_body_in(
    title: Option<&str>,
    words: &Words,
    thinking: Option<&str>,
    steps: &[Value],
) -> String {
    let text = words.text();
    let text = if text.trim().is_empty() { EMPTY } else { text };
    let (tpl, plain) = match words.markdown {
        Some(_) => ("agent.reply@2", without_markers(&words.typed)),
        None => ("agent.reply@1", text.to_owned()),
    };
    let mut thinking = thinking;
    let mut fallback = cap(&plain, FALLBACK);
    let mut steps = steps;
    loop {
        let mut params = Map::new();
        if let Some(title) = title {
            params.insert("title".into(), json!(title));
        }
        params.insert("text".into(), json!(text));
        if let Some(thinking) = thinking {
            params.insert("thinking".into(), json!(thinking));
        }
        if !steps.is_empty() {
            params.insert("steps".into(), json!(steps));
        }
        let body = rich_body(tpl, params, &fallback);
        if body.len() <= MAX_RICH_BYTES {
            return body;
        }
        if thinking.is_some() {
            thinking = None;
        } else if fallback.chars().count() > 200 {
            fallback = cap(&plain, 200);
        } else if !steps.is_empty() {
            steps = &steps[steps.len().div_ceil(2)..];
        } else {
            return body;
        }
    }
}

/// Markdown as plain text, best effort: without fence lines and without `**`, `__`, `~~`
/// and backticks.
fn without_markers(text: &str) -> String {
    let mut lines = Vec::new();
    for line in text.split('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            continue;
        }
        lines.push(
            line.replace("**", "")
                .replace("__", "")
                .replace("~~", "")
                .replace('`', ""),
        );
    }
    lines.join("\n")
}

/// `{"tpl": …, "params": …, "fallback": …}`.
pub(crate) fn rich_body(tpl: &str, params: Map<String, Value>, fallback: &str) -> String {
    let fallback = if fallback.trim().is_empty() {
        EMPTY
    } else {
        fallback
    };
    json!({"tpl": tpl, "params": params, "fallback": fallback}).to_string()
}

/// Only characters a body's string value may hold: line breaks become `\n` (or a space on
/// one line), tabs four spaces, and other control and invisible characters go.
pub(crate) fn clean(text: &str, multiline: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut buffer = [0u8; 4];
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(if multiline { '\n' } else { ' ' });
            }
            '\n' | '\u{2028}' | '\u{2029}' => out.push(if multiline { '\n' } else { ' ' }),
            '\t' => out.push_str("    "),
            c if check_value(c.encode_utf8(&mut buffer), 1, false).is_ok() => out.push(c),
            _ => {}
        }
    }
    out
}

/// Cleaned, masked and capped multi-line text.
pub(crate) fn shown(text: &str, max: usize) -> String {
    masked(&clean(text, true), max)
}

/// Cleaned, masked and capped single-line text.
pub(crate) fn shown_line(text: &str, max: usize) -> String {
    masked_line(&clean(text, false), max)
}

/// `3 steps`, `1 step, 1 failed`.
pub(crate) fn step_count(steps: usize, failed: usize) -> String {
    let word = if steps == 1 { "step" } else { "steps" };
    match failed {
        0 => format!("{steps} {word}"),
        _ => format!("{steps} {word}, {failed} failed"),
    }
}

/// `1.2 s`, `2 min 5 s`, `1 h 3 min`.
pub(crate) fn duration(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs < 60 {
        let tenths = elapsed.as_millis() / 100;
        format!("{}.{} s", tenths / 10, tenths % 10)
    } else if secs < 3600 {
        match secs % 60 {
            0 => format!("{} min", secs / 60),
            s => format!("{} min {s} s", secs / 60),
        }
    } else {
        format!("{} h {} min", secs / 3600, secs % 3600 / 60)
    }
}

#[cfg(test)]
pub(crate) mod tests;
