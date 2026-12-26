use std::collections::HashMap;

use super::*;
use crate::web_push::endpoint::Endpoint;

/// The private key of the example in RFC 8291, appendix A, as openssl writes a key: the same
/// bytes around it as in a file from `openssl genpkey`. Everybody knows it, so no server uses it.
const PEM: &str = "\
-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgyfWPiYE+n46HLnH0
KqZOF1fJJU3MYrct3AELtAQ+oRyhRANCAAT+M/SrDepxkU21WCP3O1SUj0EwbZIH
Mtu5pZpTKGSCIA5Zent7wmC6HCJ5mFgJkuk5cwAvMBKiiujwa7t45ewP
-----END PRIVATE KEY-----
";
/// The public key of that example.
const PUBLIC_KEY: &str =
    "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
const CONTACT: &str = "https://push.example.com";
const SETTINGS: [(&str, &str); 3] = [(ENABLED, "true"), (SUBJECT, CONTACT), (PRIVATE_KEY, PEM)];

fn read(variables: &[(&str, &str)], has_calls: bool) -> Result<Option<WebPushConfig>, ConfigError> {
    let map: HashMap<&str, &str> = variables.iter().copied().collect();
    WebPushConfig::from_lookup(&|name| map.get(name).map(ToString::to_string), has_calls)
}

/// The settings of a server with web push, with one of them changed.
fn with(name: &'static str, value: &str) -> Result<Option<WebPushConfig>, ConfigError> {
    let mut variables = SETTINGS.to_vec();
    variables.push((name, value));
    read(&variables, true)
}

/// Whether `config` takes the address of a subscription.
fn takes(config: &WebPushConfig, address: &str) -> bool {
    Endpoint::parse(address, &config.services).is_ok()
}

#[test]
fn it_is_off_without_settings_and_then_nothing_else_is_read() {
    assert_eq!(read(&[], true), Ok(None));
    assert_eq!(read(&[(ENABLED, "false")], false), Ok(None));
    assert_eq!(read(&[(PRIVATE_KEY, "not a key")], true), Ok(None));
    assert_eq!(read(&[(PROXY, "not a proxy")], true), Ok(None));
}

#[test]
fn a_key_as_openssl_writes_it_loads_and_gives_its_public_key() {
    let config = read(&SETTINGS, true).unwrap().unwrap();

    assert_eq!(config.vapid.public_key(), PUBLIC_KEY);
}

#[test]
fn a_key_from_a_file_is_the_same_key() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("key.pem");
    std::fs::write(&path, PEM.replace('\n', "\r\n")).unwrap();
    let file = [
        (ENABLED, "true"),
        (SUBJECT, CONTACT),
        ("PUSH_WEB_PUSH_PRIVATE_KEY_FILE", path.to_str().unwrap()),
    ];

    let config = read(&file, true).unwrap().unwrap();

    assert_eq!(config.vapid.public_key(), PUBLIC_KEY);
}

#[test]
fn mozilla_is_used_only_when_it_is_named() {
    const GOOGLE: &str = "https://fcm.googleapis.com/fcm/send/x";
    const APPLE: &str = "https://web.push.apple.com/x";
    const MICROSOFT: &str = "https://db5p.notify.windows.com/w/?token=x";
    const MOZILLA: &str = "https://updates.push.services.mozilla.com/wpush/v2/x";

    let default = read(&SETTINGS, true).unwrap().unwrap();
    let empty = with(SERVICES, "").unwrap().unwrap();
    let named = with(SERVICES, "mozilla, google").unwrap().unwrap();

    for config in [&default, &empty] {
        assert!(
            [GOOGLE, APPLE, MICROSOFT]
                .iter()
                .all(|address| takes(config, address))
        );
        assert!(!takes(config, MOZILLA));
    }
    assert!(takes(&named, MOZILLA) && takes(&named, GOOGLE));
    assert!(!takes(&named, APPLE) && !takes(&named, MICROSOFT));
}

#[test]
fn an_unknown_service_is_refused_with_the_names_that_exist() {
    for services in ["google,example", "Google", "google,,apple", ","] {
        let error = with(SERVICES, services).unwrap_err().to_string();
        assert!(error.starts_with(SERVICES), "{error}");
        assert!(
            error.contains("google, apple, microsoft, mozilla"),
            "{error}"
        );
    }
}

#[test]
fn a_proxy_is_used_only_when_it_is_named() {
    let proxy = |value| with(PROXY, value).unwrap().unwrap().proxy;

    assert_eq!(read(&SETTINGS, true).unwrap().unwrap().proxy, None);
    assert_eq!(proxy(""), None);
    let address = "http://web-push-proxy.egress.svc.cluster.local:4750";
    assert_eq!(proxy(address), ProxyAddress::parse(address).ok());
}

#[test]
fn a_wrong_proxy_is_refused_and_never_shown() {
    for address in [
        "https://proxy:4750",
        "http://gateway",
        "http://user:pass-1@proxy:4750",
    ] {
        let error = with(PROXY, address).unwrap_err();
        let shown = format!("{error} {error:?}");
        assert!(shown.starts_with(PROXY), "{shown}");
        assert!(shown.contains("a host and a port"), "{shown}");
        assert!(
            !shown.contains(address) && !shown.contains("pass-1"),
            "{shown}"
        );
    }
}

#[test]
fn it_needs_calls() {
    let error = read(&SETTINGS, false).unwrap_err().to_string();

    assert!(error.starts_with(ENABLED), "{error}");
    assert!(error.contains("PUSH_CALLS_ENABLED"), "{error}");
}

#[test]
fn a_missing_contact_or_key_is_named() {
    let without = |name| {
        let left: Vec<_> = SETTINGS
            .into_iter()
            .filter(|(key, _)| *key != name)
            .collect();
        read(&left, true)
    };

    assert_eq!(without(SUBJECT), Err(ConfigError::Missing(SUBJECT)));
    assert_eq!(with(SUBJECT, ""), Err(ConfigError::Missing(SUBJECT)));
    assert_eq!(without(PRIVATE_KEY), Err(ConfigError::Missing(PRIVATE_KEY)));
}

#[test]
fn a_contact_is_an_https_or_mailto_address() {
    assert!(with(SUBJECT, "mailto:push@example.com").is_ok());
    for contact in ["push@example.com", "http://example.com", "https://"] {
        let error = with(SUBJECT, contact).unwrap_err().to_string();
        assert!(error.starts_with(SUBJECT), "{error}");
    }
}

#[test]
fn a_wrong_key_is_refused_and_never_shown() {
    let secret = PEM.lines().nth(1).unwrap();
    let cut = PEM.replace(secret, &secret[8..]);
    let sec1 = PEM.replace("PRIVATE KEY", "EC PRIVATE KEY");
    let lines = PEM.lines().skip(1).collect::<Vec<_>>().join("\n");
    for key in [secret, &cut, &sec1, &lines, "-----BEGIN PRIVATE KEY-----"] {
        let error = with(PRIVATE_KEY, key).unwrap_err();
        let shown = format!("{error} {error:?}");
        assert!(shown.starts_with(PRIVATE_KEY), "{shown}");
        assert!(shown.contains("openssl genpkey"), "{shown}");
        assert!(!shown.contains(&secret[8..]), "{shown}");
    }
}

#[test]
fn debug_shows_no_key() {
    let shown = format!("{:?}", read(&SETTINGS, true).unwrap());

    assert!(shown.contains("redacted"), "{shown}");
    assert!(!shown.contains(PEM.lines().nth(1).unwrap()));
}

#[test]
fn two_configurations_are_equal_with_the_same_key_and_contact() {
    let other = with(SUBJECT, "mailto:push@example.com");

    assert_eq!(read(&SETTINGS, true), read(&SETTINGS, true));
    assert_ne!(read(&SETTINGS, true), other);
}
