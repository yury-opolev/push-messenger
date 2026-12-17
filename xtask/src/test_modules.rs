//! Finds the files that hold only test code, by following `mod x;` lines.

use std::collections::{BTreeMap, BTreeSet};

use syn::ext::IdentExt;
use syn::{Expr, ExprLit, Item, ItemMod, Lit, Meta, MetaNameValue};

use crate::sources::{RustFile, crate_folder, is_test_path};
use crate::test_attributes::has_test_attribute;

/// A `mod x;` line and the tracked file it names.
struct ChildModule {
    path: String,
    /// Declared under `#[cfg(test)]`, directly or through an inline module.
    is_test: bool,
}

/// Paths of the files that are test code because a `#[cfg(test)]` module names them,
/// also through `#[path]`, because they start with `#![cfg(test)]`, or because they are
/// modules of such a file. A file that any product module reaches is product code, even
/// when a test module names it too. Files under `tests/` are not followed: a `#[path]`
/// there may name a product file.
pub fn find_test_modules(files: &[RustFile]) -> BTreeSet<String> {
    let known: BTreeSet<&str> = files.iter().map(|file| file.path.as_str()).collect();
    let mut inner_test_files = BTreeSet::new();
    let mut children: BTreeMap<&str, Vec<ChildModule>> = BTreeMap::new();
    for file in files {
        if has_test_attribute(&file.syntax.attrs) {
            inner_test_files.insert(file.path.clone());
        }
        let finder = ChildFinder {
            known: &known,
            file_path: &file.path,
        };
        children.insert(
            &file.path,
            finder.find(&file.syntax.items, &mut Vec::new(), false),
        );
    }
    let mut reached_by_product = BTreeSet::new();
    loop {
        let found = follow_test_modules(&inner_test_files, &children, &reached_by_product);
        let reached = find_reached_by_product(&children, &found);
        if reached.is_subset(&reached_by_product) {
            return found;
        }
        reached_by_product.extend(reached);
    }
}

/// The files that test modules reach, and the modules of those files, except the files that
/// product code reaches.
fn follow_test_modules(
    inner_test_files: &BTreeSet<String>,
    children: &BTreeMap<&str, Vec<ChildModule>>,
    reached_by_product: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut found = inner_test_files.clone();
    found.extend(
        children
            .values()
            .flatten()
            .filter(|child| child.is_test && !reached_by_product.contains(&child.path))
            .map(|child| child.path.clone()),
    );
    let mut queue: Vec<String> = found.iter().cloned().collect();
    while let Some(path) = queue.pop() {
        let below = children.get(path.as_str()).into_iter().flatten();
        for child in below.filter(|child| !reached_by_product.contains(&child.path)) {
            if found.insert(child.path.clone()) {
                queue.push(child.path.clone());
            }
        }
    }
    found
}

/// The files that a `mod x;` outside test code names: in a file that is not test code
/// and not under a test folder.
fn find_reached_by_product(
    children: &BTreeMap<&str, Vec<ChildModule>>,
    test_files: &BTreeSet<String>,
) -> BTreeSet<String> {
    children
        .iter()
        .filter(|(path, _)| !test_files.contains(**path) && !is_test_path(path))
        .flat_map(|(_, declared)| declared)
        .filter(|child| !child.is_test)
        .map(|child| child.path.clone())
        .collect()
}

struct ChildFinder<'a> {
    known: &'a BTreeSet<&'a str>,
    file_path: &'a str,
}

impl ChildFinder<'_> {
    fn find(
        &self,
        items: &[Item],
        inline_names: &mut Vec<String>,
        in_test: bool,
    ) -> Vec<ChildModule> {
        let mut found = Vec::new();
        for module in items.iter().filter_map(as_module) {
            let is_test = in_test || has_test_attribute(&module.attrs);
            if let Some((_, nested)) = &module.content {
                inline_names.push(module.ident.unraw().to_string());
                found.extend(self.find(nested, inline_names, is_test));
                inline_names.pop();
            } else if let Some(path) = self.resolve(module, inline_names) {
                found.push(ChildModule { path, is_test });
            }
        }
        found
    }

    /// The tracked file that `mod name;` names, if there is one.
    fn resolve(&self, module: &ItemMod, inline_names: &[String]) -> Option<String> {
        let name = module.ident.unraw().to_string();
        let candidates = match read_path_attribute(module) {
            Some(file) => {
                let directory = self.attribute_directory(inline_names);
                vec![normalize(&format!("{directory}/{file}"))]
            }
            None => {
                let directory = self.module_directory(inline_names);
                vec![
                    format!("{directory}/{name}.rs"),
                    format!("{directory}/{name}/mod.rs"),
                ]
            }
        };
        candidates
            .into_iter()
            .find(|candidate| self.known.contains(candidate.as_str()))
    }

    /// Where the files of the modules declared here live. A file that is not a crate root
    /// or `mod.rs` keeps its modules in a folder named like itself.
    fn module_directory(&self, inline_names: &[String]) -> String {
        let mut directory = folder_of(self.file_path).to_string();
        if !is_module_root(self.file_path) {
            directory = format!("{directory}/{}", file_stem(self.file_path));
        }
        for name in inline_names {
            directory = format!("{directory}/{name}");
        }
        directory
    }

    /// `#[path]` is relative to the file itself, unless an inline module surrounds it.
    fn attribute_directory(&self, inline_names: &[String]) -> String {
        if inline_names.is_empty() {
            folder_of(self.file_path).to_string()
        } else {
            self.module_directory(inline_names)
        }
    }
}

fn as_module(item: &Item) -> Option<&ItemMod> {
    match item {
        Item::Mod(module) => Some(module),
        _ => None,
    }
}

fn read_path_attribute(module: &ItemMod) -> Option<String> {
    module
        .attrs
        .iter()
        .find_map(|attribute| match &attribute.meta {
            Meta::NameValue(MetaNameValue {
                path,
                value:
                    Expr::Lit(ExprLit {
                        lit: Lit::Str(file),
                        ..
                    }),
                ..
            }) if path.is_ident("path") => Some(file.value()),
            _ => None,
        })
}

fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

fn file_stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".rs").unwrap_or(name)
}

/// A crate root, or a `mod.rs`: its modules are in its own folder.
fn is_module_root(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    if matches!(name, "lib.rs" | "main.rs" | "mod.rs" | "build.rs") {
        return true;
    }
    let inside_crate = path
        .strip_prefix(crate_folder(path))
        .unwrap_or(path)
        .trim_start_matches('/');
    let segments: Vec<&str> = inside_crate.split('/').collect();
    matches!(
        segments.as_slice(),
        ["src", "bin", _] | ["tests" | "examples" | "benches", _] | ["fuzz", "fuzz_targets", _]
    )
}

/// Removes `.` and `..` from a `/` path.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(files: &[(&str, &str)]) -> Vec<String> {
        let parsed: Vec<RustFile> = files
            .iter()
            .map(|(path, source)| RustFile::parse(path, source).unwrap())
            .collect();
        find_test_modules(&parsed).into_iter().collect()
    }

    #[test]
    fn follows_a_test_module_to_its_file() {
        let found = find(&[
            ("crates/a/src/lib.rs", "#[cfg(test)] mod helper;"),
            ("crates/a/src/helper.rs", "fn f() {}"),
        ]);
        assert_eq!(found, ["crates/a/src/helper.rs"]);
    }

    #[test]
    fn follows_a_test_module_to_its_mod_rs_file() {
        let found = find(&[
            ("crates/a/src/lib.rs", "#[cfg(test)] mod helper;"),
            ("crates/a/src/helper/mod.rs", "fn f() {}"),
        ]);
        assert_eq!(found, ["crates/a/src/helper/mod.rs"]);
    }

    #[test]
    fn makes_the_children_of_a_test_file_test_files() {
        let found = find(&[
            (
                "crates/a/src/lib.rs",
                "#[cfg(test)] mod helper; mod product;",
            ),
            ("crates/a/src/helper.rs", "mod inner;"),
            ("crates/a/src/helper/inner.rs", "mod deep;"),
            ("crates/a/src/helper/inner/deep.rs", ""),
            ("crates/a/src/product.rs", ""),
        ]);
        assert_eq!(
            found,
            [
                "crates/a/src/helper.rs",
                "crates/a/src/helper/inner.rs",
                "crates/a/src/helper/inner/deep.rs",
            ]
        );
    }

    #[test]
    fn looks_for_the_children_of_a_mod_rs_file_beside_it() {
        let found = find(&[
            ("crates/a/src/lib.rs", "#[cfg(test)] mod helper;"),
            ("crates/a/src/helper/mod.rs", "mod inner;"),
            ("crates/a/src/helper/inner.rs", ""),
            ("crates/a/src/inner.rs", ""),
        ]);
        assert_eq!(
            found,
            ["crates/a/src/helper/inner.rs", "crates/a/src/helper/mod.rs"]
        );
    }

    #[test]
    fn looks_for_the_test_module_of_an_ordinary_file_in_a_folder_of_that_name() {
        let found = find(&[
            ("crates/a/src/lib.rs", "mod parser;"),
            ("crates/a/src/parser.rs", "#[cfg(test)] mod tests;"),
            ("crates/a/src/parser/tests.rs", ""),
            ("crates/a/src/tests.rs", ""),
        ]);
        assert_eq!(found, ["crates/a/src/parser/tests.rs"]);
    }

    #[test]
    fn follows_the_path_attribute() {
        let found = find(&[
            (
                "crates/a/src/lib.rs",
                "#[cfg(test)] #[path = \"checks/x.rs\"] mod helper;",
            ),
            ("crates/a/src/checks/x.rs", ""),
            ("crates/a/src/helper.rs", ""),
        ]);
        assert_eq!(found, ["crates/a/src/checks/x.rs"]);
    }

    #[test]
    fn resolves_dots_in_a_path_attribute() {
        let found = find(&[
            (
                "crates/a/src/lib.rs",
                "#[cfg(test)] #[path = \"../tests/x.rs\"] mod helper;",
            ),
            ("crates/a/tests/x.rs", ""),
        ]);
        assert_eq!(found, ["crates/a/tests/x.rs"]);
    }

    #[test]
    fn follows_modules_declared_inside_an_inline_test_module() {
        let found = find(&[
            (
                "crates/a/src/lib.rs",
                "#[cfg(test)] mod checks { mod nested; }",
            ),
            ("crates/a/src/checks/nested.rs", ""),
        ]);
        assert_eq!(found, ["crates/a/src/checks/nested.rs"]);
    }

    #[test]
    fn follows_a_test_module_inside_an_inline_product_module() {
        let found = find(&[
            (
                "crates/a/src/lib.rs",
                "mod outer { #[cfg(test)] mod inner; }",
            ),
            ("crates/a/src/outer/inner.rs", ""),
        ]);
        assert_eq!(found, ["crates/a/src/outer/inner.rs"]);
    }

    #[test]
    fn counts_a_condition_that_needs_test_as_test() {
        let found = find(&[
            ("crates/a/src/lib.rs", "#[cfg(all(test, unix))] mod helper;"),
            ("crates/a/src/helper.rs", ""),
        ]);
        assert_eq!(found, ["crates/a/src/helper.rs"]);
    }

    #[test]
    fn keeps_a_module_that_only_may_be_a_test_as_product_code() {
        let found = find(&[
            (
                "crates/a/src/lib.rs",
                "#[cfg(any(test, feature = \"testing\"))] mod helper; mod plain;",
            ),
            ("crates/a/src/helper.rs", ""),
            ("crates/a/src/plain.rs", ""),
        ]);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn does_not_pull_a_product_file_into_tests_through_a_test_file() {
        let found = find(&[
            (
                "bindings/node/tests/ledger.rs",
                "#[path = \"../src/ledger.rs\"] mod ledger;",
            ),
            ("bindings/node/src/ledger.rs", ""),
        ]);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn keeps_a_file_as_product_code_when_a_product_module_reaches_it_too() {
        let found = find(&[
            (
                "crates/a/src/lib.rs",
                "mod shared; #[cfg(test)] #[path = \"shared.rs\"] mod shared_again;",
            ),
            ("crates/a/src/shared.rs", "mod inner;"),
            ("crates/a/src/shared/inner.rs", ""),
        ]);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn keeps_a_file_as_product_code_when_a_product_path_attribute_reaches_it() {
        let found = find(&[
            (
                "crates/a/src/lib.rs",
                "#[cfg(test)] mod helper; #[path = \"helper.rs\"] mod helper_product;",
            ),
            ("crates/a/src/helper.rs", ""),
        ]);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn keeps_a_file_as_product_code_when_a_product_file_below_the_root_reaches_it() {
        let found = find(&[
            (
                "crates/a/src/lib.rs",
                "mod outer; #[cfg(test)] #[path = \"outer/leaf.rs\"] mod leaf_in_tests;",
            ),
            ("crates/a/src/outer.rs", "mod leaf;"),
            ("crates/a/src/outer/leaf.rs", ""),
        ]);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn still_counts_a_file_as_test_code_when_only_test_modules_reach_it() {
        let found = find(&[
            (
                "crates/a/src/lib.rs",
                "#[cfg(test)] mod one; #[cfg(test)] #[path = \"one.rs\"] mod two;",
            ),
            ("crates/a/src/one.rs", ""),
        ]);
        assert_eq!(found, ["crates/a/src/one.rs"]);
    }

    #[test]
    fn does_not_let_a_module_of_a_test_file_make_a_file_product_code() {
        let found = find(&[
            ("crates/a/src/lib.rs", "#[cfg(test)] mod helper;"),
            ("crates/a/src/helper.rs", "mod inner;"),
            ("crates/a/src/helper/inner.rs", ""),
        ]);
        assert_eq!(
            found,
            ["crates/a/src/helper.rs", "crates/a/src/helper/inner.rs"]
        );
    }

    #[test]
    fn counts_a_file_with_an_inner_test_condition_and_its_children() {
        let found = find(&[
            ("crates/a/src/lib.rs", "mod helper;"),
            ("crates/a/src/helper.rs", "#![cfg(test)] mod inner;"),
            ("crates/a/src/helper/inner.rs", ""),
        ]);
        assert_eq!(
            found,
            ["crates/a/src/helper.rs", "crates/a/src/helper/inner.rs"]
        );
    }

    #[test]
    fn ignores_a_test_module_whose_file_is_not_tracked() {
        let found = find(&[("crates/a/src/lib.rs", "#[cfg(test)] mod missing;")]);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn treats_files_under_tests_as_crate_roots() {
        let found = find(&[
            ("crates/a/tests/it.rs", "#[cfg(test)] mod support;"),
            ("crates/a/tests/support.rs", ""),
            ("crates/a/tests/it/support.rs", ""),
        ]);
        assert_eq!(found, ["crates/a/tests/support.rs"]);
    }
}
