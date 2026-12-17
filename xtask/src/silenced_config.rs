//! Settings files that switch rules off: lint levels in `Cargo.toml`, `clippy.toml` and
//! `rustflags` in the cargo settings.

use crate::silenced_rule::SilencedRule;

/// The rules that the settings file `path` switches off. Files of any other kind give none.
pub fn read_config_rules(path: &str, text: &str) -> Vec<SilencedRule> {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name {
        "Cargo.toml" => read_lint_rules(text),
        "clippy.toml" | ".clippy.toml" => vec![SilencedRule {
            rule: "clippy.toml".to_string(),
            line: 1,
        }],
        "config.toml" | "config" if is_in_cargo_folder(path) => read_rustflags(text),
        _ => Vec::new(),
    }
}

/// Whether `read_config_rules` looks at the file.
pub fn is_config_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name {
        "Cargo.toml" | "clippy.toml" | ".clippy.toml" => true,
        "config.toml" | "config" => is_in_cargo_folder(path),
        _ => false,
    }
}

fn is_in_cargo_folder(path: &str) -> bool {
    path.rsplit('/').nth(1) == Some(".cargo")
}

/// A line of a TOML file with the comment cut off, and the table it belongs to.
struct Assignment {
    line: usize,
    /// The names of the table and of the key, in order.
    path: Vec<String>,
    value: String,
}

/// Every `key = value` of a TOML file, with the table it is in. It reads only what these
/// settings files use: one assignment on a line.
fn read_assignments(text: &str) -> Vec<Assignment> {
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

fn read_lint_rules(text: &str) -> Vec<SilencedRule> {
    let mut rules = Vec::new();
    for assignment in read_assignments(text) {
        let is_allow = ["\"allow\"", "'allow'"]
            .iter()
            .any(|quoted| assignment.value.contains(quoted));
        if !is_allow {
            continue;
        }
        if let Some(lint) = lint_name(&assignment.path) {
            rules.push(SilencedRule {
                rule: format!("allow({lint})"),
                line: assignment.line,
            });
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

fn read_rustflags(text: &str) -> Vec<SilencedRule> {
    read_assignments(text)
        .into_iter()
        .filter(|assignment| {
            assignment
                .path
                .last()
                .is_some_and(|name| name == "rustflags")
        })
        .map(|assignment| SilencedRule {
            rule: "rustflags".to_string(),
            line: assignment.line,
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
        let text = "[package]\nname = \"a\"\n\n[lints.clippy]\ntoo_many_arguments = \"allow\"\n";
        assert_eq!(
            rules("crates/a/Cargo.toml", text),
            expected(&[("allow(clippy::too_many_arguments)", 5)])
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
        let text = "[package]\ndescription = \"allow\"\n\n[dependencies]\nallow = \"1\"\n\n[lints.clippy]\nall = { level = \"warn\", priority = -1 }\nallow_attributes = \"warn\"\nx = \"allowed\"\n# y = \"allow\"\nz = \"forbid\" # \"allow\"\n";
        assert!(rules("crates/a/Cargo.toml", text).is_empty());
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
