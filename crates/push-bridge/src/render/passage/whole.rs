//! Where Markdown can be cut: between the rows of a table and the lines of a code block, and not
//! below a heading. Best effort: tables and code inside a list or a quote are not seen.

use std::ops::Range;

use super::super::fence::{Fence, fence_after};

/// What the text goes on with.
pub(super) struct Begin {
    pub(super) fence: Option<Fence>,
    pub(super) is_at_line_start: bool,
    pub(super) is_in_table: bool,
}

/// A table or a code block that is open.
struct Open {
    start: usize,
    /// Where its first row or line begins.
    body: usize,
    /// It has a whole row or line.
    has_line: bool,
}

/// What a text is made of, up to its end.
pub(super) struct Whole {
    end: usize,
    /// Where the last line begins, when it is not complete.
    tail: usize,
    last: String,
    fence: Option<Fence>,
    code: Option<Open>,
    table: Option<Open>,
    /// The line before, when it can be the header of a table.
    header: Option<usize>,
    /// The last heading, as long as only blank lines follow.
    heading: Option<usize>,
}

impl Whole {
    pub(super) fn of(chars: &[char], begin: Begin) -> Self {
        let open = || Open {
            start: 0,
            body: 0,
            has_line: false,
        };
        let mut whole = Self {
            end: chars.len(),
            tail: 0,
            last: String::new(),
            code: begin.fence.is_some().then(open),
            table: begin.is_in_table.then(open),
            fence: begin.fence,
            header: None,
            heading: None,
        };
        let mut is_at_start = begin.is_at_line_start;
        for line in chars.split_inclusive(|c| *c == '\n') {
            let text: String = line.iter().collect();
            if !text.ends_with('\n') {
                whole.last = text;
                break;
            }
            whole.line(text.trim_end(), line.len(), is_at_start);
            whole.tail += line.len();
            is_at_start = true;
        }
        whole
    }

    /// Takes a complete line of `len` characters that begins at `tail`.
    fn line(&mut self, line: &str, len: usize, is_at_start: bool) {
        let was_open = self.fence.is_some();
        self.fence = fence_after(self.fence.take(), line, is_at_start);
        match (&mut self.code, &self.fence) {
            (Some(code), Some(_)) => return code.has_line = true,
            (None, Some(_)) => {
                self.code = Some(self.opens(self.tail, len));
                self.table = None;
                return;
            }
            _ => self.code = None,
        }
        if was_open {
            (self.header, self.heading) = (None, None);
        } else if line.is_empty() {
            (self.table, self.header) = (None, None);
        } else {
            self.text_line(line, len);
        }
    }

    fn text_line(&mut self, line: &str, len: usize) {
        if let Some(table) = self.table.as_mut().filter(|_| is_row(line)) {
            table.has_line = true;
            self.heading = None;
            return;
        }
        self.table = None;
        if let Some(header) = self.header.take().filter(|_| is_separator(line)) {
            self.table = Some(self.opens(header, len));
            return;
        }
        self.header = is_row(line).then_some(self.tail);
        if is_heading(line) {
            self.heading = Some(self.tail);
        } else if self.header.is_none() {
            self.heading = None;
        }
    }

    fn opens(&self, start: usize, len: usize) -> Open {
        Open {
            start,
            body: self.tail + len,
            has_line: false,
        }
    }

    /// Where the text can end.
    pub(super) fn end(&self) -> usize {
        let open = self.code.as_ref().or(self.table.as_ref());
        let end = match open {
            Some(open) if open.has_line => return self.tail,
            Some(open) => open.start,
            None => self.text_end(),
        };
        // A heading goes with what follows it.
        let is_lone = self.last.trim().is_empty() || end < self.end;
        self.heading.filter(|_| is_lone).unwrap_or(end)
    }

    fn text_end(&self) -> usize {
        let last = self.last.trim_start();
        let header = self.header.filter(|_| is_part_of_separator(last));
        if let Some(header) = header {
            return header;
        }
        let begins_more =
            last.starts_with('|') || last.starts_with("``") || last.starts_with("~~~");
        if begins_more || (last.starts_with('#') && is_heading(last)) {
            self.tail
        } else {
            self.end
        }
    }

    /// The header of the table that is open and has a row: none of these characters when the table
    /// began above.
    pub(super) fn header(&self) -> Option<Range<usize>> {
        let table = self.table.as_ref()?;
        table.has_line.then_some(table.start..table.body)
    }
}

/// Whether `line` can be a row of a table.
pub(super) fn is_row(line: &str) -> bool {
    line.contains('|')
}

/// `|---|:-:|`
fn is_separator(line: &str) -> bool {
    is_part_of_separator(line) && line.contains('-') && line.contains('|')
}

fn is_part_of_separator(line: &str) -> bool {
    line.chars().all(|c| "|:- ".contains(c))
}

fn is_heading(line: &str) -> bool {
    let text = line.trim_start_matches('#');
    let level = line.len() - text.len();
    (1..=6).contains(&level) && (text.is_empty() || text.starts_with(' '))
}
