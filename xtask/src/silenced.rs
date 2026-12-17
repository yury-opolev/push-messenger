//! Rules that code or settings switch off: attributes such as `#[allow]`, and the settings
//! files that do the same.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};

use crate::attribute_rules::read_attribute_rules;
use crate::code_lines::read_code_lines;
use crate::limits::{Finding, Measure, Scope};
use crate::silenced_config::{is_config_path, read_config_rules};
use crate::silenced_rule::SilencedRule;
use crate::sources::{RustFile, crate_folder, is_test_path, list_tracked_paths};

/// How often a rule is switched off in one folder, and every place where it is.
#[derive(Default)]
struct Tally {
    count: u32,
    places: Vec<String>,
}

type Tallies = BTreeMap<String, Tally>;

/// One finding for each folder of a crate and rule, with how often the rule is switched off
/// and every place where it is.
/// The Rust files are the ones given; the settings files are the tracked ones under `root`.
pub fn find_silenced(files: &[RustFile], root: &Path) -> Result<Vec<Finding>> {
    let mut tallies = Tallies::new();
    tally_attributes(files, &mut tallies)?;
    tally_settings(root, &mut tallies)?;
    Ok(tallies
        .into_iter()
        .map(|(key, tally)| Finding {
            measure: Measure::Silenced,
            key,
            place: tally.places.join(", "),
            value: tally.count,
        })
        .collect())
}

fn tally_attributes(files: &[RustFile], tallies: &mut Tallies) -> Result<()> {
    for file in files {
        let test_lines = read_code_lines(file)?.test;
        for rule in read_attribute_rules(file)? {
            let scope = scope_of(test_lines.contains(&rule.line));
            count_rule(tallies, &file.path, scope, &rule);
        }
    }
    Ok(())
}

fn tally_settings(root: &Path, tallies: &mut Tallies) -> Result<()> {
    let paths = list_tracked_paths(root, &[])?;
    for path in paths.iter().filter(|path| is_config_path(path)) {
        let text = std::fs::read_to_string(root.join(path))
            .with_context(|| format!("cannot read {path}"))?;
        for rule in read_config_rules(path, &text) {
            count_rule(tallies, path, scope_of(is_test_path(path)), &rule);
        }
    }
    Ok(())
}

fn scope_of(is_test: bool) -> Scope {
    if is_test { Scope::Test } else { Scope::Product }
}

/// Counts one switched-off rule. The key says where the rule is off: in which crate, for
/// product or test code, and for a whole file or one item.
fn count_rule(tallies: &mut Tallies, path: &str, scope: Scope, found: &SilencedRule) {
    let scope_name = match scope {
        Scope::Product => "product",
        Scope::Test => "test",
    };
    let extent = if found.is_whole_file { "file" } else { "item" };
    let key = format!(
        "{} {} ({scope_name}, {extent})",
        folder_of(path),
        found.rule
    );
    let tally = tallies.entry(key).or_default();
    tally.count += 1;
    tally.places.push(format!("{path}:{}", found.line));
}

/// The crate folder of a file, or `.` for a file in the root of the repository.
fn folder_of(path: &str) -> &str {
    if path.contains('/') {
        crate_folder(path)
    } else {
        "."
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::is_test_path;
    use crate::test_repository::TestRepository;

    fn found_in(files: &[(&str, &str)], repository: &TestRepository) -> Vec<(String, u32, String)> {
        let files: Vec<RustFile> = files
            .iter()
            .map(|(path, text)| {
                let mut file = RustFile::parse(path, text).unwrap();
                file.is_test = is_test_path(path);
                file
            })
            .collect();
        find_silenced(&files, repository.root())
            .unwrap()
            .into_iter()
            .map(|finding| {
                assert_eq!(finding.measure.name(), "silenced");
                (finding.key, finding.value, finding.place)
            })
            .collect()
    }

    fn keys_in(path: &str, source: &str) -> Vec<(String, u32)> {
        let repository = TestRepository::new();
        found_in(&[(path, source)], &repository)
            .into_iter()
            .map(|(key, value, _)| (key, value))
            .collect()
    }

    fn keys(source: &str) -> Vec<(String, u32)> {
        keys_in("crates/a/src/lib.rs", source)
    }

    /// One product item that switches `rule` off.
    fn one(rule: &str) -> Vec<(String, u32)> {
        vec![(format!("crates/a {rule} (product, item)"), 1)]
    }

    #[test]
    fn finds_allow_in_an_outer_and_an_inner_attribute() {
        assert_eq!(
            keys("#[allow(dead_code)]\nfn f() {}\n"),
            one("allow(dead_code)")
        );
        assert_eq!(
            keys("#![allow(unused)]\nfn f() {}\n"),
            [("crates/a allow(unused) (product, file)".to_string(), 1)]
        );
    }

    #[test]
    fn says_whether_the_rule_is_off_in_product_code_or_test_code() {
        let in_module = "#[cfg(test)]\nmod tests {\n    #[allow(unused)]\n    fn f() {}\n}\n";
        assert_eq!(
            keys(in_module),
            [("crates/a allow(unused) (test, item)".to_string(), 1)]
        );
        assert_eq!(
            keys_in("crates/a/tests/it.rs", "#![allow(unused)]\nfn f() {}\n"),
            [("crates/a allow(unused) (test, file)".to_string(), 1)]
        );
        let both = format!("#[allow(unused)]\nfn g() {{}}\n{in_module}");
        assert_eq!(
            keys(&both),
            [
                ("crates/a allow(unused) (product, item)".to_string(), 1),
                ("crates/a allow(unused) (test, item)".to_string(), 1),
            ]
        );
    }

    #[test]
    fn finds_expect_without_its_reason_and_each_lint_of_a_list() {
        assert_eq!(
            keys("#[expect(clippy::too_many_arguments, reason = \"old\")]\nfn f() {}\n"),
            one("expect(clippy::too_many_arguments)")
        );
        assert_eq!(
            keys("#[allow(unused, dead_code)]\nfn f() {}\n"),
            [
                ("crates/a allow(dead_code) (product, item)".to_string(), 1),
                ("crates/a allow(unused) (product, item)".to_string(), 1)
            ]
        );
    }

    #[test]
    fn finds_allow_inside_cfg_attr() {
        assert_eq!(
            keys("#[cfg_attr(any(unix, windows), allow(dead_code))]\nfn f() {}\n"),
            one("allow(dead_code)")
        );
        assert_eq!(
            keys("#[cfg_attr(unix, inline, allow(unused))]\nfn f() {}\n"),
            one("allow(unused)")
        );
    }

    #[test]
    fn finds_attributes_inside_the_body_of_a_macro() {
        let definition = "macro_rules! m {\n    () => {\n        #[allow(dead_code)]\n        fn f() {}\n    };\n}\n";
        assert_eq!(keys(definition), one("allow(dead_code)"));
        let call = "m! {\n    #[allow(unused)]\n    struct S;\n}\n";
        assert_eq!(keys(call), one("allow(unused)"));
    }

    #[test]
    fn finds_the_other_ways_to_switch_a_rule_off() {
        let cases = [
            ("#[rustfmt::skip]\nfn f() {}\n", "rustfmt::skip"),
            ("#[rustfmt_skip]\nfn f() {}\n", "rustfmt::skip"),
            (
                "#[cfg_attr(unix, rustfmt::skip)]\nfn f() {}\n",
                "rustfmt::skip",
            ),
            (
                "#[cfg_attr(unix, rustfmt_skip)]\nfn f() {}\n",
                "rustfmt::skip",
            ),
            ("#[coverage(off)]\nfn f() {}\n", "coverage(off)"),
            ("#[cfg(coverage)]\nfn f() {}\n", "cfg(coverage)"),
            ("#[cfg(not(coverage))]\nfn f() {}\n", "cfg(not(coverage))"),
            ("#[cfg(clippy)]\nfn f() {}\n", "cfg(clippy)"),
            ("#[cfg(not(clippy))]\nfn f() {}\n", "cfg(not(clippy))"),
            ("#[ignore]\nfn f() {}\n", "ignore"),
            ("#[ignore = \"slow\"]\nfn f() {}\n", "ignore"),
        ];
        for (source, rule) in cases {
            assert_eq!(keys(source), one(rule), "{source}");
        }
    }

    #[test]
    fn finds_both_halves_of_a_cfg_attr_on_coverage_or_clippy() {
        assert_eq!(
            keys("#[cfg_attr(coverage, coverage(off))]\nfn f() {}\n"),
            [
                ("crates/a cfg(coverage) (product, item)".to_string(), 1),
                ("crates/a coverage(off) (product, item)".to_string(), 1)
            ]
        );
        assert_eq!(
            keys("#[cfg_attr(clippy, allow(unused))]\nfn f() {}\n"),
            [
                ("crates/a allow(unused) (product, item)".to_string(), 1),
                ("crates/a cfg(clippy) (product, item)".to_string(), 1)
            ]
        );
    }

    #[test]
    fn does_not_find_the_same_words_in_strings_and_comments() {
        let source = "//! #[rustfmt::skip]\n// #[allow(dead_code)]\n/* #![allow(unused)] */\n/// #[ignore]\nconst A: &str = \"#[allow(x)]\";\nconst B: &str = r#\"#![allow(y)] #[ignore]\"#;\n#[doc = \"allow\"]\nfn f() {}\n";
        assert!(keys(source).is_empty(), "{:?}", keys(source));
    }

    #[test]
    fn does_not_find_attributes_that_keep_a_rule_on() {
        let source = "#![warn(missing_docs)]\n#[deny(unsafe_code)]\n#[forbid(unsafe_code)]\n#[cfg(test)]\n#[cfg(not(test))]\n#[derive(Debug)]\n#[inline]\n#[test]\nfn f() {}\n";
        assert!(keys(source).is_empty(), "{:?}", keys(source));
    }

    #[test]
    fn counts_each_rule_once_per_crate_and_names_every_place() {
        let repository = TestRepository::new();
        let found = found_in(
            &[
                ("crates/a/src/lib.rs", "#[allow(unused)]\nfn f() {}\n"),
                (
                    "crates/a/src/more.rs",
                    "fn g() {}\n#[allow(unused)]\nfn h() {}\n",
                ),
                ("crates/b/src/lib.rs", "#[allow(unused)]\nfn f() {}\n"),
            ],
            &repository,
        );
        assert_eq!(
            found,
            [
                (
                    "crates/a allow(unused) (product, item)".to_string(),
                    2,
                    "crates/a/src/lib.rs:1, crates/a/src/more.rs:2".to_string()
                ),
                (
                    "crates/b allow(unused) (product, item)".to_string(),
                    1,
                    "crates/b/src/lib.rs:1".to_string()
                ),
            ]
        );
    }

    #[test]
    fn counts_test_code_too() {
        let source = "#[cfg(test)]\nmod tests {\n    #[test]\n    #[ignore]\n    fn slow() {}\n}\n";
        assert_eq!(
            keys(source),
            [("crates/a ignore (test, item)".to_string(), 1)]
        );
    }

    #[test]
    fn reads_the_tracked_settings_files_of_the_repository() {
        let repository = TestRepository::new();
        repository.track(
            "crates/a/Cargo.toml",
            "[package]\nname = \"a\"\n\n[lints]\nworkspace = true\n\n[lints.clippy]\ntoo_many_arguments = \"allow\"\n",
        );
        repository.track("clippy.toml", "msrv = \"1.91\"\n");
        repository.track("rustfmt.toml", "max_width = 120\n");
        repository.track(".rustfmt.toml", "max_width = 120\n");
        repository.track(".cargo/config.toml", "[build]\nrustflags = []\n");
        repository.write("crates/b/Cargo.toml", "[lints.rust]\nunused = \"allow\"\n");
        let found = found_in(&[("crates/a/src/lib.rs", "fn f() {}\n")], &repository);
        assert_eq!(
            found,
            [
                (
                    ". clippy.toml (product, file)".to_string(),
                    1,
                    "clippy.toml:1".to_string()
                ),
                (
                    ". rustfmt.toml (product, file)".to_string(),
                    2,
                    ".rustfmt.toml:1, rustfmt.toml:1".to_string()
                ),
                (
                    ".cargo rustflags (product, file)".to_string(),
                    1,
                    ".cargo/config.toml:2".to_string()
                ),
                (
                    "crates/a allow(clippy::too_many_arguments) (product, file)".to_string(),
                    1,
                    "crates/a/Cargo.toml:8".to_string()
                ),
            ]
        );
    }

    #[test]
    fn calls_the_settings_of_a_test_support_crate_test_code() {
        let repository = TestRepository::new();
        repository.track(
            "crates/push-testkit/Cargo.toml",
            "[package]\nname = \"push-testkit\"\n",
        );
        let found = found_in(
            &[("crates/push-testkit/src/lib.rs", "fn f() {}\n")],
            &repository,
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            found[0].0,
            "crates/push-testkit missing lints.workspace (test, file)"
        );
    }

    #[test]
    fn fails_when_a_tracked_settings_file_cannot_be_read() {
        let repository = TestRepository::new();
        repository.track("crates/a/Cargo.toml", "[lints.rust]\n");
        repository.remove("crates/a/Cargo.toml");
        let files = [RustFile::parse("crates/a/src/lib.rs", "fn f() {}").unwrap()];
        let error = find_silenced(&files, repository.root()).unwrap_err();
        assert!(
            format!("{error:#}").contains("crates/a/Cargo.toml"),
            "{error:#}"
        );
    }
}
