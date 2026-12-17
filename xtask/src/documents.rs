//! Checking the Markdown documents of the repository for plain language.

use std::path::Path;

use anyhow::{Context, Result};

use crate::document_review::{DocumentReview, average_limit, sentence_limit};
use crate::limits::{Finding, Measure};
use crate::sources::list_tracked_paths;

/// Per tracked document: how many sentences are too long, how many words are banned, and the
/// average sentence length, rounded up. Only values over the limit are returned.
pub fn find_document_problems(root: &Path) -> Result<Vec<Finding>> {
    let mut findings = Vec::new();
    for path in list_tracked_paths(root, &["*.md"])? {
        let review = DocumentReview::of(&read_document(root, &path)?);
        findings.extend(findings_of(&path, &review));
    }
    Ok(findings)
}

/// `line message` for each problem of a document, also the ones that the list of old
/// problems allows.
pub fn explain(markdown: &str) -> Vec<String> {
    describe(markdown)
        .into_iter()
        .map(|(line, message)| format!("{line} {message}"))
        .collect()
}

/// `path:line  message` for each problem of the given documents, or of every tracked
/// document when none is given.
pub fn explain_documents(root: &Path, paths: &[String]) -> Result<Vec<String>> {
    let paths = if paths.is_empty() {
        list_tracked_paths(root, &["*.md"])?
    } else {
        paths.to_vec()
    };
    let mut lines = Vec::new();
    for path in &paths {
        for (line, message) in describe(&read_document(root, path)?) {
            lines.push(format!("{path}:{line}  {message}"));
        }
    }
    Ok(lines)
}

fn read_document(root: &Path, path: &str) -> Result<String> {
    std::fs::read_to_string(root.join(path)).with_context(|| format!("cannot read {path}"))
}

fn findings_of(path: &str, review: &DocumentReview) -> Vec<Finding> {
    let mut findings = Vec::new();
    if let Some(first) = review.long_sentences.first() {
        findings.push(finding(
            Measure::DocSentence,
            path,
            first.line,
            review.long_sentences.len(),
        ));
    }
    if let Some(first) = review.banned_words.first() {
        findings.push(finding(
            Measure::DocWord,
            path,
            first.line,
            review.banned_words.len(),
        ));
    }
    if let Some(tenths) = review.average_over_limit() {
        findings.push(finding(Measure::DocAverage, path, 1, tenths.div_ceil(10)));
    }
    findings
}

fn finding(measure: Measure, path: &str, line: usize, value: usize) -> Finding {
    Finding {
        measure,
        key: path.to_string(),
        place: format!("{path}:{line}"),
        value: u32::try_from(value).unwrap_or(u32::MAX),
    }
}

/// The problems of a document as `(line, message)`, by line; the average comes last.
fn describe(markdown: &str) -> Vec<(usize, String)> {
    let review = DocumentReview::of(markdown);
    let mut problems = Vec::new();
    for sentence in &review.long_sentences {
        problems.push((
            sentence.line,
            format!(
                "Sentence has {} words; the limit is {}. Split it.",
                sentence.words,
                sentence_limit()
            ),
        ));
    }
    for banned in &review.banned_words {
        problems.push((
            banned.line,
            format!(
                "Say \"{}\" instead of \"{}\".",
                banned.word.instead, banned.word.found
            ),
        ));
    }
    problems.sort_by_key(|(line, _)| *line);
    if let Some(tenths) = review.average_over_limit() {
        problems.push((
            1,
            format!(
                "Sentences average {}.{} words; the limit is {}. Use shorter ones.",
                tenths / 10,
                tenths % 10,
                average_limit()
            ),
        ));
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_repository::TestRepository;

    /// A sentence of exactly `count` words.
    fn sentence(count: usize) -> String {
        format!("{}word.", "word ".repeat(count - 1))
    }

    /// Short sentences that keep the average low.
    fn padding() -> String {
        "Go. ".repeat(40)
    }

    fn found(repository: &TestRepository) -> Vec<(&'static str, String, u32, String)> {
        find_document_problems(repository.root())
            .unwrap()
            .into_iter()
            .map(|finding| {
                (
                    finding.measure.name(),
                    finding.key,
                    finding.value,
                    finding.place,
                )
            })
            .collect()
    }

    #[test]
    fn accepts_a_sentence_of_thirty_words() {
        assert!(explain(&format!("{} {}", sentence(30), padding())).is_empty());
    }

    #[test]
    fn rejects_a_sentence_of_thirty_one_words() {
        assert_eq!(
            explain(&format!("{} {}", sentence(31), padding())),
            ["1 Sentence has 31 words; the limit is 30. Split it."]
        );
    }

    #[test]
    fn names_the_line_of_each_long_sentence() {
        let markdown = format!(
            "# T\n\n{}\n\n{}\n\n{}\n",
            sentence(31),
            padding(),
            sentence(40)
        );
        assert_eq!(
            explain(&markdown),
            [
                "3 Sentence has 31 words; the limit is 30. Split it.",
                "7 Sentence has 40 words; the limit is 30. Split it."
            ]
        );
    }

    #[test]
    fn accepts_an_average_of_eighteen_words() {
        let markdown = format!("{}\n", format!("{}\n\n", sentence(18)).repeat(10));
        assert!(explain(&markdown).is_empty());
    }

    #[test]
    fn rejects_an_average_of_eighteen_point_one_words() {
        let markdown = format!(
            "{}\n\n{}\n",
            format!("{}\n\n", sentence(18)).repeat(9),
            sentence(19)
        );
        assert_eq!(
            explain(&markdown),
            ["1 Sentences average 18.1 words; the limit is 18. Use shorter ones."]
        );
    }

    #[test]
    fn rounds_the_average_up_to_a_tenth_so_that_it_never_shows_the_limit() {
        let markdown = format!(
            "{}\n\n{}\n",
            format!("{}\n\n", sentence(18)).repeat(99),
            sentence(19)
        );
        assert_eq!(
            explain(&markdown),
            ["1 Sentences average 18.1 words; the limit is 18. Use shorter ones."]
        );
    }

    #[test]
    fn asks_for_a_plainer_word() {
        assert_eq!(
            explain("We utilize it."),
            ["1 Say \"use\" instead of \"utilize\"."]
        );
        assert_eq!(
            explain("Fine.\n\nIt is utilizing it."),
            ["3 Say \"use\" instead of \"utilizing\"."]
        );
    }

    #[test]
    fn counts_every_banned_word() {
        assert_eq!(explain("We utilize it. We utilize it again.").len(), 2);
    }

    #[test]
    fn does_not_ask_about_a_banned_word_in_code_or_in_a_link_address() {
        let markdown = "Run `utilize` now.\n\n```\nutilize it. in order to win.\n```\n\nSee [it](https://example.com/utilize) now.\n";
        assert!(explain(markdown).is_empty());
    }

    #[test]
    fn passes_words_that_only_contain_a_banned_word() {
        assert!(explain("The utilization of the terminal is determinate.").is_empty());
    }

    #[test]
    fn explains_nothing_for_an_empty_document() {
        assert!(explain("").is_empty());
    }

    #[test]
    fn reports_the_numbers_of_each_document_with_a_place() {
        let repository = TestRepository::new();
        let markdown = format!(
            "# T\n\nWe utilize it.\n\n{}\n\n{}\n\n{}\n",
            sentence(31),
            sentence(35),
            padding()
        );
        repository.track("docs/a.md", &markdown);
        assert_eq!(
            found(&repository),
            [
                (
                    "doc-sentence",
                    "docs/a.md".to_string(),
                    2,
                    "docs/a.md:5".to_string()
                ),
                (
                    "doc-word",
                    "docs/a.md".to_string(),
                    1,
                    "docs/a.md:3".to_string()
                ),
            ]
        );
    }

    #[test]
    fn reports_the_average_rounded_up() {
        let repository = TestRepository::new();
        let markdown = format!("{}\n\n{}\n", sentence(18), sentence(19));
        repository.track("README.md", &markdown);
        assert_eq!(
            found(&repository),
            [(
                "doc-average",
                "README.md".to_string(),
                19,
                "README.md:1".to_string()
            )]
        );
    }

    #[test]
    fn reports_nothing_for_a_document_within_the_limits() {
        let repository = TestRepository::new();
        repository.track("README.md", "Short one. Plain words.\n");
        assert!(found(&repository).is_empty());
    }

    #[test]
    fn reads_only_tracked_markdown_that_is_ours() {
        let repository = TestRepository::new();
        let heavy = "We utilize it.\n";
        repository.track("docs/superpowers/plan.md", heavy);
        repository.track("crates/push-sdk/vendor/x/README.md", heavy);
        repository.track("notes.txt", heavy);
        repository.write("untracked.md", heavy);
        assert!(found(&repository).is_empty());
        repository.track("crates/a/README.md", heavy);
        assert_eq!(found(&repository).len(), 1);
    }

    #[test]
    fn gives_the_same_numbers_for_windows_line_endings() {
        let unix = format!("# T\n\nWe utilize it.\n\n{}\n", sentence(31));
        let unix_repository = TestRepository::new();
        unix_repository.track("a.md", &unix);
        let windows_repository = TestRepository::new();
        windows_repository.track("a.md", &unix.replace('\n', "\r\n"));
        assert_eq!(found(&windows_repository), found(&unix_repository));
        assert!(!found(&unix_repository).is_empty());
    }

    #[test]
    fn passes_a_repository_without_documents() {
        let repository = TestRepository::new();
        repository.track("a.txt", "x\n");
        assert!(found(&repository).is_empty());
    }

    #[test]
    fn fails_for_a_document_that_cannot_be_read_and_names_it() {
        let repository = TestRepository::new();
        repository.write_bytes("docs/bad.md", &[0xff, 0xfe, 0x00, 0xc3]);
        repository.stage("docs/bad.md");
        let error = find_document_problems(repository.root()).unwrap_err();
        assert!(format!("{error:#}").contains("docs/bad.md"), "{error:#}");
    }

    #[test]
    fn explains_the_given_documents_with_their_path_and_line() {
        let repository = TestRepository::new();
        repository.track("docs/a.md", "Fine.\n\nWe utilize it.\n");
        repository.track("docs/b.md", "We leverage it.\n");
        let paths = vec!["docs/a.md".to_string()];
        assert_eq!(
            explain_documents(repository.root(), &paths).unwrap(),
            ["docs/a.md:3  Say \"use\" instead of \"utilize\"."]
        );
        assert_eq!(
            explain_documents(repository.root(), &[]).unwrap(),
            [
                "docs/a.md:3  Say \"use\" instead of \"utilize\".",
                "docs/b.md:1  Say \"use\" instead of \"leverage\"."
            ]
        );
    }

    #[test]
    fn fails_to_explain_a_document_that_does_not_exist() {
        let repository = TestRepository::new();
        let paths = vec!["docs/missing.md".to_string()];
        let error = explain_documents(repository.root(), &paths).unwrap_err();
        assert!(
            format!("{error:#}").contains("docs/missing.md"),
            "{error:#}"
        );
    }
}
