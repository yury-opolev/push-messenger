//! Markdown that the server takes. It refuses a text for one piece in it: raw HTML, an image, a
//! footnote, a link that is not on the web, and what is nested too deep or too large. Such a piece
//! is escaped, so that it reads as typed, and the rest stays formatted.

use std::ops::Range;

use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};
use push_domain::templates::check_markdown;

/// An escaped piece can show another one inside it. That many times it is looked at again.
const MAX_PASSES: usize = 12;
/// As the server's limits.
const MAX_LIST_DEPTH: usize = 4;
const MAX_QUOTE_DEPTH: usize = 3;
const MAX_TABLE_COLUMNS: usize = 20;
const MAX_TABLE_ROWS: usize = 200;
/// The characters that can begin or end something in a line.
const MARKS: &str = "\\`*_[]<>!~|&";
/// HTML that goes on over blank lines until its end comes.
const OPEN_ENDED: [(&str, &str); 8] = [
    ("<!--", "-->"),
    ("<?", "?>"),
    ("<![cdata[", "]]>"),
    ("<!", ">"),
    ("<pre", "</pre>"),
    ("<script", "</script>"),
    ("<style", "</style>"),
    ("<textarea", "</textarea>"),
];

/// `text` as the server takes it; `None`: there is no such form.
pub(super) fn acceptable(text: &str) -> Option<String> {
    let mut text = text.to_owned();
    for _ in 0..MAX_PASSES {
        if check_markdown(&text).is_ok() {
            return Some(text);
        }
        text = Pass::over(&text)?;
    }
    check_markdown(&text).is_ok().then_some(text)
}

/// A place in the text and what stands there instead.
type Change = (Range<usize>, String);

/// A link that is still open.
struct Link {
    start: usize,
    /// The end of what it shows, as far as it was read.
    shown_end: usize,
    target: Option<Target>,
}

/// Where a link leads that the server refuses.
struct Target {
    url: String,
    is_inline: bool,
}

/// One look at the text.
struct Pass<'text> {
    text: &'text str,
    changes: Vec<Change>,
    links: Vec<Link>,
    lists: usize,
    quotes: usize,
    /// The HTML before is a line of the same block, which ends here.
    html_end: Option<usize>,
    /// What begins before this is changed already.
    done: usize,
}

impl<'text> Pass<'text> {
    /// The text with its refused pieces escaped; `None`: none was found.
    fn over(text: &'text str) -> Option<String> {
        let mut pass = Self {
            text,
            changes: Vec::new(),
            links: Vec::new(),
            lists: 0,
            quotes: 0,
            html_end: None,
            done: 0,
        };
        let options =
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_FOOTNOTES;
        let parser = Parser::new_ext(text, options);
        let definitions: Vec<(Range<usize>, String)> = parser
            .reference_definitions()
            .iter()
            .map(|(_, definition)| (definition.span.clone(), definition.dest.to_string()))
            .filter(|(_, url)| !is_web(url))
            .collect();
        for (place, _) in definitions {
            pass.changes.push(pass.escaped(place));
        }
        for (event, place) in parser.into_offset_iter() {
            pass.look_at(event, place);
        }
        pass.apply()
    }

    fn look_at(&mut self, event: Event<'_>, place: Range<usize>) {
        if let Some(link) = self.links.last_mut()
            && !matches!(event, Event::End(TagEnd::Link))
        {
            link.shown_end = link.shown_end.max(place.end);
        }
        match event {
            Event::Start(tag) => self.start(tag, place),
            Event::End(TagEnd::List(_)) => self.lists -= 1,
            Event::End(TagEnd::BlockQuote(_)) => self.quotes -= 1,
            Event::End(TagEnd::Link) => self.end_link(place),
            Event::Html(_) => self.html_line(place),
            Event::InlineHtml(_) | Event::FootnoteReference(_) => self.escape(place),
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>, place: Range<usize>) {
        match tag {
            Tag::List(_) => self.lists += 1,
            Tag::Item if self.lists > MAX_LIST_DEPTH => self.deep_item(place.start),
            Tag::BlockQuote(_) => self.start_quote(place),
            Tag::HtmlBlock => self.html_block(place),
            Tag::Image {
                link_type,
                dest_url,
                ..
            } => self.image(link_type, &dest_url, place),
            Tag::FootnoteDefinition(_) => self.change(place.start..place.start + 1, "\\["),
            Tag::Table(columns) => self.table(columns.len(), place),
            Tag::Link {
                link_type,
                dest_url,
                ..
            } => self.start_link(link_type, &dest_url, place),
            _ => {}
        }
    }

    /// A definition shows nothing, so an image that uses one says where it is.
    fn image(&mut self, kind: LinkType, url: &str, place: Range<usize>) {
        let (place, mut text) = self.escaped(place);
        if kind != LinkType::Inline {
            text.push_str(&format!(" ({})", literal(url)));
        }
        self.change(place, &text);
    }

    fn start_link(&mut self, kind: LinkType, url: &str, place: Range<usize>) {
        let is_plain = matches!(kind, LinkType::Autolink | LinkType::Email);
        let is_refused = kind == LinkType::Email || !is_web(url);
        if is_plain && is_refused {
            self.escape(place.clone());
        }
        let target = (is_refused && !is_plain).then(|| Target {
            url: url.to_owned(),
            is_inline: kind == LinkType::Inline,
        });
        self.links.push(Link {
            start: place.start,
            shown_end: place.start,
            target,
        });
    }

    /// The link becomes its text, and where it leads in brackets.
    fn end_link(&mut self, place: Range<usize>) {
        let Some(link) = self.links.pop() else {
            return;
        };
        let Some(target) = link.target else {
            return;
        };
        let close = self.text[link.shown_end..place.end].find(']');
        let Some(close) = close.filter(|_| link.shown_end > link.start) else {
            return self.escape(place);
        };
        let tail = link.shown_end + close;
        let leads = match target.is_inline {
            true => literal(&self.text[tail + 1..place.end]),
            false => format!("({})", literal(&target.url)),
        };
        self.change(link.start..link.start + 1, "");
        self.changes.push((tail..place.end, format!(" {leads}")));
    }

    /// An item that is nested too deep is a line of the item it stands in.
    fn deep_item(&mut self, start: usize) {
        let mark = self.text[start..].find(|c: char| !c.is_ascii_digit());
        let mark = start + mark.unwrap_or(0);
        self.change(mark..mark, "\\");
        self.break_before(start);
    }

    /// The marks of a quote that is too deep are escaped, in each line of it.
    fn start_quote(&mut self, place: Range<usize>) {
        self.quotes += 1;
        if self.quotes != MAX_QUOTE_DEPTH + 1 {
            return;
        }
        let begin = self.text[..place.start].rfind('\n').map_or(0, |at| at + 1);
        let mut line_start = begin;
        for line in self.text[begin..place.end].split_inclusive('\n') {
            let marks = line.char_indices().take_while(|(_, c)| " >".contains(*c));
            let marks = marks.filter(|(_, c)| *c == '>').skip(MAX_QUOTE_DEPTH);
            let deep: Vec<usize> = marks.map(|(at, _)| line_start + at).collect();
            for at in deep {
                self.change(at..at, "\\");
            }
            line_start += line.len();
        }
    }

    /// HTML without its end would take all that follows: only its first mark is escaped then.
    fn html_block(&mut self, place: Range<usize>) {
        let html = self.text[place.clone()].trim_start().to_ascii_lowercase();
        let open_ended = OPEN_ENDED.iter().find(|(start, _)| html.starts_with(start));
        let is_open = open_ended.is_some_and(|(_, end)| !html.contains(end));
        if is_open && let Some(at) = self.text[place.clone()].find('<') {
            let at = place.start + at;
            self.change(at..at, "\\");
            self.done = place.end;
        }
    }

    fn html_line(&mut self, place: Range<usize>) {
        let between = self
            .html_end
            .and_then(|end| self.text.get(end..place.start));
        if between.is_some_and(|between| !between.contains('\n')) {
            self.break_before(place.start);
        }
        self.html_end = Some(place.end);
        let line = self.text[place.clone()].trim_start_matches([' ', '\t']);
        let start = place.end - line.len();
        self.change(place.start..start, "");
        let end = start + line.trim_end_matches(['\n', '\r']).len();
        let line = literal_line(&self.text[start..end]);
        self.change(start..end, &line);
    }

    /// A table that is too large shows its lines.
    fn table(&mut self, columns: usize, place: Range<usize>) {
        let rows = self.text[place.clone()].trim_end().lines().count();
        if columns <= MAX_TABLE_COLUMNS && rows <= MAX_TABLE_ROWS + 2 {
            return;
        }
        let bytes = self.text.as_bytes();
        for at in place.clone() {
            let is_escaped = at > 0 && bytes[at - 1] == b'\\';
            if bytes[at] == b'|' && !is_escaped {
                self.change(at..at, "\\");
            }
            if at > place.start && bytes[at - 1] == b'\n' {
                self.break_before(at);
            }
        }
    }

    /// The line that begins at or before `at` begins on a line of its own for the reader too.
    fn break_before(&mut self, at: usize) {
        let Some(end) = self.text[..at].rfind('\n') else {
            return;
        };
        let line = self.text[..end].rsplit('\n').next().unwrap_or_default();
        if !line.trim().is_empty() {
            self.changes.push((end..end, "  ".to_owned()));
        }
    }

    fn escape(&mut self, place: Range<usize>) {
        let (place, text) = self.escaped(place);
        self.change(place, &text);
    }

    fn escaped(&self, place: Range<usize>) -> Change {
        let text = literal(&self.text[place.clone()]);
        (place, text)
    }

    fn change(&mut self, place: Range<usize>, text: &str) {
        if place.start >= self.done {
            self.changes.push((place, text.to_owned()));
        }
    }

    /// Pieces can lie in each other. The outer one is changed, and the next look finds the inner.
    fn apply(mut self) -> Option<String> {
        self.changes
            .sort_by_key(|(place, _)| (place.start, place.end));
        let mut changed = String::with_capacity(self.text.len());
        let mut at = 0;
        for (place, text) in &self.changes {
            if place.start < at {
                continue;
            }
            changed.push_str(&self.text[at..place.start]);
            changed.push_str(text);
            at = place.end;
        }
        changed.push_str(&self.text[at..]);
        (changed != self.text).then_some(changed)
    }
}

/// The server's rule is the only one: a link with this target alone passes it or not.
fn is_web(url: &str) -> bool {
    !url.contains(['<', '>', '\n']) && check_markdown(&format!("[x](<{url}>)")).is_ok()
}

/// `text` so that it reads as typed.
fn literal(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if MARKS.contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// A line so that it reads as typed, also its beginning.
fn literal_line(line: &str) -> String {
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    let mark = line[digits..].chars().next();
    let is_mark = mark.is_some_and(|mark| match digits {
        0 => "#-+=".contains(mark),
        _ => ".)".contains(mark),
    });
    let split = if is_mark { digits } else { 0 };
    let escape = if is_mark { "\\" } else { "" };
    format!("{}{escape}{}", &line[..split], literal(&line[split..]))
}

#[cfg(test)]
mod tests;
