//! The sentences of a Markdown document.

use pulldown_cmark::{Event, Options, Parser, TagEnd};

use crate::prose_block::ProseBlock;

/// What an inline code span counts as: one word.
const CODE_WORD: &str = "code";

/// One sentence of prose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sentence {
    pub text: String,
    /// The line, counted from 1, where the sentence starts.
    pub line: usize,
    pub words: usize,
}

/// The sentences of the prose in `markdown`. Headings, code, tables, HTML, front matter and
/// image descriptions are not prose. Every paragraph and list item ends a sentence. Inline
/// code is one word. A byte order mark and Windows line endings change nothing.
pub fn read_sentences(markdown: &str) -> Vec<Sentence> {
    let text = markdown
        .strip_prefix('\u{feff}')
        .unwrap_or(markdown)
        .replace("\r\n", "\n");
    let newlines: Vec<usize> = text.match_indices('\n').map(|(offset, _)| offset).collect();
    let mut reader = SentenceReader::default();
    for (event, range) in Parser::new_ext(&text, parser_options()).into_offset_iter() {
        let line = newlines.partition_point(|&newline| newline < range.start) + 1;
        reader.read(event, line);
    }
    reader.finish()
}

fn parser_options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
}

#[derive(Default)]
struct SentenceReader {
    block: ProseBlock,
    sentences: Vec<Sentence>,
    /// More than 0 while inside something that is not prose.
    skipped_depth: usize,
}

impl SentenceReader {
    fn read(&mut self, event: Event, line: usize) {
        match event {
            Event::Start(tag) => self.enter(TagEnd::from(tag)),
            Event::End(tag) => self.leave(tag),
            _ if self.skipped_depth > 0 => {}
            Event::Text(text) => self.block.push_text(&text, line),
            Event::Code(_) => self.block.push_text(CODE_WORD, line),
            Event::SoftBreak | Event::HardBreak => self.block.push_break(),
            _ => {}
        }
    }

    fn finish(mut self) -> Vec<Sentence> {
        self.end_block();
        self.sentences
    }

    fn enter(&mut self, tag: TagEnd) {
        if self.skipped_depth > 0 || is_not_prose(tag) {
            self.skipped_depth += 1;
        }
        if !is_inline(tag) {
            self.end_block();
        }
    }

    fn leave(&mut self, tag: TagEnd) {
        self.skipped_depth = self.skipped_depth.saturating_sub(1);
        if !is_inline(tag) {
            self.end_block();
        }
    }

    fn end_block(&mut self) {
        let sentences = self.block.take_sentences();
        self.sentences.extend(sentences);
    }
}

/// Things whose content is not read as prose. A table holds its rows and cells.
fn is_not_prose(tag: TagEnd) -> bool {
    matches!(
        tag,
        TagEnd::Heading(_)
            | TagEnd::CodeBlock
            | TagEnd::HtmlBlock
            | TagEnd::Table
            | TagEnd::MetadataBlock(_)
            | TagEnd::Image
    )
}

/// Things inside a line of text, which do not end a sentence.
fn is_inline(tag: TagEnd) -> bool {
    matches!(
        tag,
        TagEnd::Emphasis
            | TagEnd::Strong
            | TagEnd::Strikethrough
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::Link
            | TagEnd::Image
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(markdown: &str) -> Vec<String> {
        read_sentences(markdown)
            .into_iter()
            .map(|sentence| sentence.text)
            .collect()
    }

    fn word_counts(markdown: &str) -> Vec<usize> {
        read_sentences(markdown)
            .into_iter()
            .map(|sentence| sentence.words)
            .collect()
    }

    fn lines(markdown: &str) -> Vec<usize> {
        read_sentences(markdown)
            .into_iter()
            .map(|sentence| sentence.line)
            .collect()
    }

    #[test]
    fn gives_nothing_for_empty_text() {
        assert!(read_sentences("").is_empty());
        assert!(read_sentences("\n\n  \n").is_empty());
    }

    #[test]
    fn splits_on_a_full_stop_an_exclamation_mark_and_a_question_mark() {
        assert_eq!(
            texts("One here. Two here! Three here? Four here"),
            ["One here.", "Two here!", "Three here?", "Four here"]
        );
    }

    #[test]
    fn counts_the_words_of_each_sentence() {
        assert_eq!(word_counts("One two three. Four five."), [3, 2]);
    }

    #[test]
    fn keeps_abbreviations_and_dotted_names_inside_a_sentence() {
        for text in [
            "Use a tool, e.g. a pen, here.",
            "Use a tool, i.e. a pen, here.",
            "Use a pen vs. a pencil here.",
            "Use version v1.2.3 here.",
            "Open file.rs here.",
            "Use a tool (e.g. a pen) here.",
        ] {
            assert_eq!(texts(text), [text], "{text}");
        }
    }

    #[test]
    fn treats_capital_abbreviations_like_small_ones() {
        assert_eq!(
            texts("E.g. a pen works. I.e. a pencil works too."),
            ["E.g. a pen works.", "I.e. a pencil works too."]
        );
    }

    #[test]
    fn ends_a_sentence_at_etc_only_before_a_capital_letter_or_the_end() {
        assert_eq!(
            texts("Pens, pencils, etc. are fine."),
            ["Pens, pencils, etc. are fine."]
        );
        assert_eq!(
            texts("Pens, pencils, etc. Then more."),
            ["Pens, pencils, etc.", "Then more."]
        );
        assert_eq!(texts("Pens, pencils, etc."), ["Pens, pencils, etc."]);
    }

    #[test]
    fn ends_a_sentence_before_a_closing_bracket_or_quote() {
        assert_eq!(
            texts("It is (really) done.) Next one. \"Quoted.\" Last one."),
            [
                "It is (really) done.)",
                "Next one.",
                "\"Quoted.\"",
                "Last one."
            ]
        );
    }

    #[test]
    fn leaves_out_headings() {
        assert_eq!(
            texts("# Big title.\n\nBody here.\n\nSetext\n------\n"),
            ["Body here."]
        );
    }

    #[test]
    fn leaves_out_fenced_and_indented_code() {
        let markdown = "Before it.\n\n```rust\nlet a = 1. Not prose.\n```\n\n    indented. code.\n\nAfter it.\n";
        assert_eq!(texts(markdown), ["Before it.", "After it."]);
    }

    #[test]
    fn leaves_out_tables_with_and_without_leading_pipes() {
        let markdown = "Before it.\n\n| a. b | c. d |\n|---|---|\n| e. f | g. h |\n\nMiddle part.\n\nx. y | z. w\n--|--\nm. n | o. p\n\nAfter it.\n";
        assert_eq!(texts(markdown), ["Before it.", "Middle part.", "After it."]);
    }

    #[test]
    fn leaves_out_html_comments() {
        let markdown =
            "Before <!-- inline. note. --> after.\n\n<!--\nblock. note.\n-->\n\nLast one.\n";
        assert_eq!(texts(markdown), ["Before after.", "Last one."]);
    }

    #[test]
    fn does_not_read_an_html_comment_start_inside_code_as_a_comment() {
        let markdown = "Use `<!--` to open. Then close it.\n\n```html\n<!-- never closed\n```\n\nAfter the block.\n";
        assert_eq!(
            texts(markdown),
            ["Use code to open.", "Then close it.", "After the block."]
        );
    }

    #[test]
    fn leaves_out_front_matter_and_horizontal_rules() {
        let markdown = "---\ntitle: A. B.\n---\n\nBefore it.\n\n---\n\nAfter it.\n\n***\n\nEnd.\n";
        assert_eq!(texts(markdown), ["Before it.", "After it.", "End."]);
    }

    #[test]
    fn leaves_out_the_check_boxes_of_a_task_list() {
        assert_eq!(
            texts("- [ ] Write it.\n- [x] Ship it.\n"),
            ["Write it.", "Ship it."]
        );
    }

    #[test]
    fn leaves_out_link_definitions_but_not_the_links_that_use_them() {
        let markdown =
            "See [the docs][ref] now.\n\n[ref]: https://example.com/a.b \"Title. Here.\"\n";
        assert_eq!(texts(markdown), ["See the docs now."]);
    }

    #[test]
    fn counts_text_in_block_quotes() {
        assert_eq!(
            texts("> Quoted one. Quoted two.\n>\n> > Deep one.\n"),
            ["Quoted one.", "Quoted two.", "Deep one."]
        );
    }

    #[test]
    fn makes_each_list_item_its_own_sentence() {
        let markdown = "- first item\n- second item\n  - nested item\n\n1. numbered one\n";
        assert_eq!(
            texts(markdown),
            ["first item", "second item", "nested item", "numbered one"]
        );
    }

    #[test]
    fn counts_the_visible_text_of_a_link_and_not_its_address() {
        assert_eq!(
            texts("See [the long guide](https://example.com/a.b) now. Or <https://example.com>."),
            ["See the long guide now.", "Or https://example.com."]
        );
        assert_eq!(
            word_counts("See [the long guide](https://example.com/a.b) now."),
            [5]
        );
    }

    #[test]
    fn counts_inline_code_as_one_word() {
        assert_eq!(
            word_counts("Run `cargo test --all -- --nocapture` now."),
            [3]
        );
        assert_eq!(texts("Open `a. b` now. Done."), ["Open code now.", "Done."]);
    }

    #[test]
    fn leaves_out_the_alternative_text_of_an_image() {
        assert_eq!(texts("Look ![a big. picture](x.png) here."), ["Look here."]);
    }

    #[test]
    fn keeps_a_word_together_when_the_parser_cuts_it() {
        assert_eq!(word_counts("A\\*B and *emphasised*text here."), [4]);
    }

    #[test]
    fn counts_lines_from_one_at_the_start_of_each_sentence() {
        let markdown =
            "# Title\n\nFirst one.\nSecond line\nruns on. Third.\n\n- item one\n- item two\n";
        assert_eq!(lines(markdown), [3, 4, 5, 7, 8]);
    }

    #[test]
    fn reads_windows_line_endings_like_unix_ones() {
        let unix = "---\na: b\n---\n\n# Title\n\nFirst one.\nSecond one.\n\n- item\n";
        let windows = unix.replace('\n', "\r\n");
        assert_eq!(read_sentences(&windows), read_sentences(unix));
        assert_eq!(lines(&windows), [7, 8, 10]);
    }

    #[test]
    fn ignores_a_byte_order_mark_at_the_start() {
        let plain = "---\na: b\n---\n\n# Title. Here.\n\nFirst one.\n";
        let marked = format!("\u{feff}{plain}");
        assert_eq!(read_sentences(&marked), read_sentences(plain));
        assert_eq!(lines(&marked), [7]);
        assert_eq!(texts("\u{feff}# Title\n\nWord."), ["Word."]);
    }
}
