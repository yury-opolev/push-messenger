//! The webhook scanner: the bytes of a file are posted to a URL, and the answer says what
//! they are.
//!
//! The request is `POST` with the bytes as `application/octet-stream`, the attachment's id in
//! `X-Attachment-Id` (never its name or its owner) and the bearer token, if one is set. A
//! scanner answers `200` with JSON `{"verdict": "clean"}` or `{"verdict": "infected"}`. Every
//! other answer, a redirect, a failure or a timeout is [`Verdict::Error`].

use async_trait::async_trait;
use futures_util::TryStreamExt;
use push_domain::{AttachmentId, ByteStream};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Body, Client, Response, Url, redirect};
use serde_json::Value;

use super::{Scanner, Verdict};
use crate::files_config::ScanConfig;

/// The most bytes of an answer that are read: a verdict is a few words.
const MAX_ANSWER_BYTES: usize = 4096;

/// A [`Scanner`] that posts to a webhook.
#[derive(Debug, Clone)]
pub struct WebhookScanner {
    client: Client,
    url: Url,
    bearer: Option<String>,
}

impl WebhookScanner {
    /// The scanner `config` describes: its URL, token and time limit for one scan. Follows no
    /// redirect, so the bytes go only where the admin said. Fails when the mode is not `hook`.
    pub fn new(config: &ScanConfig) -> anyhow::Result<Self> {
        let url = config
            .url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("PUSH_ATTACHMENT_SCAN_URL is not set"))?;
        let client = Client::builder()
            .timeout(config.timeout)
            .redirect(redirect::Policy::none())
            .build()?;
        Ok(Self {
            client,
            url: Url::parse(url)?,
            bearer: config
                .token
                .as_ref()
                .map(|token| format!("Bearer {}", token.expose())),
        })
    }

    async fn ask(&self, id: AttachmentId, body: ByteStream) -> Result<Verdict, reqwest::Error> {
        let mut request = self
            .client
            .post(self.url.clone())
            .header(CONTENT_TYPE, "application/octet-stream")
            .header("X-Attachment-Id", id.0.to_string())
            .body(Body::wrap_stream(body.map_err(std::io::Error::other)));
        if let Some(bearer) = &self.bearer {
            request = request.header(AUTHORIZATION, bearer);
        }
        let response = request.send().await?;
        if response.status() != reqwest::StatusCode::OK {
            return Ok(Verdict::Error);
        }
        Ok(parse(&answer(response).await?))
    }
}

/// The body of `response`, or nothing when it is longer than [`MAX_ANSWER_BYTES`].
async fn answer(mut response: Response) -> Result<Vec<u8>, reqwest::Error> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > MAX_ANSWER_BYTES {
            return Ok(Vec::new());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// The verdict an answer holds. Only the exact words `clean` and `infected` count.
fn parse(answer: &[u8]) -> Verdict {
    let value: Option<Value> = serde_json::from_slice(answer).ok();
    match value.as_ref().and_then(|value| value["verdict"].as_str()) {
        Some("clean") => Verdict::Clean,
        Some("infected") => Verdict::Infected,
        _ => Verdict::Error,
    }
}

#[async_trait]
impl Scanner for WebhookScanner {
    async fn scan(&self, id: AttachmentId, body: ByteStream) -> Verdict {
        match self.ask(id, body).await {
            Ok(verdict) => verdict,
            Err(error) => {
                let reason = error.without_url().to_string();
                tracing::warn!(attachment_id = %id.0, %reason, "the scanner did not answer");
                Verdict::Error
            }
        }
    }
}

#[cfg(test)]
mod tests;
