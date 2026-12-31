//! `PUSH_COMPUTERS` and the settings of computers (docs/computers.md).

use super::ConfigError;
use crate::agent_key::AgentKeySettings;
use crate::computers::ComputerSettings;

const PER_USER: &str = "PUSH_COMPUTERS_PER_USER";
const UNUSED_DAYS: &str = "PUSH_COMPUTER_UNUSED_DAYS";
const OWNER_DAYS: &str = "PUSH_COMPUTER_OWNER_SIGN_IN_DAYS";
const OPEN_SESSIONS: &str = "PUSH_COMPUTER_OPEN_SESSIONS";
const NEW_SESSIONS: &str = "PUSH_COMPUTER_NEW_SESSIONS_PER_HOUR";
const ARCHIVE_DAYS: &str = "PUSH_COMPUTER_SESSION_ARCHIVE_DAYS";
const WEB_URL: &str = "PUSH_COMPUTER_WEB_URL";
const TYPED_CODES: &str = "PUSH_COMPUTER_TYPED_CODES";
const MOST_DAYS: u16 = 3650;

type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The rules for computers, or none unless `PUSH_COMPUTERS` is `1`. The audience and the
/// longest session are those of the agents' keys.
pub(crate) fn computers(
    lookup: Lookup<'_>,
    public_url: &str,
) -> Result<Option<ComputerSettings>, ConfigError> {
    if !switch(lookup, "PUSH_COMPUTERS", false)? {
        return Ok(None);
    }
    let web_url = web_url(lookup)?;
    let typed_codes = switch(lookup, TYPED_CODES, true)?;
    if !typed_codes && web_url.is_none() {
        let reason = format!("without {WEB_URL} no way to connect a computer would be left");
        return Err(invalid(TYPED_CODES, "0", reason));
    }
    let keys = AgentKeySettings::from_lookup(lookup, public_url)?;
    let default = ComputerSettings::for_audience(&keys.audience);
    Ok(Some(ComputerSettings {
        web_url,
        typed_codes,
        per_person: number(lookup, PER_USER, default.per_person, (1, 100))?,
        unused_days: number(lookup, UNUSED_DAYS, default.unused_days, (1, MOST_DAYS))?,
        owner_sign_in_days: number(
            lookup,
            OWNER_DAYS,
            default.owner_sign_in_days,
            (0, MOST_DAYS),
        )?,
        open_sessions: number(lookup, OPEN_SESSIONS, default.open_sessions, (1, 1000))?,
        new_sessions_per_hour: number(
            lookup,
            NEW_SESSIONS,
            default.new_sessions_per_hour,
            (1, 1000),
        )?,
        archive_days: number(lookup, ARCHIVE_DAYS, default.archive_days, (1, MOST_DAYS))?,
        max_session: keys.max_session,
        audience: keys.audience,
    }))
}

fn switch(lookup: Lookup<'_>, name: &'static str, default: bool) -> Result<bool, ConfigError> {
    match lookup(name).as_deref().map(str::trim) {
        None | Some("") => Ok(default),
        Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(other) => Err(invalid(name, other, "expected 0 or 1".to_owned())),
    }
}

fn number(
    lookup: Lookup<'_>,
    name: &'static str,
    default: u16,
    (least, most): (u16, u16),
) -> Result<u16, ConfigError> {
    let Some(value) = lookup(name).filter(|value| !value.trim().is_empty()) else {
        return Ok(default);
    };
    let number = value.trim().parse().ok();
    number
        .filter(|number| (least..=most).contains(number))
        .ok_or_else(|| {
            let reason = format!("use a whole number from {least} to {most}");
            invalid(name, &value, reason)
        })
}

/// The address of the web app, without a trailing `/`. A browser opens it with secrets in the
/// fragment, so only this computer may do without TLS.
fn web_url(lookup: Lookup<'_>) -> Result<Option<String>, ConfigError> {
    let Some(value) = lookup(WEB_URL).filter(|value| !value.trim().is_empty()) else {
        return Ok(None);
    };
    let url = value.trim().trim_end_matches('/');
    let is_plain = url.bytes().all(|byte| byte.is_ascii_graphic()) && !url.contains(['?', '#']);
    let host = ["https://", "http://localhost:", "http://127.0.0.1:"]
        .iter()
        .find_map(|start| url.strip_prefix(start));
    if is_plain && host.is_some_and(|host| !host.is_empty()) {
        Ok(Some(url.to_owned()))
    } else {
        let reason = "use an https:// address without a query or a fragment".to_owned();
        Err(invalid(WEB_URL, &value, reason))
    }
}

fn invalid(name: &'static str, value: &str, reason: String) -> ConfigError {
    ConfigError::Invalid {
        name,
        value: value.to_owned(),
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(set: &[(&str, &str)]) -> Result<Option<ComputerSettings>, ConfigError> {
        let lookup = |asked: &str| {
            let found = set.iter().find(|(name, _)| *name == asked);
            found.map(|(_, value)| (*value).to_owned())
        };
        computers(&lookup, "https://api.example.com/")
    }

    const ON: (&str, &str) = ("PUSH_COMPUTERS", "1");

    #[test]
    fn computers_are_off_until_asked_for() {
        assert_eq!(read(&[]), Ok(None));
        assert_eq!(
            read(&[("PUSH_COMPUTERS", "0"), (UNUSED_DAYS, "none")]),
            Ok(None)
        );
        let error = read(&[("PUSH_COMPUTERS", "yes")]).unwrap_err().to_string();
        assert!(error.starts_with("PUSH_COMPUTERS="), "{error}");
    }

    #[test]
    fn the_defaults_are_those_of_the_documentation() {
        let settings = read(&[ON]).unwrap().unwrap();
        assert_eq!(
            settings,
            ComputerSettings::for_audience("https://api.example.com")
        );
        assert_eq!((settings.per_person, settings.unused_days), (10, 90));
        assert_eq!(settings.owner_sign_in_days, 30);
        assert_eq!(
            (settings.open_sessions, settings.new_sessions_per_hour),
            (50, 30)
        );
        assert_eq!(settings.archive_days, 7);
    }

    #[test]
    fn every_setting_is_read_and_kept_in_its_range() {
        let settings = read(&[
            ON,
            ("PUSH_AUTH_AGENT_KEY_AUDIENCE", "push"),
            (PER_USER, "100"),
            (UNUSED_DAYS, "3650"),
            (OWNER_DAYS, "0"),
            (OPEN_SESSIONS, "1000"),
            (NEW_SESSIONS, "1"),
            (ARCHIVE_DAYS, "2"),
            ("PUSH_AUTH_AGENT_KEY_MAX_SESSION_HOURS", "2"),
            (WEB_URL, "https://chat.example.com/"),
            (TYPED_CODES, "0"),
        ]);
        let expected = ComputerSettings {
            audience: "push".to_owned(),
            web_url: Some("https://chat.example.com".to_owned()),
            typed_codes: false,
            per_person: 100,
            unused_days: 3650,
            owner_sign_in_days: 0,
            open_sessions: 1000,
            new_sessions_per_hour: 1,
            archive_days: 2,
            max_session: std::time::Duration::from_secs(2 * 3600),
        };
        assert_eq!(settings, Ok(Some(expected)));
        for (name, value) in [
            (PER_USER, "0"),
            (PER_USER, "101"),
            (UNUSED_DAYS, "0"),
            (UNUSED_DAYS, "3651"),
            (OWNER_DAYS, "3651"),
            (OWNER_DAYS, "-1"),
            (OPEN_SESSIONS, "0"),
            (NEW_SESSIONS, "1001"),
            (ARCHIVE_DAYS, "0"),
            (TYPED_CODES, "no"),
            (TYPED_CODES, "0"),
            (WEB_URL, "http://chat.example.com"),
            (WEB_URL, "https://"),
            (WEB_URL, "https://chat.example.com/?a=b"),
            (WEB_URL, "https://chat.example.com/#a"),
            (WEB_URL, "https://chat .example.com"),
        ] {
            let error = read(&[ON, (name, value)]).unwrap_err().to_string();
            assert!(error.starts_with(name), "{name}={value}: {error}");
        }
        let local = read(&[ON, (WEB_URL, "http://localhost:5173")])
            .unwrap()
            .unwrap();
        assert_eq!(local.web_url.as_deref(), Some("http://localhost:5173"));
    }
}
