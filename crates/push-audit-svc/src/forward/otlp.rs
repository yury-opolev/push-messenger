//! The OTLP sink: OpenTelemetry logs as JSON over HTTP, one log record for each line.
//!
//! The body of a log record is the archived line byte for byte. A few attributes repeat its
//! identity, so a collector can route on them without parsing the line.

use std::sync::Arc;

use async_trait::async_trait;
use push_audit::decode_line;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::ForwardError;
use super::endpoint::Endpoint;
use super::post::Poster;
use super::queue::{Delivery, Transport};
use crate::sink::rest::bearer;

/// The sink that posts OTLP/HTTP JSON logs, with a bearer token when it has a secret.
pub struct Otlp {
    poster: Poster,
    bearer: Option<HeaderValue>,
}

impl Otlp {
    pub fn new(
        client: reqwest::Client,
        endpoint: &Endpoint,
        secret: Option<Zeroizing<String>>,
    ) -> Result<Otlp, ForwardError> {
        let bearer = secret
            .map(|token| bearer(&token).map_err(|_| ForwardError::BadSecret))
            .transpose()?;
        Ok(Otlp {
            poster: Poster::new(client, endpoint),
            bearer,
        })
    }
}

fn attribute(key: &str, value: Value) -> Value {
    json!({ "key": key, "value": value })
}

fn text(value: impl ToString) -> Value {
    json!({ "stringValue": value.to_string() })
}

/// One log record of a line. A line that cannot be read keeps its body and no attributes.
fn log_record(line: &str) -> Value {
    let Ok(chained) = decode_line(line) else {
        return json!({ "timeUnixNano": "0", "body": text(line) });
    };
    let record = &chained.record;
    let nanoseconds = record
        .occurred_at
        .0
        .timestamp_nanos_opt()
        .unwrap_or_default();
    json!({
        "timeUnixNano": nanoseconds.to_string(),
        "body": text(line),
        "attributes": [
            attribute("audit.kind", text(record.body.kind().as_str())),
            attribute("audit.record_id", text(record.id)),
            attribute("audit.day", text(chained.day)),
            attribute("audit.seq", json!({ "intValue": chained.seq.to_string() })),
            attribute("audit.hash", text(chained.hash)),
        ],
    })
}

/// The OTLP/HTTP JSON body for `lines`.
pub fn log_records(lines: &[Arc<str>]) -> Value {
    let records: Vec<Value> = lines.iter().map(|line| log_record(line)).collect();
    json!({
        "resourceLogs": [{
            "resource": { "attributes": [attribute("service.name", text("push-audit"))] },
            "scopeLogs": [{ "scope": { "name": "push-audit" }, "logRecords": records }],
        }],
    })
}

#[async_trait]
impl Transport for Otlp {
    async fn deliver(&self, lines: &[Arc<str>]) -> Delivery {
        let mut headers = HeaderMap::new();
        if let Some(token) = &self.bearer {
            headers.insert(AUTHORIZATION, token.clone());
        }
        let body = log_records(lines).to_string().into_bytes();
        self.poster.post(headers, "application/json", body).await
    }
}

#[cfg(test)]
mod tests;
