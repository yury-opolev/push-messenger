//! The lint levels that a workspace sets in `[workspace.lints]`. A level that the base commit
//! has must not be gone or lower in the folder: deleting `unsafe_code = "forbid"` would
//! otherwise pass, because the table is still there.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::Result;

use crate::git::run_git;
use crate::growth::read_base_text;
use crate::silenced_config::read_assignments;

/// One problem for every workspace lint that the base commit sets and the folder no longer
/// sets, or sets at a lower level.
pub fn find_weakened_lints(
    root: &Path,
    commit: &str,
    renames: &BTreeMap<String, String>,
) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    for file in list_manifests(root, commit)? {
        let Some(base_text) = read_base_text(root, commit, &file)? else {
            continue;
        };
        let current_file = renames.get(&file).unwrap_or(&file);
        let current_text = fs::read_to_string(root.join(current_file)).unwrap_or_default();
        let current = read_levels(&current_text);
        for (lint, base_level) in read_levels(&base_text) {
            problems.extend(describe_weakening(
                current_file,
                &lint,
                base_level,
                current.get(&lint).copied(),
            ));
        }
    }
    Ok(problems)
}

fn list_manifests(root: &Path, commit: &str) -> Result<Vec<String>> {
    let listing = run_git(
        root,
        &["ls-tree", "-r", "--full-tree", "--name-only", commit],
    )?;
    let names = String::from_utf8_lossy(&listing);
    Ok(names
        .lines()
        .filter(|name| name.rsplit('/').next() == Some("Cargo.toml"))
        .map(str::to_string)
        .collect())
}

fn describe_weakening(
    file: &str,
    lint: &str,
    base_level: u8,
    current_level: Option<u8>,
) -> Option<String> {
    let base_name = level_name(base_level);
    match current_level {
        None => Some(format!(
            "{file}: the workspace lint {lint} (\"{base_name}\" in the base commit) is gone"
        )),
        Some(level) if level < base_level => Some(format!(
            "{file}: the workspace lint {lint} is \"{}\"; the base commit has \"{base_name}\"",
            level_name(level)
        )),
        Some(_) => None,
    }
}

/// How strict a level is: a higher number is stricter.
fn rank_level(name: &str) -> Option<u8> {
    match name {
        "forbid" => Some(3),
        "deny" => Some(2),
        "warn" => Some(1),
        "allow" => Some(0),
        _ => None,
    }
}

fn level_name(rank: u8) -> &'static str {
    ["allow", "warn", "deny", "forbid"][usize::from(rank.min(3))]
}

/// The level of every lint under `[workspace.lints]`, by the name the file gives it, for
/// example `rust.unsafe_code` or `clippy.all`. It reads `lint = "level"`,
/// `lint = { level = "level" }` and `[workspace.lints.tool.lint]` with `level = "level"`.
fn read_levels(text: &str) -> BTreeMap<String, u8> {
    let mut levels = BTreeMap::new();
    for assignment in read_assignments(text) {
        let [first, second, rest @ ..] = assignment.path.as_slice() else {
            continue;
        };
        if first != "workspace"
            || second != "lints"
            || rest.last().is_some_and(|name| name == "priority")
        {
            continue;
        }
        let names = match rest.last() {
            Some(name) if name == "level" => &rest[..rest.len() - 1],
            _ => rest,
        };
        let quoted = assignment.value.split(['"', '\'']).nth(1).unwrap_or("");
        if let Some(rank) = rank_level(quoted) {
            levels.insert(names.join("."), rank);
        }
    }
    levels
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_repository::TestRepository;

    const LINTS: &str = "[workspace.lints.rust]\nunsafe_code = \"forbid\"\n\n[workspace.lints.clippy]\nall = { level = \"warn\", priority = -1 }\n";

    fn problems_after(base: &str, current: &str) -> Vec<String> {
        let repository = TestRepository::new();
        repository.track("Cargo.toml", base);
        let commit = repository.commit_all("base");
        repository.write("Cargo.toml", current);
        find_weakened_lints(repository.root(), &commit, &BTreeMap::new()).unwrap()
    }

    #[test]
    fn passes_lints_that_did_not_change() {
        assert!(problems_after(LINTS, LINTS).is_empty());
    }

    #[test]
    fn passes_a_lint_that_got_stricter_or_a_new_lint() {
        let stricter = LINTS.replace("\"warn\"", "\"deny\"")
            + "[workspace.lints.rust.dead_code]\nlevel = \"warn\"\n";
        assert!(problems_after(LINTS, &stricter).is_empty());
    }

    #[test]
    fn reports_the_deleted_forbid_line_although_the_table_is_still_there() {
        let current = LINTS.replace("unsafe_code = \"forbid\"\n", "");
        let found = problems_after(LINTS, &current);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("rust.unsafe_code"), "{found:?}");
        assert!(found[0].contains("gone"), "{found:?}");
    }

    #[test]
    fn reports_the_deleted_clippy_line() {
        let current = LINTS.replace("all = { level = \"warn\", priority = -1 }\n", "");
        let found = problems_after(LINTS, &current);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("clippy.all"), "{found:?}");
    }

    #[test]
    fn reports_a_lint_that_got_weaker() {
        let current = LINTS
            .replace("\"forbid\"", "\"deny\"")
            .replace("\"warn\"", "\"allow\"");
        let found = problems_after(LINTS, &current);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(
            found[0].contains("clippy.all") && found[0].contains("\"allow\""),
            "{found:?}"
        );
        assert!(
            found[1].contains("\"deny\"") && found[1].contains("\"forbid\""),
            "{found:?}"
        );
    }

    #[test]
    fn reports_every_lint_when_the_manifest_is_deleted() {
        let repository = TestRepository::new();
        repository.track("Cargo.toml", LINTS);
        let commit = repository.commit_all("base");
        repository.remove("Cargo.toml");
        let found = find_weakened_lints(repository.root(), &commit, &BTreeMap::new()).unwrap();
        assert_eq!(found.len(), 2, "{found:?}");
    }

    #[test]
    fn reads_the_three_ways_to_write_a_level() {
        let levels = read_levels(
            "[workspace.lints.rust]\na = \"deny\"\nb = { level = \"warn\", priority = 1 }\n[workspace.lints.clippy.c]\nlevel = \"forbid\"\npriority = -1\n",
        );
        assert_eq!(levels.get("rust.a"), Some(&2));
        assert_eq!(levels.get("rust.b"), Some(&1));
        assert_eq!(levels.get("clippy.c"), Some(&3));
        assert_eq!(levels.len(), 3);
    }
}
