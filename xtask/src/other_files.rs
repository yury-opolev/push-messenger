//! The length of the files that are not Rust: scripts, JavaScript and C.

use std::path::Path;

use anyhow::{Context, Result};

use crate::limits::{Finding, Measure, Scope};
use crate::scope_keys::scoped_key;
use crate::sources::list_tracked_paths;

/// Files that a tool writes. They are tracked, but nobody edits them.
const GENERATED_FILES: [&str; 1] = ["bindings/c/include/push_sdk.h"];

/// How a language marks what is not code.
struct CommentSyntax {
    line: &'static str,
    /// The words that open and close a block comment.
    block: Option<(&'static str, &'static str)>,
}

const C_LIKE: CommentSyntax = CommentSyntax {
    line: "//",
    block: Some(("/*", "*/")),
};
const POWERSHELL: CommentSyntax = CommentSyntax {
    line: "#",
    block: Some(("<#", "#>")),
};
const HASH_ONLY: CommentSyntax = CommentSyntax {
    line: "#",
    block: None,
};

/// Every tracked script or C file that is longer than its limit. Blank lines and lines that
/// hold only a comment do not count. A block comment is read by its first and last words, so
/// a string that spans lines and starts a line with `/*` counts wrong.
pub fn find_long_files(root: &Path) -> Result<Vec<Finding>> {
    let mut findings = Vec::new();
    for path in list_tracked_paths(root, &[])? {
        let Some(syntax) = comment_syntax(&path) else {
            continue;
        };
        if GENERATED_FILES.contains(&path.as_str()) {
            continue;
        }
        let text = std::fs::read_to_string(root.join(&path))
            .with_context(|| format!("cannot read {path}"))?;
        let value = u32::try_from(count_code_lines(&text, syntax)).unwrap_or(u32::MAX);
        let scope = if is_test_path(&path) {
            Scope::Test
        } else {
            Scope::Product
        };
        if Measure::FileLines
            .limit(scope)
            .is_some_and(|limit| value > limit)
        {
            findings.push(Finding {
                measure: Measure::FileLines,
                place: format!("{path}:1"),
                key: scoped_key(&path, scope),
                value,
            });
        }
    }
    Ok(findings)
}

fn comment_syntax(path: &str) -> Option<&'static CommentSyntax> {
    match Path::new(path).extension()?.to_str()? {
        "js" | "mjs" | "ts" | "c" | "h" => Some(&C_LIKE),
        "ps1" => Some(&POWERSHELL),
        "py" | "sh" => Some(&HASH_ONLY),
        _ => None,
    }
}

/// Test files sit in a folder `test` or `tests`, or have a name that starts with `test-`.
fn is_test_path(path: &str) -> bool {
    let mut parts: Vec<&str> = path.split('/').collect();
    let name = parts.pop().unwrap_or_default();
    name.starts_with("test-")
        || parts
            .iter()
            .any(|folder| matches!(*folder, "test" | "tests"))
}

fn count_code_lines(text: &str, syntax: &CommentSyntax) -> usize {
    let mut is_in_block = false;
    text.lines()
        .filter(|line| has_code(line, syntax, &mut is_in_block))
        .count()
}

/// Whether a line holds code. `is_in_block` says whether a block comment is open and is
/// updated for the next line.
fn has_code(line: &str, syntax: &CommentSyntax, is_in_block: &mut bool) -> bool {
    let mut rest = line.trim();
    loop {
        if *is_in_block {
            let Some((_, after)) = syntax.block.and_then(|(_, end)| rest.split_once(end)) else {
                return false;
            };
            *is_in_block = false;
            rest = after.trim();
        } else if rest.is_empty() || rest.starts_with(syntax.line) {
            return false;
        } else if let Some((start, _)) = syntax.block.filter(|(start, _)| rest.starts_with(start)) {
            *is_in_block = true;
            rest = rest[start.len()..].trim();
        } else {
            return true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope_keys::split_scoped_key;
    use crate::test_repository::TestRepository;

    fn lines(count: usize) -> String {
        "run();\n".repeat(count)
    }

    fn found(repository: &TestRepository) -> Vec<(String, u32)> {
        find_long_files(repository.root())
            .unwrap()
            .into_iter()
            .map(|finding| {
                assert_eq!(finding.measure.name(), "file-lines");
                let (path, _) = split_scoped_key(&finding.key);
                assert_eq!(finding.place, format!("{path}:1"));
                (finding.key, finding.value)
            })
            .collect()
    }

    #[test]
    fn finds_a_file_over_five_hundred_lines() {
        let repository = TestRepository::new();
        repository.track("tools/long.js", &lines(501));
        repository.track("tools/exact.js", &lines(500));
        assert_eq!(found(&repository), [("tools/long.js".to_string(), 501)]);
    }

    #[test]
    fn checks_every_kind_of_script_and_c_file() {
        let repository = TestRepository::new();
        for extension in ["js", "mjs", "ts", "ps1", "py", "sh", "c", "h"] {
            repository.track(&format!("tools/long.{extension}"), &lines(501));
        }
        assert_eq!(found(&repository).len(), 8);
    }

    #[test]
    fn does_not_check_other_kinds_of_file() {
        let repository = TestRepository::new();
        for extension in [
            "yaml", "yml", "sql", "html", "css", "md", "json", "toml", "txt",
        ] {
            repository.track(&format!("tools/long.{extension}"), &lines(900));
        }
        assert!(found(&repository).is_empty());
    }

    #[test]
    fn does_not_count_blank_lines_or_whole_line_comments() {
        let repository = TestRepository::new();
        let slashes = format!(
            "{}{}{}",
            lines(300),
            "\n".repeat(150),
            "// note\n".repeat(150)
        );
        repository.track("tools/slashes.js", &slashes);
        let hashes = format!("{}{}", lines(300), "   # note\n".repeat(300));
        repository.track("tools/hashes.py", &hashes);
        let blocks = format!(
            "{}/* one\n   two */\n{}",
            lines(300),
            "/* all */\n".repeat(300)
        );
        repository.track("tools/blocks.c", &blocks);
        assert!(found(&repository).is_empty());
    }

    #[test]
    fn counts_a_line_that_has_code_next_to_a_comment() {
        let repository = TestRepository::new();
        repository.track("tools/a.js", &"run(); // note\n".repeat(501));
        repository.track("tools/b.c", &"/* note */ run();\n".repeat(501));
        repository.track("tools/c.c", &"/* open\nclose */ run();\n".repeat(501));
        assert_eq!(found(&repository).len(), 3);
    }

    #[test]
    fn counts_the_lines_of_a_file_with_windows_line_endings() {
        let repository = TestRepository::new();
        repository.write("tools/crlf.js", &"run();\r\n".repeat(501));
        repository.stage("tools/crlf.js");
        assert_eq!(found(&repository), [("tools/crlf.js".to_string(), 501)]);
    }

    #[test]
    fn gives_test_files_the_test_limit() {
        let repository = TestRepository::new();
        for path in [
            "web/tests/a.js",
            "web/test/b.js",
            "tests/c.js",
            "web/test-helper.mjs",
        ] {
            repository.track(path, &lines(1000));
        }
        assert!(found(&repository).is_empty());
        repository.track("web/tests/over.js", &lines(1001));
        repository.track("web/not-a-test.js", &lines(501));
        repository.track("web/attest/x.js", &lines(501));
        assert_eq!(
            found(&repository),
            [
                ("web/attest/x.js".to_string(), 501),
                ("web/not-a-test.js".to_string(), 501),
                ("web/tests/over.js (tests)".to_string(), 1001),
            ]
        );
    }

    #[test]
    fn skips_vendored_generated_and_working_paper_files() {
        let repository = TestRepository::new();
        repository.track("crates/push-sdk/vendor/sqlite3mc/big.c", &lines(900));
        repository.track("bindings/c/include/push_sdk.h", &lines(900));
        repository.track("docs/superpowers/plans/x.sh", &lines(900));
        assert!(found(&repository).is_empty());
    }

    #[test]
    fn does_not_read_untracked_files() {
        let repository = TestRepository::new();
        repository.track("tools/tracked.js", &lines(10));
        repository.write("tools/untracked.js", &lines(900));
        assert!(found(&repository).is_empty());
    }

    #[test]
    fn names_a_file_that_cannot_be_read() {
        let repository = TestRepository::new();
        repository.track("tools/gone.js", &lines(10));
        repository.remove("tools/gone.js");
        let error = find_long_files(repository.root()).unwrap_err();
        assert!(format!("{error:#}").contains("tools/gone.js"), "{error:#}");
    }

    #[test]
    fn names_a_file_that_is_not_text() {
        let repository = TestRepository::new();
        repository.write_bytes("tools/binary.js", &[0xff, 0xfe, 0xfd]);
        repository.stage("tools/binary.js");
        let error = find_long_files(repository.root()).unwrap_err();
        assert!(
            format!("{error:#}").contains("tools/binary.js"),
            "{error:#}"
        );
    }
}
