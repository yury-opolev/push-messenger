//! How much of the product code is copied.

use std::collections::{BTreeSet, HashMap};

use anyhow::{Result, bail};

use crate::duplicate_tokens::{SourceToken, read_product_tokens};
use crate::sources::RustFile;

/// A run of this many equal tokens, over at least `MINIMUM_LINES` lines, is a copy.
const MINIMUM_TOKENS: usize = 50;
const MINIMUM_LINES: usize = 5;

/// A run of product tokens of one file, as numbers: equal tokens have equal numbers.
struct Segment {
    file: usize,
    numbers: Vec<u32>,
    tokens: Vec<SourceToken>,
}

/// The product code of all files.
struct Corpus {
    segments: Vec<Segment>,
    /// For each file, the lines that hold product code.
    lines: Vec<BTreeSet<usize>>,
}

/// Where a window of `MINIMUM_TOKENS` tokens starts: the segment and the index in it.
type Place = (usize, usize);

/// The share of product lines that sit in a copied run of tokens, in percent. Tokens are
/// words, numbers, strings and signs; brackets are not tokens, only part of the layout.
pub fn duplicate_percent(files: &[RustFile]) -> Result<f64> {
    if files.is_empty() {
        bail!("no Rust files to compare");
    }
    let corpus = read_corpus(files)?;
    let product_lines: usize = corpus.lines.iter().map(BTreeSet::len).sum();
    if product_lines == 0 {
        bail!("no product code to compare");
    }
    let starts = find_repeated_windows(&corpus.segments);
    let copied_lines = find_copied_lines(&corpus, &starts);
    Ok(percent_of(copied_lines.len(), product_lines))
}

fn percent_of(part: usize, whole: usize) -> f64 {
    let part = u32::try_from(part).map_or(f64::MAX, f64::from);
    let whole = u32::try_from(whole).map_or(f64::MAX, f64::from);
    part / whole * 100.0
}

/// The number of a token text. A text seen for the first time gets the next free number.
fn number_of(numbers: &mut HashMap<String, u32>, text: &str) -> u32 {
    if let Some(number) = numbers.get(text) {
        return *number;
    }
    let number = u32::try_from(numbers.len()).unwrap_or(u32::MAX);
    numbers.insert(text.to_string(), number);
    number
}

fn read_corpus(files: &[RustFile]) -> Result<Corpus> {
    let mut numbers: HashMap<String, u32> = HashMap::new();
    let mut corpus = Corpus {
        segments: Vec::new(),
        lines: Vec::new(),
    };
    for (file_index, file) in files.iter().enumerate() {
        let product = read_product_tokens(file)?;
        corpus.lines.push(product.lines);
        for tokens in product.segments {
            let segment_numbers = tokens
                .iter()
                .map(|token| number_of(&mut numbers, &token.text))
                .collect();
            corpus.segments.push(Segment {
                file: file_index,
                numbers: segment_numbers,
                tokens,
            });
        }
    }
    Ok(corpus)
}

/// For each segment, which tokens start a window that is repeated somewhere else. A repeat
/// that overlaps its own window does not count.
fn find_repeated_windows(segments: &[Segment]) -> Vec<Vec<bool>> {
    let mut places: HashMap<&[u32], Vec<Place>> = HashMap::new();
    for (index, segment) in segments.iter().enumerate() {
        for (start, window) in segment.numbers.windows(MINIMUM_TOKENS).enumerate() {
            places.entry(window).or_default().push((index, start));
        }
    }
    let mut starts: Vec<Vec<bool>> = segments
        .iter()
        .map(|segment| vec![false; segment.numbers.len()])
        .collect();
    for group in places.values().filter(|group| group.len() > 1) {
        for &(segment, start) in group {
            if has_other_place(group, (segment, start)) {
                starts[segment][start] = true;
            }
        }
    }
    starts
}

/// Whether the group holds a place that is not `place` and does not overlap it. The places
/// are in order, so the first and the last are the farthest away.
fn has_other_place(group: &[Place], place: Place) -> bool {
    [group[0], group[group.len() - 1]]
        .iter()
        .any(|other| other.0 != place.0 || other.1.abs_diff(place.1) >= MINIMUM_TOKENS)
}

/// The lines (file, line) of every run of copied tokens that covers enough lines. A run
/// covers the product lines from its first token to its last, so a line that holds only a
/// closing bracket inside the run counts.
fn find_copied_lines(corpus: &Corpus, starts: &[Vec<bool>]) -> BTreeSet<(usize, usize)> {
    let mut copied = BTreeSet::new();
    for (segment, starts) in corpus.segments.iter().zip(starts) {
        let file_lines = &corpus.lines[segment.file];
        let mut run: Vec<&SourceToken> = Vec::new();
        let mut remaining = 0;
        for (index, token) in segment.tokens.iter().enumerate() {
            if starts[index] {
                remaining = MINIMUM_TOKENS;
            }
            if remaining > 0 {
                run.push(token);
                remaining -= 1;
            } else {
                add_run(&mut copied, segment.file, file_lines, &mut run);
            }
        }
        add_run(&mut copied, segment.file, file_lines, &mut run);
    }
    copied
}

/// Adds the lines of a finished run when it covers enough of them, and empties it.
fn add_run(
    copied: &mut BTreeSet<(usize, usize)>,
    file: usize,
    file_lines: &BTreeSet<usize>,
    run: &mut Vec<&SourceToken>,
) {
    let (Some(first), Some(last)) = (run.first(), run.last()) else {
        return;
    };
    let lines: Vec<usize> = file_lines
        .range(first.first_line..=last.last_line)
        .copied()
        .collect();
    run.clear();
    if lines.len() >= MINIMUM_LINES {
        copied.extend(lines.into_iter().map(|line| (file, line)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMUM_RUN_TOKENS: usize = 50;

    /// `a(1);` is three tokens: the brackets are not tokens.
    fn unit() -> String {
        "a(1);".to_string()
    }

    /// A function whose body makes `run_tokens` equal tokens when it is copied under another
    /// name. The body is made of units and a last piece of up to two tokens. It is laid out
    /// over `line_count` lines, the first one holding the header and the last one the closing
    /// brace.
    fn function_over(name: &str, run_tokens: usize, line_count: usize) -> String {
        let mut pieces = vec![unit(); run_tokens / 3];
        let last = ["", "x", "x;"][run_tokens % 3];
        if !last.is_empty() {
            pieces.push(last.to_string());
        }
        let per_line = pieces.len().div_ceil(line_count);
        let lines: Vec<String> = pieces
            .chunks(per_line)
            .map(|chunk| chunk.join(" "))
            .collect();
        assert_eq!(lines.len(), line_count);
        format!("fn {name}() {{ {} }}\n", lines.join("\n"))
    }

    fn file(path: &str, source: &str) -> RustFile {
        RustFile::parse(path, source).unwrap()
    }

    fn percent(files: &[RustFile]) -> f64 {
        duplicate_percent(files).unwrap()
    }

    fn assert_percent(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "{actual} is not {expected}"
        );
    }

    #[test]
    fn counts_both_places_of_a_run_of_fifty_equal_tokens_over_five_lines() {
        let tokens = MINIMUM_RUN_TOKENS;
        let files = [
            file("crates/a/src/one.rs", &function_over("one", tokens, 5)),
            file("crates/a/src/two.rs", &function_over("two", tokens, 5)),
        ];
        assert_percent(percent(&files), 100.0);
    }

    #[test]
    fn counts_only_the_copied_lines_against_all_product_lines() {
        let tokens = MINIMUM_RUN_TOKENS;
        let filler = |prefix: &str| -> String {
            (0..40)
                .map(|index| format!("fn {prefix}{index}() {{}}\n"))
                .collect()
        };
        let files = [
            file(
                "crates/a/src/one.rs",
                &format!("{}{}", filler("p"), function_over("one", tokens, 5)),
            ),
            file(
                "crates/a/src/two.rs",
                &format!("{}{}", filler("q"), function_over("two", tokens, 5)),
            ),
        ];
        assert_percent(percent(&files), 10.0 / 90.0 * 100.0);
    }

    #[test]
    fn counts_nothing_for_forty_nine_tokens() {
        let tokens = MINIMUM_RUN_TOKENS - 1;
        let files = [
            file("crates/a/src/one.rs", &function_over("one", tokens, 5)),
            file("crates/a/src/two.rs", &function_over("two", tokens, 5)),
        ];
        assert_percent(percent(&files), 0.0);
    }

    #[test]
    fn counts_nothing_for_a_run_over_four_lines() {
        let tokens = MINIMUM_RUN_TOKENS;
        let files = [
            file("crates/a/src/one.rs", &function_over("one", tokens, 4)),
            file("crates/a/src/two.rs", &function_over("two", tokens, 4)),
        ];
        assert_percent(percent(&files), 0.0);
    }

    #[test]
    fn counts_copies_inside_one_file() {
        let tokens = MINIMUM_RUN_TOKENS;
        let source = format!(
            "{}{}",
            function_over("one", tokens, 5),
            function_over("two", tokens, 5)
        );
        assert_percent(percent(&[file("crates/a/src/lib.rs", &source)]), 100.0);
    }

    #[test]
    fn counts_nothing_for_a_repeat_that_overlaps_itself() {
        let statements = vec![unit(); 20];
        let source = format!("fn a() {{\n{}\n}}\n", statements.join("\n"));
        assert_percent(percent(&[file("crates/a/src/lib.rs", &source)]), 0.0);
    }

    #[test]
    fn counts_nothing_for_copies_in_test_code() {
        let tokens = MINIMUM_RUN_TOKENS;
        let in_test_module = |name: &str| {
            format!(
                "#[cfg(test)]\nmod tests {{\n{}}}\n",
                function_over(name, tokens, 5)
            )
        };
        let mut test_file = file("crates/a/tests/it.rs", &function_over("three", tokens, 5));
        test_file.is_test = true;
        let files = [
            file(
                "crates/a/src/one.rs",
                &format!("fn p() {{}}\n{}", in_test_module("one")),
            ),
            file(
                "crates/a/src/two.rs",
                &format!("fn q() {{}}\n{}", in_test_module("two")),
            ),
            file("crates/a/src/three.rs", &function_over("four", tokens, 5)),
            test_file,
        ];
        assert_percent(percent(&files), 0.0);
    }

    #[test]
    fn is_not_changed_by_comments_or_layout() {
        let tokens = MINIMUM_RUN_TOKENS;
        let spread = function_over("two", tokens, 9).replace(' ', " /* note */ ");
        let files = [
            file("crates/a/src/one.rs", &function_over("one", tokens, 5)),
            file(
                "crates/a/src/two.rs",
                &format!("// copy\n/// doc\n{spread}"),
            ),
        ];
        assert_percent(percent(&files), 100.0);
    }

    #[test]
    fn counts_a_line_that_holds_only_a_bracket_inside_a_copy() {
        let blocks = "    if x {\n        a(1);\n    }\n".repeat(10);
        let copy = |name: &str| format!("fn {name}() {{\n{blocks}}}\n");
        let files = [
            file("crates/a/src/one.rs", &copy("one")),
            file("crates/a/src/two.rs", &copy("two")),
        ];
        // Each file has 32 code lines. The run of 50 tokens goes from the first `if` (line 2)
        // to the last `;` (line 30): 29 lines, and every third of them holds only a bracket.
        assert_percent(percent(&files), 29.0 / 32.0 * 100.0);
    }

    #[test]
    fn does_not_join_the_tokens_on_both_sides_of_a_test_module() {
        let constants = "const A: u8 = 1;\n".repeat(4);
        let split = format!("{constants}#[cfg(test)]\nmod tests {{}}\n{constants}");
        let joined = "const A: u8 = 1;\n".repeat(8);
        let files = [
            file("crates/a/src/one.rs", &split),
            file("crates/a/src/two.rs", &joined),
        ];
        assert_percent(percent(&files), 0.0);
    }

    #[test]
    fn counts_the_whole_repeated_run_when_it_is_longer_than_the_minimum() {
        let files = [
            file("crates/a/src/one.rs", &function_over("one", 120, 10)),
            file("crates/a/src/two.rs", &function_over("two", 120, 10)),
        ];
        assert_percent(percent(&files), 100.0);
    }

    #[test]
    fn fails_without_files_and_without_product_code() {
        assert!(duplicate_percent(&[]).is_err());
        let mut test_file = file("crates/a/tests/it.rs", "fn a() {}");
        test_file.is_test = true;
        assert!(duplicate_percent(&[test_file]).is_err());
    }
}
