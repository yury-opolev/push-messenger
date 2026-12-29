//! The HTTP client of the requests that `object_store` cannot send to a bucket. It never
//! follows a redirect, so a credential never goes to another host, and it never shows a URL
//! or a credential in an error.

use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::{RequestBuilder, StatusCode};

use super::SinkError;

/// How long one request may take.
const TIMEOUT: Duration = Duration::from_secs(30);

/// The status, headers and text of an answer.
pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

impl Answer {
    /// The text of the header `name`, when the answer has it.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)?.to_str().ok()
    }
}

/// A client without redirects and with a time limit.
pub fn client() -> Result<reqwest::Client, SinkError> {
    reqwest::Client::builder()
        .timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(failed)
}

/// Sends `request` and reads the whole answer.
pub async fn send(request: RequestBuilder) -> Result<Answer, SinkError> {
    let response = request.send().await.map_err(failed)?;
    let status = response.status();
    let headers = response.headers().clone();
    let body = response.text().await.map_err(failed)?;
    Ok(Answer {
        status,
        headers,
        body,
    })
}

/// The `Authorization` value of a bearer token, marked sensitive so no debug output shows it.
pub fn bearer(token: &str) -> Result<HeaderValue, SinkError> {
    let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| SinkError::Request("the credential is not a valid header".into()))?;
    value.set_sensitive(true);
    Ok(value)
}

/// An answer that push-audit did not expect, named by its status and the provider's `code`.
pub fn unexpected(answer: &Answer, code: Option<String>) -> SinkError {
    SinkError::Request(named(answer, code))
}

/// The status of `answer` and the provider's `code`.
pub fn named(answer: &Answer, code: Option<String>) -> String {
    let code = code.unwrap_or_else(|| "no error code".into());
    format!("HTTP {}: {code}", answer.status.as_u16())
}

pub fn failed(error: reqwest::Error) -> SinkError {
    SinkError::Request(error.without_url().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bearer_token_is_sensitive_and_must_be_a_valid_header() {
        let value = bearer("token").unwrap();

        assert!(value.is_sensitive());
        assert_eq!(value, "Bearer token");
        assert!(bearer("line\nbreak").is_err());
    }
}
