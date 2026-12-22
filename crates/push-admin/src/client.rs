//! The HTTP calls to the admin listener. The bearer is sent on every call and never printed.

use std::time::Duration;

use serde_json::Value;

/// A credential that its `Debug` form does not show.
#[derive(Clone)]
pub struct Credential(pub String);

impl std::fmt::Debug for Credential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Credential(<redacted>)")
    }
}

/// Why a call gave no answer.
#[derive(Debug, PartialEq, Eq)]
pub enum ClientError {
    /// The server refused the call, with its error code and message.
    Refused {
        status: u16,
        code: String,
        message: String,
    },
    /// The server could not be reached or could not answer.
    Failed(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Refused {
                status,
                code,
                message,
            } => write!(formatter, "refused ({status} {code}): {message}"),
            ClientError::Failed(reason) => formatter.write_str(reason),
        }
    }
}

pub struct Client {
    http: reqwest::Client,
    base: String,
    credential: Credential,
}

impl Client {
    /// A client for the server at `base`, which must be an http or https URL.
    pub fn new(base: &str, credential: Credential) -> Result<Client, ClientError> {
        let base = base.trim_end_matches('/');
        if !(base.starts_with("https://") || base.starts_with("http://")) {
            return Err(ClientError::Failed(
                "the server must be an http:// or https:// URL".into(),
            ));
        }
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(3600))
            .build()
            .map_err(|error| ClientError::Failed(error.to_string()))?;
        Ok(Client {
            http,
            base: base.to_string(),
            credential,
        })
    }

    pub async fn status(&self) -> Result<Value, ClientError> {
        self.send(self.http.get(format!("{}/v1/audit/status", self.base)))
            .await
    }

    pub async fn export(&self, body: &Value) -> Result<Value, ClientError> {
        let request = self
            .http
            .post(format!("{}/v1/audit/exports", self.base))
            .json(body);
        self.send(request).await
    }

    pub async fn load(&self, body: &Value) -> Result<Value, ClientError> {
        let request = self
            .http
            .post(format!("{}/v1/audit/loads", self.base))
            .json(body);
        self.send(request).await
    }

    pub async fn erase(&self, body: &Value) -> Result<Value, ClientError> {
        let request = self
            .http
            .post(format!("{}/v1/audit/erasures", self.base))
            .json(body);
        self.send(request).await
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<Value, ClientError> {
        let response = request
            .bearer_auth(&self.credential.0)
            .send()
            .await
            .map_err(|error| ClientError::Failed(unreachable(&error)))?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        let text = |field: &str| body[field].as_str().unwrap_or("").to_string();
        if matches!(status.as_u16(), 400 | 401 | 403 | 404 | 409 | 413 | 415) {
            return Err(ClientError::Refused {
                status: status.as_u16(),
                code: text("error"),
                message: text("message"),
            });
        }
        Err(ClientError::Failed(format!(
            "the server answered {} {}: {}",
            status.as_u16(),
            text("error"),
            text("message")
        )))
    }
}

/// Why a request got no answer, without the URL, which may name a host to keep private.
fn unreachable(error: &reqwest::Error) -> String {
    if error.is_connect() {
        "the server cannot be reached".to_string()
    } else if error.is_timeout() {
        "the server did not answer in time".to_string()
    } else {
        "the request failed".to_string()
    }
}

#[cfg(test)]
mod tests;
