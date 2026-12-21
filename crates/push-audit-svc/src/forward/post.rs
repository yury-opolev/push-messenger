//! The HTTPS request that webhook and OTLP sinks share.

use reqwest::header::{CONTENT_TYPE, HeaderMap};
use url::Url;

use super::endpoint::Endpoint;
use super::queue::Delivery;
use super::status::classify;

/// Sends bodies to one URL. A failure is described by the host, never the URL.
#[derive(Clone)]
pub struct Poster {
    client: reqwest::Client,
    url: Url,
    host: String,
}

impl Poster {
    pub fn new(client: reqwest::Client, endpoint: &Endpoint) -> Poster {
        Poster {
            client,
            url: endpoint.url.clone(),
            host: endpoint.host.clone(),
        }
    }

    /// Posts `body` with `headers` and the content type, and says what became of it.
    pub async fn post(&self, headers: HeaderMap, content_type: &str, body: Vec<u8>) -> Delivery {
        let request = self
            .client
            .post(self.url.clone())
            .headers(headers)
            .header(CONTENT_TYPE, content_type)
            .body(body);
        match request.send().await {
            Ok(response) => classify(response.status()),
            Err(error) => {
                tracing::warn!(error = %failure(&self.host, error), "a forwarding sink did not answer");
                Delivery::Retry
            }
        }
    }
}

/// What went wrong, with the host and without the URL.
pub fn failure(host: &str, error: reqwest::Error) -> String {
    let error = error.without_url();
    let mut text = format!("{host}: {error}");
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}
