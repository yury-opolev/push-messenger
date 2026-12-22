//! The configured OpenID providers: one JSON list of at most five. Every mistake is an
//! error that names the provider's place in the list and the field, never the value.

use std::fmt;
use std::time::Duration;

use reqwest::Url;
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::identity::{
    AGENT_PROVIDERS, ENTRA_PROVIDER, MAX_ISSUER_CHARS, MAX_SESSION_LIMIT, RESERVED_PROVIDER_IDS,
    is_provider_id,
};

/// Most providers in one list.
const MAX_PROVIDERS: usize = 5;

/// One provider whose ID tokens are accepted. [`OidcSettings::parse_list`] checks every
/// value; of settings built in another way only the addresses are checked, by
/// [`super::OidcSignIn::new`]. `Debug` shows the id only.
#[derive(Clone, PartialEq, Eq)]
pub struct OidcSettings {
    /// The provider id: the sign-in route is `/v1/auth/{id}`.
    pub id: String,
    /// The `iss` of its tokens, compared letter by letter.
    pub issuer: String,
    /// Where it publishes its signing keys.
    pub jwks_url: String,
    /// The apps whose ID tokens are accepted: their `aud`, and their `azp` if there is one.
    pub client_ids: Vec<String>,
    /// How long a device signed in through it stays signed in.
    pub max_session: Duration,
}

impl fmt::Debug for OidcSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OidcSettings")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// An entry as written. The values have any type here, so that serde's errors are only
/// about field names and never show a value.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: Value,
    issuer: Value,
    jwks_url: Value,
    client_ids: Value,
    max_session_hours: Value,
}

impl OidcSettings {
    /// The providers in `json`, e.g. `[{"id": "google", "issuer": "https://…", "jwks_url":
    /// "https://…", "client_ids": ["…"], "max_session_hours": 720}]`.
    pub fn parse_list(json: &str) -> Result<Vec<Self>, String> {
        let entries: Vec<&RawValue> = serde_json::from_str(json)
            .ok()
            .filter(|entries: &Vec<&RawValue>| {
                entries.iter().all(|entry| entry.get().starts_with('{'))
            })
            .ok_or("must be a JSON list of objects")?;
        if entries.len() > MAX_PROVIDERS {
            return Err(format!("must hold at most {MAX_PROVIDERS} providers"));
        }
        let mut providers: Vec<Self> = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            let provider = Entry::read(entry.get())
                .and_then(|entry| Ok(entry.settings(&providers)?))
                .map_err(|problem| format!("provider {}: {problem}", index + 1))?;
            providers.push(provider);
        }
        Ok(providers)
    }

    /// Whether both addresses are clean `https` ones, and the issuer fits the account store.
    pub(super) fn check_addresses(&self) -> Result<(), &'static str> {
        let is_issuer = is_https_address(&self.issuer)
            && !self.issuer.contains('?')
            && self.issuer.chars().count() <= MAX_ISSUER_CHARS;
        if !is_issuer {
            return Err(
                "issuer must be an https address of at most 256 characters, without a user, a query or a fragment",
            );
        }
        if !is_https_address(&self.jwks_url) {
            return Err("jwks_url must be an https address without a user or a fragment");
        }
        Ok(())
    }

    /// Whether tokens made for the app `client_id` are accepted.
    pub(super) fn accepts(&self, client_id: &str) -> bool {
        self.client_ids.iter().any(|known| known == client_id)
    }
}

impl Entry {
    fn read(json: &str) -> Result<Self, String> {
        serde_json::from_str(json).map_err(|error| error.to_string())
    }

    /// The checked settings; `earlier` are the providers before this one.
    fn settings(&self, earlier: &[OidcSettings]) -> Result<OidcSettings, &'static str> {
        let id = free_id(&self.id)?;
        if earlier.iter().any(|provider| provider.id == id) {
            return Err("id is used twice");
        }
        // Anything but a text is no address either.
        let address = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let settings = OidcSettings {
            id,
            issuer: address(&self.issuer),
            jwks_url: address(&self.jwks_url),
            client_ids: client_ids(&self.client_ids)?,
            max_session: max_session(&self.max_session_hours)?,
        };
        settings.check_addresses()?;
        Ok(settings)
    }
}

/// A provider id that no built-in sign-in and no route of its own uses.
fn free_id(value: &Value) -> Result<String, &'static str> {
    let id = value
        .as_str()
        .filter(|id| is_provider_id(id))
        .ok_or("id must be 1 to 32 lower-case letters, digits or -, and start with a letter")?;
    if id == ENTRA_PROVIDER || AGENT_PROVIDERS.contains(&id) || RESERVED_PROVIDER_IDS.contains(&id)
    {
        return Err("id is taken by a part of this service: choose another");
    }
    Ok(id.to_owned())
}

/// Whether `address` is a clean `https` one as written. Parsing a URL drops spaces and
/// mends the slashes after `https:`, so both are looked at first.
fn is_https_address(address: &str) -> bool {
    let is_written_well = is_one_word(address)
        && address
            .strip_prefix("https://")
            .is_some_and(|rest| !rest.starts_with(['/', '\\']));
    is_written_well
        && Url::parse(address).is_ok_and(|url| {
            url.username().is_empty() && url.password().is_none() && url.fragment().is_none()
        })
}

fn client_ids(value: &Value) -> Result<Vec<String>, &'static str> {
    value
        .as_array()
        .filter(|ids| !ids.is_empty())
        .and_then(|ids| {
            ids.iter()
                .map(|id| id.as_str().filter(|id| is_one_word(id)).map(str::to_owned))
                .collect()
        })
        .ok_or("client_ids must be a list of at least one client id, each a text without spaces")
}

fn max_session(value: &Value) -> Result<Duration, &'static str> {
    value
        .as_u64()
        .and_then(|hours| hours.checked_mul(3600))
        .map(Duration::from_secs)
        .filter(|session| !session.is_zero() && *session <= MAX_SESSION_LIMIT)
        .ok_or("max_session_hours must be a whole number from 1 to 720")
}

/// Whether `text` has at least one character, and no space or control character.
fn is_one_word(text: &str) -> bool {
    !text.is_empty() && !text.chars().any(|c| c.is_whitespace() || c.is_control())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn google() -> Value {
        json!({
            "id": "google",
            "issuer": "https://accounts.example.com",
            "jwks_url": "https://keys.example.com/certs?v=3",
            "client_ids": ["web-app"],
            "max_session_hours": 720,
        })
    }

    fn with(name: &str, value: Value) -> Value {
        let mut provider = google();
        provider[name] = value;
        provider
    }

    fn parse(providers: &[Value]) -> Result<Vec<OidcSettings>, String> {
        OidcSettings::parse_list(&json!(providers).to_string())
    }

    /// Asserts that a second provider with `name` set to `value` is refused, by a text
    /// that names the field and does not show the value.
    fn assert_refused(name: &str, value: Value) {
        let shown = match &value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        let other = with("id", json!("other"));
        assert!(parse(&[other.clone(), google()]).is_ok());
        let error = parse(&[other, with(name, value)]).expect_err(&shown);
        assert!(error.contains(&format!("provider 2: {name} ")), "{error}");
        assert!(shown.len() < 3 || !error.contains(&shown), "{error}");
    }

    #[test]
    fn a_good_list_keeps_its_order() {
        let apple = json!({
            "id": "apple",
            "issuer": "https://id.example.com",
            "jwks_url": "https://id.example.com/keys",
            "client_ids": ["com.example.web", "com.example.app"],
            "max_session_hours": 1,
        });
        let list = parse(&[google(), apple]).unwrap();
        assert_eq!(
            list,
            [
                OidcSettings {
                    id: "google".to_owned(),
                    issuer: "https://accounts.example.com".to_owned(),
                    jwks_url: "https://keys.example.com/certs?v=3".to_owned(),
                    client_ids: vec!["web-app".to_owned()],
                    max_session: Duration::from_secs(720 * 3600),
                },
                OidcSettings {
                    id: "apple".to_owned(),
                    issuer: "https://id.example.com".to_owned(),
                    jwks_url: "https://id.example.com/keys".to_owned(),
                    client_ids: vec!["com.example.web".to_owned(), "com.example.app".to_owned()],
                    max_session: Duration::from_secs(3600),
                },
            ]
        );
        assert_eq!(OidcSettings::parse_list(" [] "), Ok(Vec::new()));
    }

    #[test]
    fn five_providers_are_the_most() {
        let several = |count: usize| -> Vec<Value> {
            (0..count)
                .map(|n| with("id", json!(format!("p{n}"))))
                .collect()
        };
        assert_eq!(parse(&several(5)).unwrap().len(), 5);
        let error = parse(&several(6)).unwrap_err();
        assert!(error.contains("at most 5 providers"), "{error}");
    }

    #[test]
    fn an_id_is_used_once() {
        let error = parse(&[google(), google()]).unwrap_err();
        assert!(error.contains("provider 2: id "), "{error}");
    }

    #[test]
    fn an_id_is_a_provider_id() {
        for id in ["Bad", "", "9x", "a/b"] {
            assert_refused("id", json!(id));
        }
        assert_refused("id", json!(["google"]));
    }

    #[test]
    fn an_id_is_no_built_in_provider_and_no_route() {
        assert_refused("id", json!("entra"));
        for id in RESERVED_PROVIDER_IDS.iter().chain(AGENT_PROVIDERS) {
            assert_refused("id", json!(id));
        }
    }

    #[test]
    fn both_addresses_are_https() {
        for name in ["issuer", "jwks_url"] {
            for address in [
                "http://accounts.example.com",
                "http://127.0.0.1",
                "accounts.example.com",
                "https:accounts.example.com",
                "https:/accounts.example.com",
                "https:///accounts.example.com",
                " https://accounts.example.com",
                "https://somebody@accounts.example.com",
                "https://:word@accounts.example.com",
                "https://accounts.example.com/#part",
            ] {
                assert_refused(name, json!(address));
            }
            assert_refused(name, json!(7));
        }
        assert_refused("issuer", json!("https://accounts.example.com/?a=b"));
    }

    #[test]
    fn an_issuer_fits_the_account_store() {
        let longest = format!("https://example.com/{}", "a".repeat(236));
        assert!(parse(&[with("issuer", json!(longest))]).is_ok());
        assert_refused("issuer", json!(format!("{longest}a")));
    }

    #[test]
    fn there_is_a_client_id() {
        assert_refused("client_ids", json!([]));
        assert_refused("client_ids", json!([""]));
        assert_refused("client_ids", json!(["web-app", "web app"]));
        assert_refused("client_ids", json!("web-app"));
        assert_refused("client_ids", json!([77]));
    }

    #[test]
    fn a_session_lasts_1_to_720_hours() {
        for hours in [json!(0), json!(721), json!(-5), json!(2.5), json!("24")] {
            assert_refused("max_session_hours", hours);
        }
    }

    #[test]
    fn a_field_that_is_unknown_missing_or_given_twice_is_named() {
        let other = with("id", json!("other"));
        let error =
            parse(&[other.clone(), with("client_secret", json!("hidden-word"))]).unwrap_err();
        assert!(
            error.contains("provider 2: unknown field `client_secret`"),
            "{error}"
        );
        assert!(!error.contains("hidden-word"), "{error}");

        let mut incomplete = google();
        incomplete.as_object_mut().unwrap().remove("client_ids");
        let error = parse(&[other.clone(), incomplete]).unwrap_err();
        assert!(
            error.contains("provider 2: missing field `client_ids`"),
            "{error}"
        );

        let twice = format!(
            "[{other},{{\"issuer\":\"hidden-word\",{}]",
            &google().to_string()[1..]
        );
        let error = OidcSettings::parse_list(&twice).unwrap_err();
        assert!(
            error.contains("provider 2: duplicate field `issuer`"),
            "{error}"
        );
        assert!(!error.contains("hidden-word"), "{error}");
    }

    #[test]
    fn anything_but_a_list_of_objects_is_refused_without_showing_it() {
        for text in [
            "",
            "hidden-word",
            "\"hidden-word\"",
            "{}",
            "[\"hidden-word\"]",
            "[[]]",
        ] {
            let error = OidcSettings::parse_list(text).unwrap_err();
            assert!(error.contains("a JSON list of objects"), "{error}");
            assert!(!error.contains("hidden-word"), "{error}");
        }
    }

    #[test]
    fn debug_shows_the_id_only() {
        let shown = format!("{:?}", parse(&[google()]).unwrap());
        assert!(shown.contains("google"), "{shown}");
        assert!(!shown.contains("example.com"), "{shown}");
        assert!(!shown.contains("web-app"), "{shown}");
    }
}
