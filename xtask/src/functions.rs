//! Compares every function and file with the limits.

use std::cmp::Reverse;
use std::collections::BTreeSet;

use anyhow::{Result, bail};

use crate::code_lines::{CodeLines, read_code_lines};
use crate::complexity::measure_block;
use crate::function_items::{FunctionItem, find_functions};
use crate::limits::{Finding, Measure, Scope};
use crate::scope_keys::scoped_key;
use crate::sources::{RustFile, crate_folder};

/// A finding and the scope whose limit it broke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedFinding {
    pub finding: Finding,
    pub scope: Scope,
}

/// Every value over a limit: the complexity measures of each function, and `file-lines`.
pub fn find_code_problems(files: &[RustFile]) -> Result<Vec<Finding>> {
    let problems = find_scoped_problems(files)?;
    Ok(problems
        .into_iter()
        .map(|problem| problem.finding)
        .collect())
}

/// The same findings, each with the scope whose limit it broke.
pub fn find_scoped_problems(files: &[RustFile]) -> Result<Vec<ScopedFinding>> {
    if files.is_empty() {
        bail!("no Rust files to measure");
    }
    let mut problems = Vec::new();
    for file in files {
        problems.extend(find_file_problems(file)?);
    }
    problems.sort_by(|first, second| order_of(first).cmp(&order_of(second)));
    Ok(problems)
}

fn order_of(problem: &ScopedFinding) -> (Measure, &str, Reverse<u32>, &str) {
    let finding = &problem.finding;
    (
        finding.measure,
        &finding.key,
        Reverse(finding.value),
        &finding.place,
    )
}

fn find_file_problems(file: &RustFile) -> Result<Vec<ScopedFinding>> {
    let lines = read_code_lines(file)?;
    let mut problems = find_file_length_problems(file, &lines);
    let code_lines: BTreeSet<usize> = lines.product.union(&lines.test).copied().collect();
    for function in find_functions(&file.syntax, file.is_test) {
        problems.extend(find_function_problems(file, &function, &code_lines));
    }
    Ok(problems)
}

fn find_file_length_problems(file: &RustFile, lines: &CodeLines) -> Vec<ScopedFinding> {
    let mut problems = Vec::new();
    for (scope, counted) in [(Scope::Product, &lines.product), (Scope::Test, &lines.test)] {
        let value = to_count(counted.len());
        if Measure::FileLines
            .limit(scope)
            .is_some_and(|limit| value > limit)
        {
            problems.push(ScopedFinding {
                finding: Finding {
                    measure: Measure::FileLines,
                    key: scoped_key(&file.path, scope),
                    place: format!("{}:1", file.path),
                    value,
                },
                scope,
            });
        }
    }
    problems
}

fn find_function_problems(
    file: &RustFile,
    function: &FunctionItem<'_>,
    code_lines: &BTreeSet<usize>,
) -> Vec<ScopedFinding> {
    let scope = if function.is_test {
        Scope::Test
    } else {
        Scope::Product
    };
    let complexity = measure_block(function.block);
    let lines = code_lines
        .range(function.first_line..=function.last_line)
        .count();
    let measured = [
        (Measure::Cyclomatic, complexity.cyclomatic),
        (Measure::Cognitive, complexity.cognitive),
        (Measure::FunctionLines, to_count(lines)),
        (Measure::Statements, complexity.statements),
        (Measure::Parameters, to_count(function.parameters)),
        (Measure::Depth, complexity.depth),
        (Measure::Closures, complexity.closures),
    ];
    let mut problems = Vec::new();
    for (measure, value) in measured {
        if measure.limit(scope).is_some_and(|limit| value > limit) {
            problems.push(ScopedFinding {
                finding: Finding {
                    measure,
                    key: scoped_key(
                        &format!("{} {}", crate_folder(&file.path), function.name),
                        scope,
                    ),
                    place: format!("{}:{}", file.path, function.line),
                    value,
                },
                scope,
            });
        }
    }
    problems
}

fn to_count(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::Measure;

    const FIVE_PARAMETERS: &str = "a: u32, b: u32, c: u32, d: u32, e: u32";

    fn problems_in(path: &str, is_test: bool, source: &str) -> Vec<(&'static str, String, u32)> {
        let mut file = RustFile::parse(path, source).unwrap();
        file.is_test = is_test;
        find_code_problems(&[file])
            .unwrap()
            .into_iter()
            .map(|finding| (finding.measure.name(), finding.key, finding.value))
            .collect()
    }

    fn problems(source: &str) -> Vec<(&'static str, String, u32)> {
        problems_in("crates/a/src/lib.rs", false, source)
    }

    fn only_value(source: &str, measure: &str) -> Option<u32> {
        let found = problems(source);
        assert!(
            found.iter().all(|problem| problem.0 == measure),
            "{found:?}"
        );
        assert!(found.len() <= 1, "{found:?}");
        found.first().map(|problem| problem.2)
    }

    fn sequential_ifs(count: usize) -> String {
        format!("fn f() {{\n{}}}\n", "    if a {}\n".repeat(count))
    }

    fn lines_function(lines: usize) -> String {
        let arguments = "        1,\n".repeat(lines - 4);
        format!("fn f() {{\n    call(\n{arguments}    );\n}}\n")
    }

    fn nested_closures(count: usize) -> String {
        format!("fn f() {{ go({}v); }}\n", "|v| ".repeat(count))
    }

    fn numbered_functions(prefix: &str, count: usize) -> String {
        (0..count)
            .map(|index| format!("fn {prefix}{index}() {{}}\n"))
            .collect()
    }

    /// An inline test module of exactly `lines` code lines.
    fn inline_tests(lines: usize) -> String {
        let body: String = (0..lines - 3)
            .map(|index| format!("    fn t{index}() {{}}\n"))
            .collect();
        format!("#[cfg(test)]\nmod tests {{\n{body}}}\n")
    }

    #[test]
    fn allows_cyclomatic_complexity_up_to_ten() {
        assert_eq!(only_value(&sequential_ifs(9), "cyclomatic"), None);
        assert_eq!(only_value(&sequential_ifs(10), "cyclomatic"), Some(11));
    }

    #[test]
    fn allows_cognitive_complexity_up_to_ten() {
        let at_limit = format!("fn f() {{\n{}}}\n", "    if a {} else {}\n".repeat(5));
        assert_eq!(only_value(&at_limit, "cognitive"), None);
        let over = format!(
            "fn f() {{\n{}    match x {{ _ => {{}} }}\n}}\n",
            "    if a {} else {}\n".repeat(5)
        );
        assert_eq!(only_value(&over, "cognitive"), Some(11));
    }

    #[test]
    fn allows_sixty_function_lines() {
        assert_eq!(only_value(&lines_function(60), "function-lines"), None);
        assert_eq!(only_value(&lines_function(61), "function-lines"), Some(61));
    }

    #[test]
    fn does_not_count_blank_or_comment_lines_in_a_function() {
        let padded = lines_function(60).replace("fn f() {\n", "fn f() {\n\n    // note\n\n");
        assert_eq!(only_value(&padded, "function-lines"), None);
    }

    #[test]
    fn allows_forty_statements() {
        let at_limit = format!("fn f() {{\n{}}}\n", "    let a = 1;\n".repeat(40));
        assert_eq!(only_value(&at_limit, "statements"), None);
        let over = format!("fn f() {{\n{}}}\n", "    let a = 1;\n".repeat(41));
        assert_eq!(only_value(&over, "statements"), Some(41));
    }

    #[test]
    fn allows_five_parameters_and_does_not_count_self() {
        let at_limit = format!("fn f({FIVE_PARAMETERS}) {{}}");
        assert_eq!(only_value(&at_limit, "parameters"), None);
        let method = format!("impl A {{ fn f(&self, {FIVE_PARAMETERS}) {{}} }}");
        assert_eq!(only_value(&method, "parameters"), None);
        let over = format!("fn f({FIVE_PARAMETERS}, f: u32) {{}}");
        assert_eq!(only_value(&over, "parameters"), Some(6));
        let by_value = format!("impl A {{ fn f(self, {FIVE_PARAMETERS}, f: u32) {{}} }}");
        assert_eq!(only_value(&by_value, "parameters"), Some(6));
    }

    #[test]
    fn allows_nesting_three_deep() {
        let at_limit = "fn f() { if a { if b { if c {} } } }";
        assert_eq!(only_value(at_limit, "depth"), None);
        let over = "fn f() { if a { if b { if c { if d {} } } } }";
        assert_eq!(only_value(over, "depth"), Some(4));
    }

    #[test]
    fn allows_three_nested_closures_in_product_code_and_five_in_test_code() {
        assert_eq!(only_value(&nested_closures(3), "closures"), None);
        assert_eq!(only_value(&nested_closures(4), "closures"), Some(4));
        let in_tests =
            |count: usize| format!("#[cfg(test)]\nmod tests {{\n{}}}\n", nested_closures(count));
        assert_eq!(only_value(&in_tests(5), "closures"), None);
        assert_eq!(only_value(&in_tests(6), "closures"), Some(6));
    }

    #[test]
    fn allows_five_hundred_product_lines_in_a_file() {
        assert_eq!(
            only_value(&numbered_functions("f", 500), "file-lines"),
            None
        );
        let over = problems(&numbered_functions("f", 501));
        assert_eq!(
            over,
            [("file-lines", "crates/a/src/lib.rs".to_string(), 501)]
        );
    }

    #[test]
    fn allows_a_thousand_test_lines_in_a_file_and_keeps_them_apart_from_product_lines() {
        let product = numbered_functions("f", 500);
        assert!(problems(&format!("{product}{}", inline_tests(1000))).is_empty());
        assert_eq!(
            problems(&format!("{product}{}", inline_tests(1001))),
            [(
                "file-lines",
                "crates/a/src/lib.rs (tests)".to_string(),
                1001
            )]
        );
    }

    #[test]
    fn gives_a_test_file_the_test_limit_for_its_lines() {
        assert!(
            problems_in("crates/a/tests/it.rs", true, &numbered_functions("t", 1000)).is_empty()
        );
        let over = problems_in("crates/a/tests/it.rs", true, &numbered_functions("t", 1001));
        assert_eq!(
            over,
            [(
                "file-lines",
                "crates/a/tests/it.rs (tests)".to_string(),
                1001
            )]
        );
    }

    #[test]
    fn does_not_limit_the_length_or_statements_of_a_test_function() {
        let statements = "    let a = 1;\n".repeat(100);
        let source = format!(
            "#[cfg(test)]\nmod tests {{\n    #[test]\n    fn long() {{\n{statements}    }}\n}}\n"
        );
        assert!(problems(&source).is_empty());
    }

    #[test]
    fn applies_the_test_limit_for_complexity_in_test_code() {
        let source = format!(
            "#[cfg(test)]\nmod tests {{\n    #[test]\n    {}}}\n",
            sequential_ifs(10)
        );
        assert_eq!(
            problems(&source),
            [("cyclomatic", "crates/a f (tests)".to_string(), 11)]
        );
    }

    #[test]
    fn keeps_a_product_function_and_a_test_function_of_one_name_apart() {
        let source = format!(
            "{}#[cfg(test)]\nmod tests {{\n    #[test]\n    {}}}\n",
            sequential_ifs(10),
            sequential_ifs(10)
        );
        assert_eq!(
            problems(&source),
            [
                ("cyclomatic", "crates/a f".to_string(), 11),
                ("cyclomatic", "crates/a f (tests)".to_string(), 11),
            ]
        );
    }

    #[test]
    fn keeps_the_product_lines_and_the_test_lines_of_a_file_apart() {
        let source = format!("{}{}", numbered_functions("f", 501), inline_tests(1001));
        assert_eq!(
            problems(&source),
            [
                ("file-lines", "crates/a/src/lib.rs".to_string(), 501),
                (
                    "file-lines",
                    "crates/a/src/lib.rs (tests)".to_string(),
                    1001
                ),
            ]
        );
    }

    #[test]
    fn keys_a_free_function_a_method_a_trait_method_and_an_inline_module_method() {
        let source = format!(
            "fn parse({FIVE_PARAMETERS}, f: u32) {{}}\n\
             impl<T> Bridge<T> {{ fn run<U>({FIVE_PARAMETERS}, f: U) {{}} }}\n\
             trait KeyProvider {{ fn wrap({FIVE_PARAMETERS}, f: u32) {{}} }}\n\
             impl KeyProvider for AwsKeys {{ fn wrap({FIVE_PARAMETERS}, f: u32) {{}} }}\n\
             mod inner {{ impl Bridge<u8> {{ fn walk({FIVE_PARAMETERS}, f: u32) {{}} }} }}\n"
        );
        let keys: Vec<String> = problems(&source)
            .into_iter()
            .map(|problem| problem.1)
            .collect();
        assert_eq!(
            keys,
            [
                "crates/a <AwsKeys as KeyProvider>::wrap",
                "crates/a Bridge::run",
                "crates/a Bridge::walk",
                "crates/a KeyProvider::wrap",
                "crates/a parse",
            ]
        );
    }

    #[test]
    fn measures_a_function_inside_a_function_on_its_own() {
        let source = format!("fn outer() {{ fn inner({FIVE_PARAMETERS}, f: u32) {{}} }}");
        assert_eq!(
            problems(&source),
            [("parameters", "crates/a inner".to_string(), 6)]
        );
    }

    #[test]
    fn names_the_place_of_a_finding() {
        let source = format!("\n\nfn parse({FIVE_PARAMETERS}, f: u32) {{}}\n");
        let file = RustFile::parse("crates/a/src/lib.rs", &source).unwrap();
        let found = find_code_problems(&[file]).unwrap();
        assert_eq!(found[0].place, "crates/a/src/lib.rs:3");
        assert_eq!(found[0].measure, Measure::Parameters);
    }

    #[test]
    fn says_which_scope_a_finding_broke() {
        let source = format!(
            "{}#[cfg(test)]\nmod tests {{\n    #[test]\n    {}}}\n",
            sequential_ifs(10),
            sequential_ifs(10)
        );
        let file = RustFile::parse("crates/a/src/lib.rs", &source).unwrap();
        let scopes: Vec<Scope> = find_scoped_problems(&[file])
            .unwrap()
            .into_iter()
            .map(|found| found.scope)
            .collect();
        assert_eq!(scopes, [Scope::Product, Scope::Test]);
    }

    #[test]
    fn refuses_an_empty_list_of_files() {
        let error = find_code_problems(&[]).err().unwrap();
        assert!(format!("{error:#}").contains("no Rust files"), "{error:#}");
    }
}
