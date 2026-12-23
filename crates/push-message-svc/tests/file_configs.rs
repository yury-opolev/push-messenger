//! The cases the Helm chart's tests render (deploy/helm/test-attachment-files.py): what the
//! chart accepts, the service accepts; what it refuses, the service refuses by name.

use std::collections::HashMap;

use push_message_svc::{ConfigError, FilesConfig};
use serde_json::Value;

fn cases() -> Value {
    serde_json::from_str(include_str!("fixtures/file-configs.json")).unwrap()
}

fn environment(case: &Value) -> HashMap<String, String> {
    case["env"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned()))
        .collect()
}

fn config(case: &Value) -> Result<FilesConfig, ConfigError> {
    let variables = environment(case);
    FilesConfig::from_lookup(&|name| variables.get(name).cloned())
}

#[test]
fn the_groups_the_chart_lists_are_the_groups_a_policy_accepts() {
    let groups: Vec<String> = cases()["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|group| group.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(groups, push_media::files::group_names());
}

#[test]
fn what_the_chart_renders_the_service_accepts() {
    let cases = cases();
    for case in cases["valid"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let files = config(case).unwrap_or_else(|error| panic!("{name}: {error}"));
        if name == "the defaults" {
            assert_eq!(files, FilesConfig::default());
        }
    }
}

#[test]
fn what_the_chart_refuses_the_service_refuses_by_variable() {
    let cases = cases();
    for case in cases["invalid"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let expected = case["variable"].as_str().unwrap();
        match config(case) {
            Err(ConfigError::Invalid { name: variable, .. }) => {
                assert_eq!(variable, expected, "{name}");
            }
            other => panic!("{name}: expected a refusal of {expected}, got {other:?}"),
        }
    }
}
