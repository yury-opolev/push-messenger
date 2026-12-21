//! The wire form and the signature of S3 requests. A path and a query are written with the
//! encoding that SigV4 signs: every byte except `A-Z a-z 0-9 - . _ ~` is escaped, a path
//! keeps its `/`, and a space is `%20`. So the request that is sent is the request that is
//! signed. The credential headers are marked sensitive, so no debug output shows them.

use std::time::SystemTime;

use aws_credential_types::Credentials;
use aws_sigv4::http_request::{
    PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SigningSettings,
    UriPathNormalizationMode, sign,
};
use aws_sigv4::sign::v4;
use object_store::aws::AwsCredential;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use super::SinkError;

/// The headers that carry a credential.
const SENSITIVE: [&str; 2] = ["authorization", "x-amz-security-token"];

/// `text` with every byte escaped except the unreserved ones, and `/` when `path` is true.
pub fn encode(text: &str, path: bool) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || b"-._~".contains(&byte);
        if unreserved || (path && byte == b'/') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// The URL of a request to `key` in the bucket at `base`, or to the bucket itself, with
/// `query`. `base` is the bucket's URL, such as `https://s3.region.amazonaws.com/bucket`.
pub fn wire_url(base: &url::Url, key: Option<&str>, query: &[(&str, &str)]) -> String {
    let origin = &base[..url::Position::BeforePath];
    let mut path = base.path().trim_end_matches('/').to_string();
    if let Some(key) = key {
        path.push('/');
        path.push_str(&encode(key, true));
    }
    if path.is_empty() {
        path.push('/');
    }
    let pairs: Vec<String> = query
        .iter()
        .map(|(name, value)| format!("{}={}", encode(name, false), encode(value, false)))
        .collect();
    match pairs.is_empty() {
        true => format!("{origin}{path}"),
        false => format!("{origin}{path}?{}", pairs.join("&")),
    }
}

/// The headers that sign a request without a body to `url` at `time`. Those that carry a
/// credential are sensitive.
pub fn signed_headers(
    method: &str,
    url: &str,
    credential: &AwsCredential,
    region: &str,
    time: SystemTime,
) -> Result<HeaderMap, SinkError> {
    let identity = Credentials::new(
        &credential.key_id,
        &credential.secret_key,
        credential.token.clone(),
        None,
        "push-audit",
    )
    .into();
    let mut settings = SigningSettings::default();
    settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
    settings.percent_encoding_mode = PercentEncodingMode::Single;
    settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region(region)
        .name("s3")
        .time(time)
        .settings(settings)
        .build()
        .map_err(|_| unsigned())?
        .into();
    let signable = SignableRequest::new(method, url, std::iter::empty(), SignableBody::Bytes(&[]))
        .map_err(|_| unsigned())?;
    let (instructions, _) = sign(signable, &params)
        .map_err(|_| unsigned())?
        .into_parts();
    let mut headers = HeaderMap::new();
    for (name, value) in instructions.headers() {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| unsigned())?;
        let mut value = HeaderValue::from_str(value).map_err(|_| unsigned())?;
        value.set_sensitive(SENSITIVE.contains(&name.as_str()));
        headers.insert(name, value);
    }
    Ok(headers)
}

fn unsigned() -> SinkError {
    SinkError::Request("the request cannot be signed".into())
}

#[cfg(test)]
pub(crate) mod tests;
