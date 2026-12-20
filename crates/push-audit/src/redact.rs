//! Redaction: tokens, keys, credentials and URLs with query strings never enter the trail.
//!
//! Message bodies are kept as they were sent. These checks guard the fields that agents and
//! the tray fill in: tool arguments and the destinations of outbound calls.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::validate::{authority, carries_secrets, is_host_and_port};

/// What replaces a refused value in redacted arguments.
pub const REDACTED: &str = "[redacted]";

/// Why a value may not enter the trail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("a URL with a query string, fragment or credentials")]
    UrlWithSecrets,
    #[error("a bearer or basic credential")]
    BearerToken,
    #[error("a JSON web token")]
    WebToken,
    #[error("a service token or access key")]
    ServiceToken,
    #[error("a private key")]
    PrivateKey,
    #[error("a secret assigned to a name such as password or token")]
    SecretAssignment,
    #[error("a value under a name such as authorization, password or token")]
    SecretName,
    #[error("a float")]
    Float,
    #[error("not a host name with an optional port")]
    NotAHost,
    #[error("not a short plain name")]
    NotALabel,
}

/// Prefixes of well-known service tokens and keys, with the shortest length they have.
const TOKEN_PREFIXES: [(&str, usize); 12] = [
    ("ghp_", 20),
    ("gho_", 20),
    ("ghs_", 20),
    ("ghu_", 20),
    ("github_pat_", 20),
    ("glpat-", 20),
    ("xoxa-", 15),
    ("xoxb-", 15),
    ("xoxp-", 15),
    ("sk-", 20),
    ("AKIA", 20),
    ("AIza", 30),
];

/// Names whose values are secrets, in lowercase.
const SECRET_NAMES: [&str; 13] = [
    "authorization",
    "cookie",
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "api-key",
    "credential",
    "private_key",
    "accountkey",
    "signature",
];

/// Whether a text may enter the trail.
pub fn check_text(text: &str) -> Result<(), Refusal> {
    if text.to_ascii_lowercase().contains("private key-----") {
        return Err(Refusal::PrivateKey);
    }
    // URLs are found before brackets split them, so `http://[::1]/?q` stays one URL.
    let spans = text.split(|c: char| c.is_whitespace() || "\"'<>".contains(c));
    if spans.flat_map(urls).any(carries_secrets) {
        return Err(Refusal::UrlWithSecrets);
    }
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || "\"'<>()[]{},".contains(c))
        .filter(|word| !word.is_empty())
        .collect();
    for (index, word) in words.iter().enumerate() {
        check_word(word)?;
        if is_credential_scheme(word) && words.get(index + 1).is_some_and(|next| is_token(next)) {
            return Err(Refusal::BearerToken);
        }
    }
    if has_secret_assignment(&text.to_ascii_lowercase()) {
        return Err(Refusal::SecretAssignment);
    }
    Ok(())
}

/// Each URL in a span, from its scheme up to the scheme of the next URL. So
/// `http://a/,http://user@b/` gives two URLs, each with its own authority.
fn urls(span: &str) -> Vec<&str> {
    let starts: Vec<usize> = span
        .match_indices("://")
        .map(|(separator, _)| scheme_start(span, separator))
        .collect();
    let ends = starts.iter().skip(1).copied().chain([span.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|(start, end)| &span[*start..end])
        .collect()
}

/// Where the scheme before a `://` begins.
fn scheme_start(span: &str, separator: usize) -> usize {
    span[..separator]
        .char_indices()
        .rev()
        .find(|(_, c)| !(c.is_ascii_alphanumeric() || "+.-".contains(*c)))
        .map_or(0, |(index, c)| index + c.len_utf8())
}

fn check_word(word: &str) -> Result<(), Refusal> {
    if word.starts_with("eyJ") && word.split('.').filter(|part| !part.is_empty()).count() == 3 {
        return Err(Refusal::WebToken);
    }
    let service_token = TOKEN_PREFIXES
        .iter()
        .any(|(prefix, length)| word.starts_with(prefix) && word.len() >= *length);
    if service_token {
        return Err(Refusal::ServiceToken);
    }
    Ok(())
}

fn is_credential_scheme(word: &str) -> bool {
    word.eq_ignore_ascii_case("bearer") || word.eq_ignore_ascii_case("basic")
}

fn is_token(word: &str) -> bool {
    word.len() >= 16
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._~+/=".contains(c))
}

/// Whether a secret name is followed by `=` or `:`, perhaps after quotes and spaces.
fn has_secret_assignment(lowercase: &str) -> bool {
    SECRET_NAMES.iter().any(|name| {
        lowercase.match_indices(name).any(|(index, _)| {
            lowercase[index + name.len()..]
                .trim_start_matches(['"', '\'', ' '])
                .starts_with(['=', ':'])
        })
    })
}

fn is_secret_name(key: &str) -> bool {
    let lowercase = key.to_ascii_lowercase();
    SECRET_NAMES.iter().any(|name| lowercase.contains(name))
}

/// Whether a JSON value may enter the trail: no secret texts or keys, no secret names, no
/// floats.
pub fn check_value(value: &Value) -> Result<(), Refusal> {
    match value {
        Value::Object(map) => map.iter().try_for_each(|(key, item)| {
            check_text(key)?;
            if is_secret_name(key) && item != REDACTED {
                return Err(Refusal::SecretName);
            }
            check_value(item)
        }),
        Value::Array(items) => items.iter().try_for_each(check_value),
        Value::String(text) => check_text(text),
        Value::Number(number) if number.is_f64() => Err(Refusal::Float),
        _ => Ok(()),
    }
}

/// The value with every refused text and every value under a secret name replaced, and
/// floats written as text. An entry whose key is refused is dropped.
fn redact(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(map.into_iter().filter_map(redact_entry).collect()),
        Value::Array(items) => Value::Array(items.into_iter().map(redact).collect()),
        Value::String(text) if check_text(&text).is_err() => Value::from(REDACTED),
        Value::Number(number) if number.is_f64() => Value::from(number.to_string()),
        other => other,
    }
}

fn redact_entry((key, item): (String, Value)) -> Option<(String, Value)> {
    if check_text(&key).is_err() {
        None
    } else if is_secret_name(&key) {
        Some((key, Value::from(REDACTED)))
    } else {
        Some((key, redact(item)))
    }
}

/// Tool or MCP arguments, safe for the trail.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Value", into = "Value")]
pub struct Arguments(Value);

impl Arguments {
    /// The arguments with secrets replaced by `[redacted]` and floats written as text.
    pub fn redacted(value: Value) -> Arguments {
        Arguments(redact(value))
    }

    pub fn as_value(&self) -> &Value {
        &self.0
    }
}

impl TryFrom<Value> for Arguments {
    type Error = Refusal;

    fn try_from(value: Value) -> Result<Self, Refusal> {
        check_value(&value).map(|()| Arguments(value))
    }
}

impl From<Arguments> for Value {
    fn from(arguments: Arguments) -> Self {
        arguments.0
    }
}

/// Where an outbound call went: a host with an optional port, nothing more.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Destination(String);

impl Destination {
    /// The host and port of a URL or of a bare host. A URL with a query string, fragment or
    /// credentials is refused rather than cut down, so the caller notices.
    pub fn parse(text: &str) -> Result<Destination, Refusal> {
        if carries_secrets(text) {
            return Err(Refusal::UrlWithSecrets);
        }
        let host = authority(text);
        if !is_host_and_port(host) {
            return Err(Refusal::NotAHost);
        }
        Ok(Destination(host.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Destination {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for Destination {
    type Err = Refusal;

    fn from_str(text: &str) -> Result<Self, Refusal> {
        Destination::parse(text)
    }
}

string_form!(Destination);
