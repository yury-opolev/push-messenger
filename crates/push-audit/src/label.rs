//! Labels: short plain names, such as a tool, method, status, reason or version.
//!
//! Free text can hold anything, so agent metadata uses labels instead. A label has no spaces
//! and nothing that looks like a secret.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::redact::{Refusal, check_text};

/// The longest label, in bytes.
const MAX_LABEL: usize = 128;

/// A short plain name: ASCII letters, digits and `. _ - / : + @`, at most 128 of them.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Label(String);

impl Label {
    pub fn parse(text: &str) -> Result<Label, Refusal> {
        let plain = text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-/:+@".contains(c));
        if text.is_empty() || text.len() > MAX_LABEL || !plain {
            return Err(Refusal::NotALabel);
        }
        check_text(text)?;
        Ok(Label(text.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Label {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for Label {
    type Err = Refusal;

    fn from_str(text: &str) -> Result<Self, Refusal> {
        Label::parse(text)
    }
}

string_form!(Label);
