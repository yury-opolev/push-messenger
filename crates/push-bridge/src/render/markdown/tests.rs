//! One piece that the server refuses is shown as typed, and the rest stays formatted.

use pulldown_cmark::{Event, Options, Parser, Tag};

use super::*;

/// What a person reads of `text`, without its formatting.
fn read(text: &str) -> String {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let mut read = String::new();
    for event in Parser::new_ext(text, options) {
        match event {
            Event::Text(text) | Event::Code(text) => read.push_str(&text),
            Event::SoftBreak => read.push(' '),
            Event::HardBreak => read.push('\n'),
            Event::Start(Tag::Paragraph) if !read.is_empty() => read.push('\n'),
            _ => {}
        }
    }
    read
}

/// The text as the server takes it. It needs a change.
fn shown(text: &str) -> String {
    assert!(check_markdown(text).is_err(), "{text:?} is fine already");
    let shown = acceptable(text).unwrap_or_else(|| panic!("no form for {text:?}"));
    assert_eq!(check_markdown(&shown), Ok(()), "{shown:?}");
    shown
}

#[test]
fn a_type_with_parameters_is_text_and_the_rest_is_formatted() {
    let text = "It is a Vec<String> and a **Map<String, u8>**, see `Vec<u8>`.";
    assert_eq!(
        shown(text),
        "It is a Vec\\<String\\> and a **Map<String, u8>**, see `Vec<u8>`."
    );
    assert_eq!(
        read(&shown("| a | b |\n|---|---|\n| Vec<T> | *x* |")),
        "abVec<T>x"
    );
}

#[test]
fn raw_html_reads_as_typed() {
    for text in [
        "a <b>x</b>",
        "<br/>",
        "<a href=\"*x*\">y</a>",
        "before <!-- hidden --> after",
    ] {
        assert_eq!(read(&shown(text)), text);
    }
    assert_eq!(
        read(&shown(
            "<div>\n- **x**\n# y\n1. z\n</div>\n\nafter **this**"
        )),
        "<div>\n- **x**\n# y\n1. z\n</div>\nafter this"
    );
    assert_eq!(
        read(&shown("> <p>\n> one\n> </p>\n\n- <i>\n  two")),
        "<p>\none\n</p><i>\ntwo"
    );
    assert!(shown("<div>\n\n# Title\n\n</div>").contains("\n# Title\n"));
}

#[test]
fn what_follows_html_that_does_not_end_stays_formatted() {
    for start in ["<!-- note", "<pre>", "<script>", "<?php"] {
        let shown = shown(&format!("{start}\n\nSome **bold** text."));
        assert!(shown.contains("**bold**"), "{shown}");
    }
}

#[test]
fn a_link_that_is_not_on_the_web_shows_its_text_and_its_target() {
    for (text, expected) in [
        (
            "See [the **parser**](src/a.rs).",
            "See the **parser** (src/a.rs).",
        ),
        ("[a.rs](a.rs)", "a.rs (a.rs)"),
        ("[`x`](src/a_b.rs \"T\")", "`x` (src/a\\_b.rs \"T\")"),
        ("[x](javascript:alert(1))", "x (javascript:alert(1))"),
        ("[x](mailto:a@b.example)", "x (mailto:a@b.example)"),
        ("[\\*](a)", "\\* (a)"),
        ("[](a.rs)", "\\[\\](a.rs)"),
        ("<a@b.example>", "\\<a@b.example\\>"),
        ("<file:///etc/passwd>", "\\<file:///etc/passwd\\>"),
    ] {
        assert_eq!(shown(text), expected, "{text}");
    }
    let fine = "[x](https://example.com/a) ";
    assert!(shown(&format!("{fine}[y](b.rs)")).starts_with(fine));
}

#[test]
fn an_image_a_footnote_and_a_definition_read_as_typed() {
    for text in [
        "![a cat](https://example.com/c_a_t.png)",
        "[![built](https://example.com/b.svg)](https://example.com)",
        "As said[^1].\n\n[^1]: By *me*.",
        "[x][r] and [r]\n\n[r]: file:///etc/passwd",
        "![x][r]\n\n[r]: https://example.com/a.png",
    ] {
        let shown = read(&shown(text));
        let words = text.split(|c: char| !c.is_alphanumeric());
        for word in words.filter(|word| !word.is_empty()) {
            let is_hidden = text.starts_with("[![") && word == "com";
            assert!(
                is_hidden || shown.contains(word),
                "{word} of {text} in {shown}"
            );
        }
    }
    assert_eq!(read(&shown("![a](b.png)")), "![a](b.png)");
    assert_eq!(
        read(&shown("As said[^1].\n\n[^1]: By me.")),
        "As said[^1].\n[^1]: By me."
    );
}

#[test]
fn what_is_nested_too_deep_reads_as_typed_in_its_place() {
    let list: String = (1..=7)
        .map(|depth| format!("{}- level **{depth}**\n", "  ".repeat(depth - 1)))
        .collect();
    let shown_list = shown(&list);
    assert!(shown_list.starts_with("- level **1**\n  - level **2**\n"));
    assert_eq!(
        read(&shown_list),
        "level 1level 2level 3level 4\n- level 5\n- level 6\n- level 7"
    );
    let numbers: String = (1..=5)
        .map(|depth| format!("{}1. n{depth}\n\n", "   ".repeat(depth - 1)))
        .collect();
    assert!(read(&shown(&numbers)).ends_with("1. n5"));
    let quote = "> > > > four\n> > > > more\n> > > three\n\nafter";
    assert!(read(&shown(quote)).contains("> four"), "{}", shown(quote));
}

#[test]
fn a_table_that_is_too_large_reads_as_its_lines() {
    let row = |cell: &str| format!("|{}\n", format!("{cell}|").repeat(21));
    let wide = format!("{}{}{}", row("h"), row("-"), row("**x**"));
    let text = read(&shown(&wide));
    assert_eq!(text.lines().count(), 3, "{text}");
    assert!(text.starts_with("|h|h|") && text.contains("|x|x|"));
    let long = format!("|a|\n|-|\n{}", "|1|\n".repeat(201));
    assert_eq!(read(&shown(&long)).lines().count(), 203);
}

#[test]
fn a_text_that_grows_is_formatted_all_the_time() {
    let text = "# Plan\n\nA Vec<String>, [the file](src/a.rs) and ![a](b.png).\n\n\
                <details>\n<summary>More</summary>\n\n- **one**[^1]\n\n</details>\n\n[^1]: note\n";
    for end in (0..=text.len()).filter(|&end| text.is_char_boundary(end)) {
        let part = &text[..end];
        let shown = acceptable(part).unwrap_or_else(|| panic!("no form for {part:?}"));
        assert_eq!(check_markdown(&shown), Ok(()));
        if end > 10 {
            assert!(shown.starts_with("# Plan\n"), "{shown}");
        }
    }
}

/// Random texts of `pieces`; how many of them have no form.
fn without_form(pieces: &[&str], count: usize) -> usize {
    let mut seed = 7_usize;
    let mut without = 0;
    for _ in 0..count {
        let mut text = String::new();
        for _ in 0..12 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345) % 2_147_483_648;
            text.push_str(pieces[(seed >> 8) % pieces.len()]);
        }
        match acceptable(&text) {
            Some(shown) => assert_eq!(check_markdown(&shown), Ok(()), "{text:?}"),
            None => without += 1,
        }
    }
    without
}

const PIECES: [&str; 25] = [
    "<b>", "</b>", "[", "](", "x.rs)", "![", "[^1]", ": ", "\n", "\n\n", "> ", "- ", "  ", "|",
    "|-|", "```", "`", "**", "<!--", "-->", "\\", "<a@b.c>", "1. ", "word", "&lt;",
];

#[test]
fn any_mix_of_pieces_is_taken_or_refused_and_ends() {
    let without = without_form(&PIECES, 4_000);
    assert!(without < 40, "{without} of 4000 have no form");
}

#[test]
fn any_mix_with_characters_of_several_bytes_is_taken_too() {
    let wide = [
        "\u{e9}",
        "\u{65e5}\u{672c}",
        "\u{1f600}",
        "e\u{301}",
        "\u{ab}masked\u{bb}",
        "\u{a0}",
        "[\u{e9}](\u{fc}.rs)",
        "<\u{e9}>",
        "<b \u{e9}=\"\u{65e5}\">",
        "[^\u{e9}]",
        "\n\u{3000}",
        "| \u{1f600} |\n|-|\n",
    ];
    let pieces = [&PIECES[..], &wide[..], &wide[..]].concat();
    let without = without_form(&pieces, 4_000);
    assert!(without < 40, "{without} of 4000 have no form");
}
