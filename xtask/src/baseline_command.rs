//! The `baseline` command: writes the list of old problems, or makes it smaller.

use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::baseline::{BASELINE_PATH, Baseline, COVERAGE_BASELINE_PATH};
use crate::coverage_floors::read_floor_list;
use crate::limits::Finding;
use crate::renames::{find_renamed_paths, follow_renames, read_renames_for_writing};
use crate::sources::read_rust_files;
use crate::static_checks::collect_findings;

/// Writes the list for the first time (`create`), or lowers the numbers of the list and
/// removes the entries that nothing matches any more. It never adds an entry or raises a
/// number. Returns a line for the user.
pub fn run_baseline(root: &Path, create: bool, base: Option<&str>) -> Result<String> {
    let files = read_rust_files(root)?;
    let findings = collect_findings(root, &files)?;
    if create {
        create_list(root, &findings)
    } else {
        shrink_list(root, &findings, base)
    }
}

fn create_list(root: &Path, findings: &[Finding]) -> Result<String> {
    write_first_list(root, BASELINE_PATH, &Baseline::from_findings(findings))
}

/// Writes `list` to `path` below `root`. It refuses when the file exists.
pub fn write_first_list(root: &Path, path: &str, list: &Baseline) -> Result<String> {
    let full_path = root.join(path);
    if let Some(folder) = full_path.parent() {
        fs::create_dir_all(folder)
            .with_context(|| format!("cannot create {}", folder.display()))?;
    }
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&full_path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            bail!("{path} already exists; to change it, leave out --create")
        }
        Err(error) => return Err(error).with_context(|| format!("cannot create {path}")),
    };
    file.write_all(list.to_text().as_bytes())
        .with_context(|| format!("cannot write {path}"))?;
    Ok(format!("wrote {path} with {} entries", list.0.len()))
}

fn shrink_list(root: &Path, findings: &[Finding], base: Option<&str>) -> Result<String> {
    let renames = read_renames_for_writing(root, base)?;
    let path = root.join(BASELINE_PATH);
    let text = fs::read_to_string(&path).with_context(|| {
        format!("cannot read {BASELINE_PATH}; write it first with `cargo xtask baseline --create`")
    })?;
    let listed =
        Baseline::parse(&text).with_context(|| format!("{BASELINE_PATH} cannot be read"))?;
    let new = follow_renames(&listed, &renames).shrink(findings);
    let mut renamed = find_renamed_paths(&listed, &renames).len();
    if new != listed {
        fs::write(&path, new.to_text()).with_context(|| format!("cannot write {BASELINE_PATH}"))?;
    }
    renamed += rename_floors(root, &renames)?;
    Ok(describe_change(renamed, listed.0.len(), new.0.len()))
}

/// Writes the new paths into the list of floors. No floor changes. Returns how many paths
/// were renamed.
fn rename_floors(root: &Path, renames: &BTreeMap<String, String>) -> Result<usize> {
    let Some(floors) = read_floor_list(root)? else {
        return Ok(0);
    };
    let renamed = find_renamed_paths(&floors, renames).len();
    if renamed > 0 {
        fs::write(
            root.join(COVERAGE_BASELINE_PATH),
            follow_renames(&floors, renames).to_text(),
        )
        .with_context(|| format!("cannot write {COVERAGE_BASELINE_PATH}"))?;
    }
    Ok(renamed)
}

fn describe_change(renamed: usize, before: usize, after: usize) -> String {
    let mut parts = Vec::new();
    if renamed > 0 {
        let noun = if renamed == 1 { "path" } else { "paths" };
        parts.push(format!("{renamed} {noun} renamed in the lists"));
    }
    if after < before {
        parts.push(format!(
            "{BASELINE_PATH}: {} entries removed, {after} left",
            before - after
        ));
    }
    if parts.is_empty() {
        return format!("nothing to lower, rename or remove in {BASELINE_PATH}");
    }
    parts.join("; ")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::baseline::BASELINE_PATH;
    use crate::test_repository::TestRepository;

    const HEAVY: &str = "pub fn heavy(a: u32, b: u32, c: u32, d: u32, e: u32, f: u32) {}\n";
    const HEAVIER: &str =
        "pub fn heavy(a: u32, b: u32, c: u32, d: u32, e: u32, f: u32, g: u32) {}\n";

    fn repository(source: &str) -> TestRepository {
        let repository = TestRepository::new();
        repository.track("crates/a/src/lib.rs", source);
        repository
    }

    fn list(repository: &TestRepository) -> String {
        fs::read_to_string(repository.root().join(BASELINE_PATH)).unwrap()
    }

    #[test]
    fn creates_the_list_from_what_is_over_a_limit() {
        let repository = repository(HEAVY);
        run_baseline(repository.root(), true, None).unwrap();
        assert_eq!(list(&repository), "parameters\tcrates/a heavy\t6\n");
    }

    #[test]
    fn creates_an_empty_list_when_nothing_is_over_a_limit() {
        let repository = repository("pub fn fine() {}\n");
        run_baseline(repository.root(), true, None).unwrap();
        assert_eq!(list(&repository), "");
    }

    #[test]
    fn refuses_to_create_the_list_twice_and_leaves_it_alone() {
        let repository = repository(HEAVY);
        repository.write(BASELINE_PATH, "parameters\tcrates/a heavy\t9\n");
        let error = run_baseline(repository.root(), true, None).unwrap_err();
        assert!(format!("{error:#}").contains("already exists"), "{error:#}");
        assert_eq!(list(&repository), "parameters\tcrates/a heavy\t9\n");
    }

    #[test]
    fn asks_for_create_when_there_is_no_list() {
        let repository = repository(HEAVY);
        let error = run_baseline(repository.root(), false, None).unwrap_err();
        assert!(format!("{error:#}").contains("--create"), "{error:#}");
        assert!(!repository.root().join(BASELINE_PATH).exists());
    }

    #[test]
    fn lowers_a_number_and_removes_an_entry_that_is_gone() {
        let repository = repository(HEAVY);
        repository.write(
            BASELINE_PATH,
            "parameters\tcrates/a gone\t7\nparameters\tcrates/a heavy\t9\n",
        );
        run_baseline(repository.root(), false, None).unwrap();
        assert_eq!(list(&repository), "parameters\tcrates/a heavy\t6\n");
    }

    #[test]
    fn never_adds_an_entry_or_raises_a_number() {
        let repository = repository(&format!(
            "{HEAVIER}pub fn other(a: u32, b: u32, c: u32, d: u32, e: u32, f: u32) {{}}\n"
        ));
        repository.write(BASELINE_PATH, "parameters\tcrates/a heavy\t6\n");
        run_baseline(repository.root(), false, None).unwrap();
        assert_eq!(list(&repository), "parameters\tcrates/a heavy\t6\n");
    }

    #[test]
    fn leaves_the_file_alone_when_nothing_changes() {
        let repository = repository(HEAVY);
        run_baseline(repository.root(), true, None).unwrap();
        let message = run_baseline(repository.root(), false, None).unwrap();
        assert!(message.contains("nothing"), "{message}");
        assert_eq!(list(&repository), "parameters\tcrates/a heavy\t6\n");
    }

    #[test]
    fn writes_the_new_path_of_a_listed_file_that_git_renamed() {
        let repository = TestRepository::new();
        repository.track("crates/a/src/lib.rs", "pub fn fine() {}\n");
        repository.track("docs/guide.md", "We utilize it. We utilize it.\n");
        repository.track(BASELINE_PATH, "doc-word\tdocs/guide.md\t3\n");
        let base = repository.commit_all("base");
        repository.move_file("docs/guide.md", "docs/manual.md");
        run_baseline(repository.root(), false, Some(&base)).unwrap();
        assert_eq!(list(&repository), "doc-word\tdocs/manual.md\t2\n");
    }

    #[test]
    fn falls_back_to_the_last_commit_for_renames_when_main_is_not_known() {
        let repository = TestRepository::new();
        repository.track("crates/a/src/lib.rs", "pub fn fine() {}\n");
        repository.track("docs/guide.md", "We utilize it.\n");
        repository.track(BASELINE_PATH, "doc-word\tdocs/guide.md\t2\n");
        repository.commit_all("base");
        repository.move_file("docs/guide.md", "docs/manual.md");
        run_baseline(repository.root(), false, None).unwrap();
        assert_eq!(list(&repository), "doc-word\tdocs/manual.md\t1\n");
    }

    #[test]
    fn refuses_a_list_that_cannot_be_read() {
        let repository = repository(HEAVY);
        repository.write(BASELINE_PATH, "parameters\tcrates/a heavy\n");
        let error = run_baseline(repository.root(), false, None).unwrap_err();
        assert!(format!("{error:#}").contains(BASELINE_PATH), "{error:#}");
        assert_eq!(list(&repository), "parameters\tcrates/a heavy\n");
    }
}
