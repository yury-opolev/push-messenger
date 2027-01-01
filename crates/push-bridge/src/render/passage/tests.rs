//! Parts of a text are masked and have whole code fences, wherever it is cut.

use std::time::Duration;

use super::*;
use crate::mask::mask;

fn passage(format: TextFormat, text: &str) -> Passage {
    let mut passage = Passage::new(format, Instant::now());
    passage.push(text, Instant::now());
    passage
}

/// The pages of `text`, each as it is shown.
fn pages(format: TextFormat, text: &str) -> Vec<String> {
    let mut rest = passage(format, text);
    let mut pages = Vec::new();
    while let Some(end) = rest.page_end(rest.len()) {
        let next = rest.split_off(end);
        pages.push(rest.shown(end));
        rest = next;
    }
    pages.push(rest.shown(rest.len()));
    for page in &pages {
        assert!(page.chars().count() <= TEXT_PAGE);
    }
    pages
}

#[test]
fn a_secret_across_a_page_break_is_masked_and_nothing_is_lost() {
    let hex = "0123456789abcdef".repeat(4);
    let text = format!("{}{}{hex} done", "xyz ".repeat(960), "=".repeat(262));
    let shown = pages(TextFormat::Plain, &text);
    assert_eq!(shown.len(), 2);
    assert!(shown[1].ends_with("«masked» done"), "{}", shown[1]);
    assert!(!shown.concat().contains("0123"));

    let key = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAA\n\
               -----END OPENSSH PRIVATE KEY-----\nafter\n";
    let text = format!("{}{key}", "xyz ".repeat(995));
    assert_eq!(pages(TextFormat::Plain, &text).concat(), mask(&text));

    let line = |i: usize| {
        format!(
            "line {i}: api_key=k{i} pwd=x sha {}{i:04} words\n",
            "f".repeat(40)
        )
    };
    let text: String = (0..400).map(line).collect();
    assert_eq!(pages(TextFormat::Plain, &text).concat(), mask(&text));
}

#[test]
fn a_long_code_block_is_whole_on_each_page() {
    let line = "let x = compute(y);\n";
    let text = format!("Here:\n\n```rust\n{}```\nDone.", line.repeat(450));
    let shown = pages(TextFormat::Markdown, &text);
    assert_eq!(shown.len(), 3);
    for page in &shown {
        assert_eq!(page.matches("```").count() % 2, 0, "{page}");
    }
    assert!(shown[1].starts_with("```rust\n") && shown[1].ends_with("\n```"));
    assert_eq!(shown.concat().matches(line).count(), 450);
}

#[test]
fn a_page_full_of_code_fits_with_the_end_of_its_fence() {
    for filler in TEXT_PAGE - 20..TEXT_PAGE + 5 {
        let text = format!("````md\n{}", "a b ".repeat(filler / 4));
        pages(TextFormat::Markdown, &text);
    }
}

#[test]
fn a_cut_in_a_line_of_code_goes_on_in_the_same_language() {
    let mut text = passage(TextFormat::Markdown, "```rust\nlet a = 1;\nlet b");
    let rest = text.interrupt(23);
    assert_eq!(text.shown(text.len()), "```rust\nlet a = 1;\nlet \n```");
    assert_eq!(rest.shown(rest.len()), "```rust\nb\n```");
    let mut text = passage(TextFormat::Markdown, "```\na\n\n  b\n```");
    let rest = text.interrupt(5);
    assert_eq!(rest.shown(rest.len()), "```\n\n  b\n```");
}

#[test]
fn a_secret_that_a_message_cut_in_two_stays_hidden() {
    let cut = |text: &str, at: usize| {
        let mut above = passage(TextFormat::Plain, text);
        let below = above.interrupt(at);
        (above.shown(above.len()), below.shown(below.len()))
    };
    assert_eq!(
        cut("the password: hunter2 is set", 14),
        ("the password: ".to_owned(), "«masked» is set".to_owned())
    );
    let (above, below) = cut("the password: hunter2 is set", 17);
    assert_eq!(above + &below, "the password: «masked» is set");
    let hex = "0123456789abcdef".repeat(4);
    let (_, below) = cut(&format!("{hex} done"), 30);
    assert_eq!(below, "«masked» done");
}

#[test]
fn a_growing_text_is_read_up_to_its_last_whole_word_until_it_rests() {
    let text = passage(TextFormat::Plain, "one two thr");
    let now = Instant::now();
    assert_eq!(text.readable(0, now), 8);
    assert_eq!(text.readable(9, now), 9);
    assert_eq!(text.readable(0, now + EDIT_INTERVAL), text.len());
    let text = passage(TextFormat::Plain, "\u{65e5}\u{672c}\u{8a9e}");
    assert_eq!(text.readable(0, now), 3);
    assert_eq!(passage(TextFormat::Plain, "thr").readable(0, now), 0);
}

#[test]
fn a_line_break_in_two_deltas_is_one() {
    let mut text = Passage::new(TextFormat::Plain, Instant::now());
    for delta in ["a\r", "\nb\r", "c"] {
        text.push(delta, Instant::now() - Duration::from_secs(1));
    }
    assert_eq!(text.shown(text.len()), "a\nb\nc");
}

#[test]
fn the_first_line_of_a_key_is_never_shown_in_part() {
    let text = "the key:\n-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIB\nabc\n-----END RSA PRIVATE KEY-----\nok ";
    let now = Instant::now();
    for end in 10..text.len() {
        let mut above = passage(TextFormat::Plain, &text[..end]);
        for at in [
            above.readable(0, now),
            above.readable(0, now + EDIT_INTERVAL),
        ] {
            let shown = above.shown(at);
            assert!(!shown.contains("BEGIN"), "{shown:?}");
        }
        let at = above.readable(0, now);
        above.push(&text[end..], now);
        let mut below = above.interrupt(at);
        below.push("", now);
        let read = above.shown(above.len()) + &below.shown(below.len());
        assert!(
            !read.contains("MIIE") && !read.contains("abc"),
            "{end}: {read:?}"
        );
        assert!(read.trim_end().ends_with("ok"), "{end}: {read:?}");
    }
}

#[test]
fn a_key_that_was_cut_in_its_first_line_stays_hidden() {
    let text = "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIB\n-----END RSA PRIVATE KEY-----\nok";
    for at in 1..30 {
        let mut above = passage(TextFormat::Plain, text);
        let below = above.interrupt(at);
        let shown = below.shown(below.len());
        assert_eq!(shown, "«masked»\nok", "{at}");
    }
}

const TABLE: &str = "The parts:\n\n| No | Name | Price |\n|---|:--|--:|\n| 1 | One **bolt** | 3,00 |\n\
                     | 2 | Two nuts | 6,00 |\n| 3 | Three rods | 9,00 |\n\nThat was the table. ";
const CODE: &str = "The program:\n\n```rust\nfn main() {\n    let a = one(1, 2);\n\n    run(a);\n}\n```\n\n\
                    That was the code. ";

/// The text arrives in pieces and is cut once by a message, at each place where that can be: what
/// stands above, and what goes on below.
fn cuts(text: &str) -> Vec<(String, String)> {
    let now = Instant::now();
    let mut cuts = Vec::new();
    for end in 1..text.len() {
        for is_still in [false, true] {
            let mut above = passage(TextFormat::Markdown, &text[..end]);
            let seen = if is_still { now + EDIT_INTERVAL } else { now };
            let at = above.readable(0, seen);
            let mut below = above.interrupt(at);
            below.push(&text[end..], now);
            cuts.push((above.shown(above.len()), below.shown(below.len())));
        }
    }
    cuts
}

#[test]
fn a_table_is_cut_between_its_rows_and_has_its_header_on_both_sides() {
    let header = "| No | Name | Price |\n|---|:--|--:|\n";
    let rows = [
        "| 1 | One **bolt** | 3,00 |",
        "| 2 | Two nuts | 6,00 |",
        "| 3 | Three rods | 9,00 |",
    ];
    let mut is_cut_inside = 0;
    for (above, below) in cuts(TABLE) {
        for part in [&above, &below] {
            let count = rows.iter().filter(|row| part.contains(*row)).count();
            let lines = part.lines().filter(|line| line.contains('|')).count();
            assert_eq!(
                lines,
                if count > 0 { count + 2 } else { 0 },
                "{above:?} / {below:?}"
            );
            assert_eq!(part.contains(header), count > 0, "{above:?} / {below:?}");
        }
        for row in rows {
            assert!(
                above.contains(row) != below.contains(row),
                "{above:?} / {below:?}"
            );
        }
        is_cut_inside += usize::from(above.contains('|') && below.contains('|'));
    }
    assert!(is_cut_inside > 40);
}

#[test]
fn a_code_block_is_cut_between_its_lines() {
    let lines: Vec<&str> = CODE
        .lines()
        .filter(|line| line.contains(['(', '}']))
        .collect();
    for (above, below) in cuts(CODE) {
        for line in &lines {
            let is_in = |part: &String| part.lines().any(|found| found == *line);
            assert!(
                is_in(&above) != is_in(&below),
                "{line:?}: {above:?} / {below:?}"
            );
        }
        for part in [above, below] {
            assert!(matches!(part.matches("```").count(), 0 | 2), "{part:?}");
            assert!(!part.contains("```rust\n```"), "no empty block: {part:?}");
        }
    }
}

#[test]
fn a_heading_goes_with_what_follows_it() {
    let text = "It works.\n\n## What is left\n\nTwo more things. ";
    for (above, below) in cuts(text) {
        assert!(!above.trim_end().ends_with("left"), "{above:?}");
        assert!(
            above.contains("## ") != below.contains("## "),
            "{above:?} / {below:?}"
        );
    }
}

#[test]
fn prose_with_a_bar_or_a_hash_is_read_word_by_word() {
    let now = Instant::now();
    for text in ["a | b and ", "# is a hash in C# and ", "`a | b` or "] {
        let text = format!("It is {text}mor");
        let passage = passage(TextFormat::Markdown, &text);
        assert_eq!(passage.readable(0, now), text.len() - 3, "{text}");
    }
    let plain = passage(TextFormat::Plain, "| a | b");
    assert_eq!(plain.readable(0, now), 6);
}

#[test]
fn a_page_ends_between_the_rows_of_a_table_and_the_lines_of_code() {
    let row = |i: usize| format!("| {i} | {} |\n", "word ".repeat(50).trim_end());
    let table = format!(
        "| No | Text |\n|---|---|\n{}",
        (0..40).map(row).collect::<String>()
    );
    let shown = pages(TextFormat::Markdown, &table);
    assert!(shown.len() > 2);
    for page in &shown {
        assert!(page.starts_with("| No | Text |\n|---|---|\n| "), "{page}");
        assert!(page.ends_with("word |\n"), "{page}");
    }
    for i in 0..40 {
        assert_eq!(shown.concat().matches(row(i).as_str()).count(), 1);
    }
    let line = |i: usize| format!("    call_{i}({});\n", "value, ".repeat(40));
    let code = format!("```c\n{}```\n", (0..40).map(line).collect::<String>());
    let shown = pages(TextFormat::Markdown, &code).concat();
    for i in 0..40 {
        assert_eq!(shown.matches(line(i).as_str()).count(), 1, "{i}");
    }
}

#[test]
fn a_page_does_not_end_with_a_heading() {
    for before in 3_900..4_000 {
        let text = format!(
            "{}.\n\n## Title\n\n{}",
            "x".repeat(before),
            "word ".repeat(200)
        );
        for page in pages(TextFormat::Markdown, &text) {
            assert!(!page.trim_end().ends_with("Title"), "{before}");
        }
    }
}

#[test]
fn a_word_that_is_longer_than_a_page_hides_its_secret_on_both() {
    for before in 3_960..4_010 {
        let text = format!("{}?token=Hunter2Secret9&x=1", "x".repeat(before));
        let shown = pages(TextFormat::Plain, &text).concat();
        assert!(
            !shown.contains("Secr") && !shown.contains("ret9"),
            "{before}"
        );
        assert!(
            shown.ends_with("&x=1") && shown.contains("«masked»"),
            "{before}"
        );
    }
}

#[test]
fn what_is_left_of_a_secret_makes_no_message() {
    let text = format!("{}?token={}", "x".repeat(3_980), "Hunter2".repeat(20));
    let bodies = crate::render::formatted_bodies(None, &text, TextFormat::Markdown);
    assert_eq!(bodies.len(), 1);
}

/// Escaped HTML makes a page much shorter than its characters. The value stands at each place
/// where the page can end.
#[test]
fn a_secret_at_the_end_of_a_page_of_escaped_html_is_hidden_on_both() {
    for before in (1_800..2_800).step_by(7) {
        let (start, pad) = ("<b> ".repeat(before / 4), "x".repeat(before % 4));
        let text = format!(
            "{start}{pad} password=Hunter2Secret9 {}",
            "<b> ".repeat(300)
        );
        let shown = pages(TextFormat::Markdown, &text);
        for part in ["Hun", "nter2", "Secr", "ret9"] {
            let is_hidden = shown.iter().all(|page| !page.contains(part));
            assert!(is_hidden, "{before}: {part}");
        }
        let read = shown.concat().replace('\\', "");
        assert!(read == mask(&text), "{before}: a page lost something");
    }
}
