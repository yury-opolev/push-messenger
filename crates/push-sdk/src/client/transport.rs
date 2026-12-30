//! Which server URLs the client accepts.

use crate::SdkError;

/// Refuses a URL whose traffic would cross a network in plaintext, unless `allow_insecure`.
pub(super) fn check_url(
    field: &str,
    url: &str,
    (secure, plain): (&str, &str),
    allow_insecure: bool,
) -> Result<(), SdkError> {
    let parsed =
        reqwest::Url::parse(url).map_err(|error| SdkError::Invalid(format!("{field}: {error}")))?;
    let scheme = parsed.scheme();
    if scheme == secure {
        return Ok(());
    }
    if scheme != plain {
        return Err(SdkError::Invalid(format!(
            "{field} must be a {secure}:// URL"
        )));
    }
    if allow_insecure || parsed.host_str().is_some_and(is_this_machine) {
        return Ok(());
    }
    Err(SdkError::Invalid(format!(
        "{field} must be a {secure}:// URL: {plain}:// sends passwords, tokens and messages \
         in plaintext (set allow_insecure_transport only for a development cluster)"
    )))
}

/// [`check_url`] for auth-svc's URL.
pub(crate) fn check_auth_url(url: &str, allow_insecure: bool) -> Result<(), SdkError> {
    check_url("auth_url", url, ("https", "http"), allow_insecure)
}

/// Loopback addresses and the names reserved for this machine or local testing.
pub(super) fn is_this_machine(host: &str) -> bool {
    let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(address) = unbracketed.parse::<std::net::IpAddr>() {
        return address.is_loopback();
    }
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    name == "localhost"
        || [".localhost", ".local", ".test"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}
