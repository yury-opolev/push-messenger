use std::collections::HashMap;

use super::*;

fn config(variables: &[(&str, &str)], overlap: bool) -> Result<AttachmentsConfig, ConfigError> {
    let map: HashMap<String, String> = variables
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    AttachmentsConfig::from_lookup(&|name| map.get(name).cloned(), overlap)
}

const KEY: &str = "PUSH_ATTACHMENT_LINK_KEY";
const SECONDARY: &str = "PUSH_ATTACHMENT_LINK_KEY_SECONDARY";

fn key(fill: char) -> String {
    fill.to_string().repeat(44)
}

#[test]
fn the_debug_output_hides_the_keys_and_shows_the_file_settings() {
    let primary = key('a');
    let secondary = key('b');
    let attachments = config(&[(KEY, &primary), (SECONDARY, &secondary)], true).unwrap();
    let shown = format!("{attachments:?}");
    assert!(shown.contains("<redacted>") && shown.contains("FilesConfig"));
    assert!(!shown.contains(&primary) && !shown.contains(&secondary));
}

#[test]
fn a_bad_link_key_is_refused_by_name_without_its_value() {
    let short = "c2hvcnQ=";
    let primary = key('a');
    for (variables, overlap, name) in [
        (vec![(KEY, short)], false, KEY),
        (
            vec![(KEY, primary.as_str()), (SECONDARY, short)],
            true,
            SECONDARY,
        ),
        (
            vec![(KEY, primary.as_str()), (SECONDARY, primary.as_str())],
            true,
            SECONDARY,
        ),
    ] {
        match config(&variables, overlap) {
            Err(ConfigError::Invalid {
                name: refused,
                value,
                ..
            }) => {
                assert_eq!(refused, name);
                assert_eq!(value, "<redacted>");
            }
            other => panic!("expected a refusal of {name}, got {other:?}"),
        }
    }
}

#[test]
fn the_file_settings_are_part_of_the_attachment_settings() {
    let attachments = config(&[("PUSH_ATTACHMENT_MAX_FILE_BYTES", "5000")], false).unwrap();
    assert_eq!(attachments.files.max_bytes, 5000);
    assert!(matches!(
        config(&[("PUSH_ATTACHMENT_FILES_POLICY", "none")], false),
        Err(ConfigError::Invalid {
            name: "PUSH_ATTACHMENT_FILES_POLICY",
            ..
        })
    ));
}
