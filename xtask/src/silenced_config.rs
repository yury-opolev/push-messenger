//! Settings files that switch rules off: lint levels in `Cargo.toml`, `clippy.toml` and
//! `rustflags` in the cargo settings.

use crate::silenced_rule::SilencedRule;

/// The rules that the settings file `path` switches off. Files of any other kind give none.
pub fn read_config_rules(path: &str, text: &str) -> Vec<SilencedRule> {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name {
        "Cargo.toml" => {
            let assignments = read_assignments(text);
            let mut rules = read_lint_rules(&assignments);
            rules.extend(read_missing_lints(&assignments));
            rules
        }
        "clippy.toml" | ".clippy.toml" => vec![SilencedRule::in_settings("clippy.toml", 1)],
        "rustfmt.toml" | ".rustfmt.toml" => vec![SilencedRule::in_settings("rustfmt.toml", 1)],
        "config.toml" | "config" if is_in_cargo_folder(path) => {
            let assignments = read_assignments(text);
            let mut rules = read_rustflags(&assignments);
            rules.extend(read_aliases(&assignments));
            rules
        }
        _ => Vec::new(),
    }
}

/// Whether `read_config_rules` looks at the file.
pub fn is_config_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name {
        "Cargo.toml" | "clippy.toml" | ".clippy.toml" | "rustfmt.toml" | ".rustfmt.toml" => true,
        "config.toml" | "config" => is_in_cargo_folder(path),
        _ => false,
    }
}

fn is_in_cargo_folder(path: &str) -> bool {
    path.rsplit('/').nth(1) == Some(".cargo")
}

/// A line of a TOML file with the comment cut off, and the table it belongs to.
pub struct Assignment {
    pub line: usize,
    /// The names of the table and of the key, in order.
    pub path: Vec<String>,
    pub value: String,
}

/// Every `key = value` of a TOML file, with the table it is in. It reads only what these
/// settings files use: one assignment on a line.
pub fn read_assignments(text: &str) -> Vec<Assignment> {
    let mut table: Vec<String> = Vec::new();
    let mut assignments = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = strip_comment(raw).trim();
        if let Some(header) = line.strip_prefix('[') {
            table = split_names(header.trim_start_matches('[').trim_end_matches(']'));
        } else if let Some((key, value)) = line.split_once('=') {
            let mut path = table.clone();
            path.extend(split_names(key));
            assignments.push(Assignment {
                line: index + 1,
                path,
                value: value.trim().to_string(),
            });
        }
    }
    assignments
}

/// The text up to a `#` that is not inside a string. An escaped quote is not understood; the
/// settings files this reads have none.
fn strip_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    for (index, letter) in line.char_indices() {
        match (quote, letter) {
            (None, '#') => return &line[..index],
            (None, '"' | '\'') => quote = Some(letter),
            (Some(open), _) if open == letter => quote = None,
            _ => {}
        }
    }
    line
}

fn split_names(text: &str) -> Vec<String> {
    text.split('.')
        .map(|name| name.trim().trim_matches(['"', '\'']).to_string())
        .collect()
}

fn read_lint_rules(assignments: &[Assignment]) -> Vec<SilencedRule> {
    let mut rules = Vec::new();
    for assignment in assignments {
        let is_allow = ["\"allow\"", "'allow'"]
            .iter()
            .any(|quoted| assignment.value.contains(quoted));
        if !is_allow {
            continue;
        }
        if let Some(lint) = lint_name(&assignment.path) {
            rules.push(SilencedRule::in_settings(
                &format!("allow({lint})"),
                assignment.line,
            ));
        }
    }
    rules
}

/// The lint that an assignment under `[lints]` or `[workspace.lints]` sets, written the way
/// an attribute names it: `clippy::needless_range_loop`, `dead_code`.
fn lint_name(path: &[String]) -> Option<String> {
    let rest = match path {
        [first, rest @ ..] if first == "lints" => rest,
        [first, second, rest @ ..] if first == "workspace" && second == "lints" => rest,
        _ => return None,
    };
    let mut names = rest.to_vec();
    if names.last().is_some_and(|name| name == "level") {
        names.pop();
    }
    if names.first().is_some_and(|name| name == "rust") {
        names.remove(0);
    }
    (!names.is_empty()).then(|| names.join("::"))
}

/// A package that does not take the lints of its workspace, and a workspace that sets none:
/// then the rules are not on, which is the same as switching them off.
fn read_missing_lints(assignments: &[Assignment]) -> Vec<SilencedRule> {
    let starts_with = |first: &str, second: &str| {
        assignments.iter().any(|assignment| {
            assignment
                .path
                .starts_with(&[first.to_string(), second.to_string()])
        })
    };
    let mut rules = Vec::new();
    let is_package = assignments.iter().any(|assignment| {
        assignment
            .path
            .first()
            .is_some_and(|name| name == "package")
    });
    let uses_workspace_lints = assignments
        .iter()
        .any(|assignment| assignment.path == ["lints", "workspace"] && assignment.value == "true");
    if is_package && !uses_workspace_lints {
        rules.push(SilencedRule::in_settings("missing lints.workspace", 1));
    }
    let is_workspace = assignments.iter().any(|assignment| {
        assignment
            .path
            .first()
            .is_some_and(|name| name == "workspace")
    });
    if is_workspace && !starts_with("workspace", "lints") {
        rules.push(SilencedRule::in_settings("missing workspace.lints", 1));
    }
    rules
}

fn read_rustflags(assignments: &[Assignment]) -> Vec<SilencedRule> {
    assignments
        .iter()
        .filter(|assignment| {
            assignment
                .path
                .last()
                .is_some_and(|name| name == "rustflags")
        })
        .map(|assignment| SilencedRule::in_settings("rustflags", assignment.line))
        .collect()
}

/// Every cargo alias except `xtask`: an alias can start any command, also a weaker check.
fn read_aliases(assignments: &[Assignment]) -> Vec<SilencedRule> {
    assignments
        .iter()
        .filter_map(|assignment| match assignment.path.as_slice() {
            [table, name] if table == "alias" && name != "xtask" => Some(
                SilencedRule::in_settings(&format!("alias({name})"), assignment.line),
            ),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(path: &str, text: &str) -> Vec<(String, usize)> {
        read_config_rules(path, text)
            .into_iter()
            .map(|found| (found.rule, found.line))
            .collect()
    }

    fn expected(rules: &[(&str, usize)]) -> Vec<(String, usize)> {
        rules
            .iter()
            .map(|(rule, line)| (rule.to_string(), *line))
            .collect()
    }

    #[test]
    fn finds_a_lint_set_to_allow_in_a_lints_table() {
        let text = "[package]\nname = \"a\"\n\n[lints]\nworkspace = true\n\n[lints.clippy]\ntoo_many_arguments = \"allow\"\n";
        assert_eq!(
            rules("crates/a/Cargo.toml", text),
            expected(&[("allow(clippy::too_many_arguments)", 8)])
        );
    }

    #[test]
    fn names_a_rust_lint_without_its_tool() {
        let text = "[workspace.lints.rust]\nunused = { level = \"allow\", priority = 1 }\n";
        assert_eq!(rules("Cargo.toml", text), expected(&[("allow(unused)", 2)]));
    }

    #[test]
    fn finds_the_level_in_a_table_of_its_own_and_in_dotted_keys() {
        let table = "[lints.clippy.needless_range_loop]\nlevel = 'allow'\npriority = 1\n";
        assert_eq!(
            rules("a/Cargo.toml", table),
            expected(&[("allow(clippy::needless_range_loop)", 2)])
        );
        let dotted = "[lints]\nclippy.pedantic = \"allow\"\n";
        assert_eq!(
            rules("a/Cargo.toml", dotted),
            expected(&[("allow(clippy::pedantic)", 2)])
        );
        let workspace = "[workspace]\nlints.rust.dead_code = \"allow\"\n";
        assert_eq!(
            rules("Cargo.toml", workspace),
            expected(&[("allow(dead_code)", 2)])
        );
    }

    #[test]
    fn does_not_find_other_levels_other_tables_or_comments() {
        let text = "[package]\ndescription = \"allow\"\n\n[lints]\nworkspace = true\n\n[dependencies]\nallow = \"1\"\n\n[lints.clippy]\nall = { level = \"warn\", priority = -1 }\nallow_attributes = \"warn\"\nx = \"allowed\"\n# y = \"allow\"\nz = \"forbid\" # \"allow\"\n";
        assert!(rules("crates/a/Cargo.toml", text).is_empty());
    }

    #[test]
    fn finds_a_formatting_settings_file_by_its_name() {
        for path in [
            "rustfmt.toml",
            ".rustfmt.toml",
            "crates/a/rustfmt.toml",
            "crates/a/.rustfmt.toml",
        ] {
            assert_eq!(
                rules(path, "max_width = 120\n"),
                expected(&[("rustfmt.toml", 1)]),
                "{path}"
            );
        }
    }

    #[test]
    fn finds_a_crate_that_does_not_use_the_lints_of_the_workspace() {
        let missing = expected(&[("missing lints.workspace", 1)]);
        assert_eq!(
            rules("crates/a/Cargo.toml", "[package]\nname = \"a\"\n"),
            missing
        );
        let off = "[package]\nname = \"a\"\n\n[lints]\nworkspace = false\n";
        assert_eq!(rules("crates/a/Cargo.toml", off), missing);
        let own = "[package]\nname = \"a\"\n\n[lints.rust]\nunused = \"warn\"\n";
        assert_eq!(rules("crates/a/Cargo.toml", own), missing);
    }

    #[test]
    fn accepts_a_crate_that_uses_the_lints_of_the_workspace() {
        let table = "[package]\nname = \"a\"\n\n[lints]\nworkspace = true\n";
        assert!(rules("crates/a/Cargo.toml", table).is_empty());
        let dotted = "lints.workspace = true\n\n[package]\nname = \"a\"\n";
        assert!(rules("crates/a/Cargo.toml", dotted).is_empty());
    }

    #[test]
    fn finds_a_workspace_without_a_table_of_lints() {
        let members = "[workspace]\nmembers = [\"crates/a\"]\n";
        assert_eq!(
            rules("Cargo.toml", members),
            expected(&[("missing workspace.lints", 1)])
        );
        let with_lints =
            "[workspace]\nmembers = [\"crates/a\"]\n\n[workspace.lints.clippy]\nall = \"warn\"\n";
        assert!(rules("Cargo.toml", with_lints).is_empty());
    }

    #[test]
    fn asks_nothing_of_a_manifest_that_is_neither_a_package_nor_a_workspace() {
        assert!(rules("crates/a/Cargo.toml", "[dependencies]\nserde = \"1\"\n").is_empty());
    }

    #[test]
    fn finds_every_cargo_alias_except_xtask() {
        let text =
            "[alias]\nxtask = \"run --package xtask --\"\nb = \"build\"\n\n[build]\njobs = 4\n";
        assert_eq!(
            rules(".cargo/config.toml", text),
            expected(&[("alias(b)", 3)])
        );
        assert_eq!(
            rules(".cargo/config.toml", "alias.t = \"test\"\n"),
            expected(&[("alias(t)", 1)])
        );
        assert!(rules(".cargo/config.toml", "[alias]\nxtask = \"run\"\n").is_empty());
        assert!(rules("crates/a/config.toml", "[alias]\nb = \"build\"\n").is_empty());
    }

    #[test]
    fn finds_a_clippy_settings_file_by_its_name() {
        for path in ["clippy.toml", ".clippy.toml", "crates/a/clippy.toml"] {
            assert_eq!(
                rules(path, "msrv = \"1.91\"\n"),
                expected(&[("clippy.toml", 1)]),
                "{path}"
            );
        }
    }

    #[test]
    fn finds_rustflags_in_the_cargo_settings() {
        let text = "[alias]\nxtask = \"run\"\n\n[build]\nrustflags = [\"-D\", \"warnings\"]\n\n[target.x86_64-unknown-linux-gnu]\nrustflags=[]\n";
        for path in [
            ".cargo/config.toml",
            ".cargo/config",
            "crates/a/.cargo/config.toml",
        ] {
            assert_eq!(
                rules(path, text),
                expected(&[("rustflags", 5), ("rustflags", 8)]),
                "{path}"
            );
        }
    }

    #[test]
    fn does_not_find_rustflags_in_a_comment_or_another_file() {
        let alias_only = "[alias]\nxtask = \"run\"\n# rustflags = []\n";
        assert!(rules(".cargo/config.toml", alias_only).is_empty());
        assert!(rules("crates/a/config.toml", "rustflags = []\n").is_empty());
        assert!(rules("crates/a/src/lib.rs", "[lints.clippy]\nx = \"allow\"\n").is_empty());
    }
}
