//! Reading the tracked Rust files of the repository.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};

use crate::git::run_git;
use crate::test_modules::find_test_modules;

/// Crates that exist only to support tests.
const TEST_SUPPORT_CRATES: [&str; 4] = [
    "crates/push-testkit",
    "crates/push-voice-adapter-testkit",
    "crates/push-smoke",
    "crates/push-load",
];

/// Folders of a crate that hold only test code.
const TEST_FOLDERS: [&str; 3] = ["tests", "examples", "fuzz"];

/// Not ours: vendored sources and working papers.
const LEFT_OUT_FOLDERS: [&str; 2] = ["crates/push-sdk/vendor/", "docs/superpowers/"];

/// Folders that hold crates. Every other top-level folder is one crate.
const CRATE_PARENT_FOLDERS: [&str; 3] = ["crates", "bindings", "apps"];

/// One parsed Rust file.
pub struct RustFile {
    /// Relative to the repository root, with `/` on every system.
    pub path: String,
    pub text: String,
    pub syntax: syn::File,
    /// The whole file is test code.
    pub is_test: bool,
}

impl RustFile {
    /// Parses `text`. A syntax error names `path`. The file is product code until the
    /// caller says otherwise.
    pub fn parse(path: &str, text: &str) -> Result<RustFile> {
        let syntax = syn::parse_file(text).map_err(|error| {
            let start = error.span().start();
            anyhow!(
                "{path}:{}:{}: cannot parse: {error}",
                start.line,
                start.column + 1
            )
        })?;
        Ok(RustFile {
            path: path.to_string(),
            text: text.to_string(),
            syntax,
            is_test: false,
        })
    }
}

/// Vendored sources and working papers are not ours.
pub fn is_left_out(path: &str) -> bool {
    LEFT_OUT_FOLDERS
        .iter()
        .any(|folder| path.starts_with(folder))
}

/// The tracked files of the repository at `root` that match one of `patterns` (all of them
/// when there is none), except the ones that are not ours. Untracked files are not listed.
pub fn list_tracked_paths(root: &Path, patterns: &[&str]) -> Result<Vec<String>> {
    let mut arguments = vec!["ls-files", "-z", "--"];
    arguments.extend(patterns);
    let listing = run_git(root, &arguments)?;
    let listing = String::from_utf8(listing).context("git printed a path that is not UTF-8")?;
    Ok(listing
        .split('\0')
        .filter(|path| !path.is_empty())
        .filter(|path| !is_left_out(path))
        .map(str::to_string)
        .collect())
}

/// Reads the tracked `.rs` files of the repository at `root`, except the ones that are not
/// ours. Untracked files are not read.
pub fn read_rust_files(root: &Path) -> Result<Vec<RustFile>> {
    let paths = list_tracked_paths(root, &["*.rs"])?;
    load_rust_files(root, &paths)
}

/// Reads and parses the given files (paths relative to `root`) and marks the test files.
pub fn load_rust_files(root: &Path, paths: &[String]) -> Result<Vec<RustFile>> {
    if paths.is_empty() {
        bail!("no Rust files to measure in {}", root.display());
    }
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let text = std::fs::read_to_string(root.join(path))
            .with_context(|| format!("cannot read {path}"))?;
        files.push(RustFile::parse(path, &text)?);
    }
    let test_modules = find_test_modules(&files);
    for file in &mut files {
        file.is_test = is_test_path(&file.path) || test_modules.contains(&file.path);
    }
    Ok(files)
}

/// The folder of the crate that a file belongs to, such as `crates/push-bridge`.
pub fn crate_folder(path: &str) -> &str {
    let is_inside_a_parent_folder = path
        .split('/')
        .next()
        .is_some_and(|first| CRATE_PARENT_FOLDERS.contains(&first));
    let slashes_to_keep = if is_inside_a_parent_folder { 2 } else { 1 };
    let end = path
        .match_indices('/')
        .nth(slashes_to_keep - 1)
        .map_or(path.len(), |(index, _)| index);
    &path[..end]
}

/// Whether the path alone says it is test code: a test support crate, or a test folder.
pub fn is_test_path(path: &str) -> bool {
    let folder = crate_folder(path);
    if TEST_SUPPORT_CRATES.contains(&folder) {
        return true;
    }
    let inside_crate = path
        .strip_prefix(folder)
        .unwrap_or(path)
        .trim_start_matches('/');
    inside_crate
        .split_once('/')
        .is_some_and(|(first, _)| TEST_FOLDERS.contains(&first))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::git::run_git;

    fn write(root: &Path, path: &str, text: &str) {
        let full = root.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, text).unwrap();
    }

    fn load(files: &[(&str, &str)]) -> Result<Vec<RustFile>> {
        let folder = tempfile::tempdir().unwrap();
        for (path, text) in files {
            write(folder.path(), path, text);
        }
        let paths: Vec<String> = files.iter().map(|(path, _)| path.to_string()).collect();
        load_rust_files(folder.path(), &paths)
    }

    fn test_paths(files: &[(&str, &str)]) -> Vec<String> {
        load(files)
            .unwrap()
            .into_iter()
            .filter(|file| file.is_test)
            .map(|file| file.path)
            .collect()
    }

    #[test]
    fn finds_the_crate_folder_of_a_file() {
        assert_eq!(
            crate_folder("crates/push-bridge/src/core.rs"),
            "crates/push-bridge"
        );
        assert_eq!(crate_folder("bindings/c/build.rs"), "bindings/c");
        assert_eq!(
            crate_folder("apps/push-agent-tray/src/main.rs"),
            "apps/push-agent-tray"
        );
        assert_eq!(
            crate_folder("crates/push-media/fuzz/fuzz_targets/x.rs"),
            "crates/push-media"
        );
        assert_eq!(crate_folder("xtask/src/main.rs"), "xtask");
    }

    #[test]
    fn marks_files_under_tests_examples_and_fuzz_as_test_files() {
        let found = test_paths(&[
            ("crates/a/src/lib.rs", ""),
            ("crates/a/tests/it.rs", ""),
            ("crates/a/tests/common/mod.rs", ""),
            ("crates/a/examples/demo.rs", ""),
            ("crates/a/fuzz/fuzz_targets/x.rs", ""),
            ("crates/a/src/tests/not_declared.rs", ""),
        ]);
        assert_eq!(
            found,
            [
                "crates/a/tests/it.rs",
                "crates/a/tests/common/mod.rs",
                "crates/a/examples/demo.rs",
                "crates/a/fuzz/fuzz_targets/x.rs",
            ]
        );
    }

    #[test]
    fn marks_the_files_of_the_test_support_crates_as_test_files() {
        let found = test_paths(&[
            ("crates/push-testkit/src/lib.rs", ""),
            ("crates/push-voice-adapter-testkit/src/lib.rs", ""),
            ("crates/push-smoke/src/main.rs", ""),
            ("crates/push-load/src/main.rs", ""),
            ("crates/push-testkit-not/src/lib.rs", ""),
        ]);
        assert_eq!(found.len(), 4, "{found:?}");
        assert!(!found.iter().any(|path| path.contains("testkit-not")));
    }

    #[test]
    fn marks_the_file_of_a_test_module_as_a_test_file() {
        let found = test_paths(&[
            ("crates/a/src/lib.rs", "#[cfg(test)] mod checks; mod plain;"),
            ("crates/a/src/checks.rs", "fn f() {}"),
            ("crates/a/src/plain.rs", "fn g() {}"),
        ]);
        assert_eq!(found, ["crates/a/src/checks.rs"]);
    }

    #[test]
    fn names_the_file_when_the_syntax_is_broken() {
        let error = load(&[("crates/a/src/broken.rs", "fn f( {")])
            .err()
            .unwrap();
        assert!(
            format!("{error:#}").contains("crates/a/src/broken.rs"),
            "{error:#}"
        );
    }

    #[test]
    fn names_the_file_when_it_cannot_be_read() {
        let folder = tempfile::tempdir().unwrap();
        let paths = vec!["crates/a/src/gone.rs".to_string()];
        let error = load_rust_files(folder.path(), &paths).err().unwrap();
        assert!(
            format!("{error:#}").contains("crates/a/src/gone.rs"),
            "{error:#}"
        );
    }

    #[test]
    fn refuses_an_empty_list_of_files() {
        let folder = tempfile::tempdir().unwrap();
        let error = load_rust_files(folder.path(), &[]).err().unwrap();
        assert!(format!("{error:#}").contains("no Rust files"), "{error:#}");
    }

    #[test]
    fn reads_only_tracked_rust_files_that_are_ours() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        run_git(root, &["init", "--quiet"]).unwrap();
        let tracked = [
            "crates/a/src/lib.rs",
            "crates/push-sdk/vendor/x/y.rs",
            "docs/superpowers/plans/z.rs",
            "readme.md",
        ];
        for path in tracked {
            write(root, path, "fn f() {}");
        }
        write(root, "crates/a/src/untracked.rs", "fn g() {}");
        let mut add = vec!["add", "--"];
        add.extend(tracked);
        run_git(root, &add).unwrap();
        let files = read_rust_files(root).unwrap();
        let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["crates/a/src/lib.rs"]);
    }

    #[test]
    fn leaves_out_vendored_sources_and_working_papers() {
        assert!(is_left_out("crates/push-sdk/vendor/sqlite3mc/a.c"));
        assert!(is_left_out("docs/superpowers/plans/x.md"));
        assert!(!is_left_out("crates/push-sdk/src/vendor.rs"));
        assert!(!is_left_out("docs/quality.md"));
    }

    #[test]
    fn lists_tracked_paths_by_pattern_without_the_ones_left_out() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        run_git(root, &["init", "--quiet"]).unwrap();
        let tracked = [
            "a/one.js",
            "a/two.md",
            "b/crates/push-sdk/vendor/x.js",
            "docs/superpowers/y.js",
        ];
        for path in tracked {
            write(root, path, "x");
        }
        write(root, "a/untracked.js", "x");
        let mut add = vec!["add", "--"];
        add.extend(tracked);
        run_git(root, &add).unwrap();
        assert_eq!(
            list_tracked_paths(root, &["*.js"]).unwrap(),
            ["a/one.js", "b/crates/push-sdk/vendor/x.js"]
        );
        assert_eq!(list_tracked_paths(root, &[]).unwrap().len(), 3);
    }

    #[test]
    fn fails_when_the_folder_is_not_a_repository_with_rust_files() {
        let folder = tempfile::tempdir().unwrap();
        assert!(read_rust_files(folder.path()).is_err());
        run_git(folder.path(), &["init", "--quiet"]).unwrap();
        let error = read_rust_files(folder.path()).err().unwrap();
        assert!(format!("{error:#}").contains("no Rust files"), "{error:#}");
    }
}
