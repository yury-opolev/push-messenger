//! The version of the server, the bridge and the tray. It stands in several files that no tool
//! keeps equal, so this check compares each with `[workspace.package]` of `Cargo.toml`.

use std::fs;
use std::path::Path;

use anyhow::Result;
use serde_json::Value;

use crate::silenced_config::read_assignments;
use crate::sources::list_tracked_paths;

const MANIFEST: &str = "Cargo.toml";
const CHART: &str = "deploy/helm/push-messenger/Chart.yaml";
const TRAY_MANIFEST: &str = "apps/push-agent-tray/Cargo.toml";
const TRAY_SETTINGS: &str = "apps/push-agent-tray/tauri.conf.json";
const NODE_PACKAGE: &str = "bindings/node/package.json";
const NODE_LOCK: &str = "bindings/node/package-lock.json";
/// The version of a package that is never released: the fuzz packages.
const NOT_RELEASED: &str = "0.0.0";

/// One place that holds the version, and what it holds.
struct Place {
    file: String,
    name: String,
    version: Option<String>,
}

impl Place {
    fn new(file: &str, name: &str, version: Option<String>) -> Place {
        Place {
            file: file.to_string(),
            name: name.to_string(),
            version,
        }
    }

    fn describe(&self, expected: &str) -> Option<String> {
        let found = match &self.version {
            Some(version) if version == expected => return None,
            Some(version) => format!("is {version}"),
            None => "is missing".to_string(),
        };
        Some(format!(
            "{}: {} {found}; {MANIFEST} has {expected}. Give every place the same version.",
            self.file, self.name
        ))
    }
}

/// One problem for every place that does not hold the version of `Cargo.toml`, and one when
/// that version is not three plain numbers. A repository without that version has none.
pub fn find_version_problems(root: &Path) -> Result<Vec<String>> {
    let Some(expected) = read_workspace_version(root) else {
        return Ok(Vec::new());
    };
    let mut problems = Vec::new();
    if !is_plain(&expected) {
        problems.push(format!(
            "{MANIFEST}: the version {expected} is not three plain numbers, such as 0.1.2"
        ));
    }
    let mut places = read_single_places(root);
    places.extend(read_locked_packages(root)?);
    problems.extend(places.iter().filter_map(|place| place.describe(&expected)));
    Ok(problems)
}

/// The version in `[workspace.package]` of `Cargo.toml`.
pub fn read_workspace_version(root: &Path) -> Option<String> {
    read_toml(root, MANIFEST, &["workspace", "package", "version"])
}

fn is_plain(version: &str) -> bool {
    let numbers: Vec<&str> = version.split('.').collect();
    let is_number = |part: &&str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    numbers.len() == 3 && numbers.iter().all(is_number)
}

fn read_single_places(root: &Path) -> Vec<Place> {
    let node_lock = read_json(root, NODE_LOCK);
    let own_package = node_lock.pointer("/packages/").unwrap_or(&Value::Null);
    vec![
        Place::new(CHART, "version", read_yaml(root, CHART, "version")),
        Place::new(CHART, "appVersion", read_yaml(root, CHART, "appVersion")),
        Place::new(
            TRAY_MANIFEST,
            "version",
            read_toml(root, TRAY_MANIFEST, &["package", "version"]),
        ),
        Place::new(
            TRAY_SETTINGS,
            "version",
            version_in(&read_json(root, TRAY_SETTINGS)),
        ),
        Place::new(
            NODE_PACKAGE,
            "version",
            version_in(&read_json(root, NODE_PACKAGE)),
        ),
        Place::new(NODE_LOCK, "version", version_in(&node_lock)),
        Place::new(
            NODE_LOCK,
            "version of the package itself",
            version_in(own_package),
        ),
    ]
}

/// The packages of this repository in every `Cargo.lock`. A package from elsewhere has a
/// `source`.
fn read_locked_packages(root: &Path) -> Result<Vec<Place>> {
    let mut places = Vec::new();
    for file in list_tracked_paths(root, &[])? {
        if file.rsplit('/').next() != Some("Cargo.lock") {
            continue;
        }
        let text = read(root, &file);
        for package in text.split("[[package]]").skip(1) {
            let value = |key: &str| read_line(package, &format!("{key} = "));
            if value("source").is_some() || value("version").as_deref() == Some(NOT_RELEASED) {
                continue;
            }
            let name = value("name").unwrap_or_default();
            places.push(Place::new(&file, &name, value("version")));
        }
    }
    Ok(places)
}

/// The text of a file; empty when it is missing, so that its places are reported as missing.
fn read(root: &Path, file: &str) -> String {
    fs::read_to_string(root.join(file)).unwrap_or_default()
}

/// What follows `start` on the first line that begins with it, without quotes.
fn read_line(text: &str, start: &str) -> Option<String> {
    let value = text.lines().find_map(|line| line.strip_prefix(start))?;
    Some(value.trim().trim_matches('"').to_string())
}

fn read_yaml(root: &Path, file: &str, key: &str) -> Option<String> {
    read_line(&read(root, file), &format!("{key}: "))
}

fn read_toml(root: &Path, file: &str, path: &[&str]) -> Option<String> {
    let assignments = read_assignments(&read(root, file));
    let found = assignments.iter().find(|found| found.path == path)?;
    found.value.split('"').nth(1).map(str::to_string)
}

fn read_json(root: &Path, file: &str) -> Value {
    serde_json::from_str(&read(root, file)).unwrap_or(Value::Null)
}

fn version_in(value: &Value) -> Option<String> {
    value["version"].as_str().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_repository::TestRepository;

    const LOCK: &str = "Cargo.lock";
    const TRAY_LOCK: &str = "apps/push-agent-tray/Cargo.lock";

    /// Every place as the repository writes it, all with `version`.
    fn files(version: &str) -> Vec<(&'static str, String)> {
        let lock = format!(
            "version = 4\n\n[[package]]\nname = \"push-sdk\"\nversion = \"{version}\"\n\n\
             [[package]]\nname = \"serde\"\nversion = \"1.0.0\"\nsource = \"registry\"\n\n\
             [[package]]\nname = \"push-fuzz\"\nversion = \"0.0.0\"\n"
        );
        vec![
            (
                MANIFEST,
                format!("[workspace.package]\nversion = \"{version}\"\n"),
            ),
            (
                CHART,
                format!("apiVersion: v2\nversion: {version}\nappVersion: \"{version}\"\n"),
            ),
            (
                TRAY_MANIFEST,
                format!("[package]\nversion = \"{version}\"\n"),
            ),
            (TRAY_SETTINGS, format!("{{\"version\": \"{version}\"}}")),
            (NODE_PACKAGE, format!("{{\"version\": \"{version}\"}}")),
            (
                NODE_LOCK,
                format!(
                    "{{\"version\": \"{version}\", \"packages\": \
                     {{\"\": {{\"version\": \"{version}\"}}}}}}"
                ),
            ),
            (LOCK, lock.clone()),
            (TRAY_LOCK, lock),
        ]
    }

    fn repository(version: &str) -> TestRepository {
        let repository = TestRepository::new();
        for (file, text) in files(version) {
            repository.track(file, &text);
        }
        repository
    }

    fn problems(repository: &TestRepository) -> Vec<String> {
        find_version_problems(repository.root()).unwrap()
    }

    #[test]
    fn passes_when_every_place_has_the_same_version() {
        assert!(problems(&repository("0.1.2")).is_empty());
    }

    #[test]
    fn names_the_one_file_that_differs() {
        let old = files("0.1.1");
        for (file, text) in old.iter().filter(|(file, _)| *file != MANIFEST) {
            let repository = repository("0.1.2");
            repository.write(file, text);
            let found = problems(&repository);
            assert!(!found.is_empty(), "{file}");
            for problem in found {
                assert!(problem.starts_with(&format!("{file}: ")), "{problem}");
                assert!(problem.contains("is 0.1.1; Cargo.toml has 0.1.2"));
            }
        }
    }

    #[test]
    fn names_the_value_that_differs_inside_a_file() {
        for (file, text, name) in [
            (
                CHART,
                "version: 0.1.2\nappVersion: \"0.1.1\"\n",
                "appVersion",
            ),
            (
                NODE_LOCK,
                "{\"version\": \"0.1.2\", \"packages\": {\"\": {\"version\": \"0.1.1\"}}}",
                "version of the package itself",
            ),
            (
                LOCK,
                "[[package]]\nname = \"push-auth\"\nversion = \"0.1.1\"\n",
                "push-auth",
            ),
        ] {
            let repository = repository("0.1.2");
            repository.write(file, text);
            let expected = format!("{file}: {name} is 0.1.1;");
            let found = problems(&repository);
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(found[0].starts_with(&expected), "{found:?}");
        }
    }

    #[test]
    fn a_place_that_is_gone_is_a_problem() {
        let repository = repository("0.1.2");
        repository.remove(TRAY_SETTINGS);
        repository.write(CHART, "version: 0.1.2\n");
        let found = problems(&repository).join("\n");
        assert!(found.contains(&format!("{TRAY_SETTINGS}: version is missing")));
        assert!(found.contains(&format!("{CHART}: appVersion is missing")));
    }

    #[test]
    fn the_version_has_three_plain_numbers() {
        for version in ["0.1", "0.1.2-beta", "0.1.x", "0..1", "0.1.2.3"] {
            let found = problems(&repository(version));
            assert_eq!(found.len(), 1, "{version}: {found:?}");
            assert!(found[0].contains("not three plain numbers"), "{found:?}");
        }
    }

    #[test]
    fn a_repository_without_a_version_has_nothing_to_compare() {
        let repository = TestRepository::new();
        repository.track(MANIFEST, "[workspace]\n");
        assert!(problems(&repository).is_empty());
    }
}
