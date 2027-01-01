//! Code fences in Markdown that is cut into several messages.

/// A fenced code block's opening, enough to close it at a page break and open it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Fence {
    indent: usize,
    marker: char,
    len: usize,
    /// The info string's first word, a hint only.
    info: String,
}

/// Fences longer or more indented than this are left alone at page breaks.
const MAX_FENCE: usize = 12;
/// Characters of an info string kept when a fence opens again.
const FENCE_INFO: usize = 20;

impl Fence {
    pub(super) fn opening(&self) -> String {
        format!("{}{}", self.closing(), self.info)
    }

    pub(super) fn closing(&self) -> String {
        format!(
            "{}{}",
            " ".repeat(self.indent),
            self.marker.to_string().repeat(self.len)
        )
    }
}

/// The code fence still open after `text`, which follows text ending inside `open` (or in
/// none). Best effort, after CommonMark: a line of three or more backticks or tildes opens
/// a fence (a backtick fence's info has no backtick), and a line of at least as many of
/// the same character and nothing else closes it. Fences inside block quotes are not
/// seen. With `at_line_start` false, `text` begins in the middle of a line, which is
/// skipped.
pub(super) fn fence_after(
    mut open: Option<Fence>,
    text: &str,
    at_line_start: bool,
) -> Option<Fence> {
    let mut lines = text.split('\n');
    if !at_line_start {
        lines.next();
    }
    for line in lines {
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        let marker = match trimmed.chars().next() {
            Some(c @ ('`' | '~')) => c,
            _ => continue,
        };
        let len = trimmed.chars().take_while(|&c| c == marker).count();
        if len < 3 {
            continue;
        }
        let rest = &trimmed[len..];
        match &open {
            Some(fence) => {
                if marker == fence.marker && len >= fence.len && rest.trim().is_empty() {
                    open = None;
                }
            }
            None => {
                let backtick_info = marker == '`' && rest.contains('`');
                if backtick_info || len > MAX_FENCE || indent > MAX_FENCE {
                    continue;
                }
                let info = rest
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(FENCE_INFO)
                    .collect();
                open = Some(Fence {
                    indent,
                    marker,
                    len,
                    info,
                });
            }
        }
    }
    open
}
