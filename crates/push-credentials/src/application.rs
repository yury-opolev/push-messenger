//! Startup-only application keys, separate from datastore authentication.

use crate::ConfigProblem;

/// Reads an application secret from `name` or its `_FILE` alternative.
///
/// Direct values are unchanged (an empty value remains unset). Files must contain
/// nonempty UTF-8; only terminal CR/LF bytes are removed. Both variables being set,
/// even to empty strings, is an error. Errors never include values or file paths.
/// Files are read once here; with `PUSH_SECRET_RELOAD=true` the services reread the
/// reloadable ones through [`crate::SecretReloader`].
pub fn application_secret(
    lookup: &dyn Fn(&str) -> Option<String>,
    name: &'static str,
) -> Result<Option<String>, ConfigProblem> {
    let value = lookup(name);
    let file = lookup(&format!("{name}_FILE"));
    let invalid = |reason: &str| ConfigProblem::Invalid {
        name,
        reason: reason.to_owned(),
    };
    match (value, file) {
        (Some(_), Some(_)) => Err(invalid("set the value or its _FILE alternative, not both")),
        (value, None) => Ok(value.filter(|value| !value.is_empty())),
        (None, Some(path)) => match read_secret_file(std::path::Path::new(&path)) {
            Ok(value) => Ok(Some(value)),
            Err(SecretFileError::Unreadable) => {
                Err(invalid("_FILE must name a readable UTF-8 file"))
            }
            Err(SecretFileError::Empty) => Err(invalid("_FILE must contain a nonempty secret")),
        },
    }
}

/// Why a secret file was not usable. Never carries the path or the contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SecretFileError {
    Unreadable,
    Empty,
}

/// A secret file's contents: nonempty UTF-8 without terminal CR/LF bytes.
pub(crate) fn read_secret_file(path: &std::path::Path) -> Result<String, SecretFileError> {
    let contents = std::fs::read_to_string(path).map_err(|_| SecretFileError::Unreadable)?;
    let value = contents.trim_end_matches(['\r', '\n']);
    if value.is_empty() {
        return Err(SecretFileError::Empty);
    }
    Ok(value.to_owned())
}

/// Like [`application_secret`], but absence is an error.
pub fn required_application_secret(
    lookup: &dyn Fn(&str) -> Option<String>,
    name: &'static str,
) -> Result<String, ConfigProblem> {
    application_secret(lookup, name)?.ok_or(ConfigProblem::Missing(name))
}

/// Whether the opt-in secret overlap mode (`PUSH_SECRET_OVERLAP`) is enabled.
///
/// Unset or `false` keeps single-primary behavior; only `true` and `false` are valid.
pub fn secret_overlap(lookup: &dyn Fn(&str) -> Option<String>) -> Result<bool, ConfigProblem> {
    const NAME: &str = "PUSH_SECRET_OVERLAP";
    match lookup(NAME).as_deref() {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(_) => Err(ConfigProblem::Invalid {
            name: NAME,
            reason: "must be true or false".to_owned(),
        }),
    }
}

/// Reads the secondary (standby) value of `primary` from `secondary` or its `_FILE`.
///
/// With `overlap` and a configured primary the secondary is required and nonempty.
/// Otherwise it must be absent, so a stray standby is never silently ignored. Errors
/// never include values or file paths.
pub fn secondary_application_secret(
    lookup: &dyn Fn(&str) -> Option<String>,
    primary: &'static str,
    secondary: &'static str,
    overlap: bool,
    primary_set: bool,
) -> Result<Option<String>, ConfigProblem> {
    if overlap && primary_set {
        return required_application_secret(lookup, secondary).map(Some);
    }
    if lookup(secondary).is_none() && lookup(&format!("{secondary}_FILE")).is_none() {
        return Ok(None);
    }
    let reason = if overlap {
        format!("requires {primary} to be set")
    } else {
        "requires PUSH_SECRET_OVERLAP=true".to_owned()
    };
    Err(ConfigProblem::Invalid {
        name: secondary,
        reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAME: &str = "PUSH_APPLICATION_KEY";

    #[test]
    fn direct_values_are_unchanged_and_absence_keeps_optional_semantics() {
        for value in ["base64==", " spaces \n", "\r\n", ""] {
            let lookup = |name: &str| (name == NAME).then(|| value.to_owned());
            assert_eq!(
                application_secret(&lookup, NAME).unwrap(),
                (!value.is_empty()).then(|| value.to_owned())
            );
        }
        assert_eq!(application_secret(&|_| None, NAME).unwrap(), None);
        assert_eq!(
            required_application_secret(&|_| None, NAME),
            Err(ConfigProblem::Missing(NAME))
        );
        for value in ["", "sensitive-direct-value"] {
            let error = application_secret(&|_| Some(value.to_owned()), NAME).unwrap_err();
            assert!(!format!("{error:?}").contains("sensitive-direct-value"));
        }
    }

    #[test]
    fn files_remove_terminal_newlines_only_and_never_encode_or_decode() {
        let directory = std::path::PathBuf::from("target")
            .join(format!("credentials-mounted-keys-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join("key");
        let lookup = |name: &str| {
            (name == "PUSH_APPLICATION_KEY_FILE").then(|| file.to_str().unwrap().to_owned())
        };
        for (contents, expected) in [
            ("base64==", "base64=="),
            ("base64==\n", "base64=="),
            ("base64==\r\n\r\n", "base64=="),
            (
                " leading and trailing space \t\r\n",
                " leading and trailing space \t",
            ),
            ("embedded\nnewline\n", "embedded\nnewline"),
        ] {
            std::fs::write(&file, contents).unwrap();
            assert_eq!(
                application_secret(&lookup, NAME).unwrap().as_deref(),
                Some(expected)
            );
        }
        for contents in [b"".as_slice(), b"\r\n", &[0xff, 0xfe]] {
            std::fs::write(&file, contents).unwrap();
            assert!(application_secret(&lookup, NAME).is_err());
        }
        std::fs::remove_file(&file).unwrap();
        assert!(application_secret(&lookup, NAME).is_err());
        std::fs::create_dir(&file).unwrap();
        assert!(application_secret(&lookup, NAME).is_err());
        assert!(application_secret(&|_| Some(String::new()), NAME).is_err());
        assert!(
            application_secret(
                &|name| (name == "PUSH_APPLICATION_KEY_FILE").then(String::new),
                NAME,
            )
            .is_err()
        );
        std::fs::remove_dir_all(&directory).unwrap();
    }

    const PRIMARY: &str = "PUSH_X";
    const SECONDARY: &str = "PUSH_X_SECONDARY";

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn overlap_flag_defaults_off_and_rejects_other_words() {
        assert_eq!(secret_overlap(&env(&[])), Ok(false));
        assert_eq!(
            secret_overlap(&env(&[("PUSH_SECRET_OVERLAP", "false")])),
            Ok(false)
        );
        assert_eq!(
            secret_overlap(&env(&[("PUSH_SECRET_OVERLAP", "true")])),
            Ok(true)
        );
        for word in ["yes", "1", "TRUE", ""] {
            assert!(
                matches!(
                    secret_overlap(&env(&[("PUSH_SECRET_OVERLAP", word)])),
                    Err(ConfigProblem::Invalid {
                        name: "PUSH_SECRET_OVERLAP",
                        ..
                    })
                ),
                "{word:?} must be refused"
            );
        }
    }

    #[test]
    fn secondary_is_required_with_overlap_and_a_primary() {
        let missing = secondary_application_secret(&env(&[]), PRIMARY, SECONDARY, true, true);
        assert_eq!(missing, Err(ConfigProblem::Missing(SECONDARY)));
        let empty =
            secondary_application_secret(&env(&[(SECONDARY, "")]), PRIMARY, SECONDARY, true, true);
        assert_eq!(empty, Err(ConfigProblem::Missing(SECONDARY)));
        let direct = secondary_application_secret(
            &env(&[(SECONDARY, "second")]),
            PRIMARY,
            SECONDARY,
            true,
            true,
        );
        assert_eq!(direct, Ok(Some("second".to_owned())));
        assert_eq!(
            secondary_application_secret(&env(&[]), PRIMARY, SECONDARY, true, false),
            Ok(None)
        );
    }

    #[test]
    fn secondary_file_is_read_and_empty_or_unreadable_files_fail_without_leaking() {
        let directory = std::path::PathBuf::from("target")
            .join(format!("credentials-secondary-keys-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join("secondary-secret-path");
        let path = file.to_str().unwrap().to_owned();
        let lookup = |name: &str| (name == "PUSH_X_SECONDARY_FILE").then(|| path.clone());

        std::fs::write(&file, "second\n").unwrap();
        assert_eq!(
            secondary_application_secret(&lookup, PRIMARY, SECONDARY, true, true),
            Ok(Some("second".to_owned()))
        );
        for contents in [b"".as_slice(), b"\n", &[0xff, 0xfe]] {
            std::fs::write(&file, contents).unwrap();
            let error =
                secondary_application_secret(&lookup, PRIMARY, SECONDARY, true, true).unwrap_err();
            assert!(!format!("{error:?}").contains("secondary-secret-path"));
        }
        std::fs::remove_file(&file).unwrap();
        let error =
            secondary_application_secret(&lookup, PRIMARY, SECONDARY, true, true).unwrap_err();
        assert!(!format!("{error:?}").contains("secondary-secret-path"));
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn secondary_without_overlap_or_a_primary_is_refused_and_never_echoed() {
        let direct = [(SECONDARY, "sensitive-secondary-value")];
        let file = [("PUSH_X_SECONDARY_FILE", "sensitive/secondary/path")];
        for pairs in [&direct[..], &file[..]] {
            let disabled =
                secondary_application_secret(&env(pairs), PRIMARY, SECONDARY, false, true)
                    .unwrap_err();
            assert!(format!("{disabled:?}").contains("PUSH_SECRET_OVERLAP"));
            let orphan = secondary_application_secret(&env(pairs), PRIMARY, SECONDARY, true, false)
                .unwrap_err();
            assert!(format!("{orphan:?}").contains(PRIMARY));
            for error in [disabled, orphan] {
                let text = format!("{error:?}");
                assert!(!text.contains("sensitive"), "{text}");
            }
        }
        assert_eq!(
            secondary_application_secret(&env(&[]), PRIMARY, SECONDARY, false, true),
            Ok(None)
        );
    }

    #[test]
    fn secondary_value_and_file_together_are_refused() {
        let both = [(SECONDARY, "a"), ("PUSH_X_SECONDARY_FILE", "b")];
        assert!(secondary_application_secret(&env(&both), PRIMARY, SECONDARY, true, true).is_err());
    }
}
