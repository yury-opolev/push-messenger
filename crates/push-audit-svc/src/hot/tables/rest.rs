//! The table service over HTTPS: Azure Table Storage and Azurite. It never follows a redirect
//! and never shows a URL or a credential in an error. A busy service is asked again.

use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use reqwest::{Method, StatusCode};
use serde_json::Value;
use url::Url;

use super::auth::{Signing, TablesCredential};
use super::batch::{self, encode_key, entity_path};
use super::store::{Entity, Filter, Operation, Outcome, TableError, TableStore, quoted, validate};
use crate::sink::rest::{self, Answer};

/// The version of the Table service API.
const API_VERSION: &str = "2019-02-02";

/// The metadata level that gives each entity its version.
const ACCEPT: &str = "application/json;odata=minimalmetadata";

/// The waits before each new attempt at a busy service.
const RETRY_AFTER: [Duration; 3] = [
    Duration::from_millis(200),
    Duration::from_millis(400),
    Duration::from_millis(800),
];

/// The waits before each new attempt to make a table that is being deleted.
const DELETING_WAITS: [Duration; 3] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_millis(1000),
];

/// The most bytes of one batch request.
const MAX_BATCH_BYTES: usize = 4 * 1024 * 1024;

/// An account's table service, reached with a Shared Key or an Entra ID token.
pub struct AzureTables {
    /// The service's URL: `https://account.table.core.windows.net`, or an Azurite URL that
    /// ends in the account name.
    base: Url,
    credential: TablesCredential,
    client: reqwest::Client,
}

impl std::fmt::Debug for AzureTables {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("AzureTables")
    }
}

/// One request.
struct Call {
    method: Method,
    resource: String,
    query: Vec<(&'static str, String)>,
    content_type: String,
    body: Vec<u8>,
}

impl Call {
    fn new(method: Method, resource: impl Into<String>) -> Call {
        Call {
            method,
            resource: resource.into(),
            query: Vec::new(),
            content_type: String::new(),
            body: Vec::new(),
        }
    }

    fn json(mut self, body: &Value) -> Call {
        self.content_type = "application/json".into();
        self.body = body.to_string().into_bytes();
        self
    }
}

/// A query value for a URL: everything but letters, digits and `-._~` is percent-encoded.
fn encoded(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b if b.is_ascii_alphanumeric() || b"-._~".contains(&b) => out.push(char::from(b)),
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn failed(error: crate::sink::SinkError) -> TableError {
    TableError::Request(error.to_string())
}

/// An answer that was not expected, named by its status and the service's error code.
fn unexpected(answer: &Answer) -> TableError {
    let header = answer.header("x-ms-error-code").map(str::to_string);
    let code = header
        .or_else(|| batch::error_code(&answer.body))
        .unwrap_or_else(|| "no error code".into());
    TableError::Status {
        status: answer.status.as_u16(),
        code,
    }
}

fn malformed(error: impl std::fmt::Display) -> TableError {
    TableError::Malformed(error.to_string())
}

/// The entity of one JSON object of an answer.
fn entity_of(value: Value) -> Result<Entity, TableError> {
    let Value::Object(mut object) = value else {
        return Err(malformed("an entity is not an object"));
    };
    let mut key = |name: &str| match object.remove(name) {
        Some(Value::String(text)) => Ok(text),
        _ => Err(malformed(format!("an entity has no {name}"))),
    };
    let (partition, row) = (key("PartitionKey")?, key("RowKey")?);
    let etag = match object.remove("odata.etag") {
        Some(Value::String(etag)) => Some(etag),
        _ => None,
    };
    object.remove("Timestamp");
    object.retain(|name, _| !name.contains("odata"));
    Ok(Entity {
        partition,
        row,
        etag,
        properties: object,
    })
}

/// The JSON of an answer.
fn json(answer: &Answer) -> Result<Value, TableError> {
    serde_json::from_str(&answer.body).map_err(malformed)
}

impl AzureTables {
    pub fn new(base: Url, credential: TablesCredential) -> Result<AzureTables, TableError> {
        Ok(AzureTables {
            base,
            credential,
            client: rest::client().map_err(failed)?,
        })
    }

    fn url(&self, call: &Call) -> Result<Url, TableError> {
        let base = self.base.as_str().trim_end_matches('/');
        let mut text = format!("{base}/{}", call.resource);
        let pairs: Vec<String> = call
            .query
            .iter()
            .map(|(name, value)| format!("{name}={}", encoded(value)))
            .collect();
        if !pairs.is_empty() {
            text = format!("{text}?{}", pairs.join("&"));
        }
        Url::parse(&text).map_err(malformed)
    }

    async fn attempt(&self, call: &Call) -> Result<Answer, TableError> {
        let url = self.url(call)?;
        let signing = Signing {
            method: call.method.as_str(),
            content_type: &call.content_type,
            url: &url,
            now: Utc::now(),
        };
        let mut builder = self
            .client
            .request(call.method.clone(), url.clone())
            .header("x-ms-version", API_VERSION)
            .header("DataServiceVersion", "3.0;")
            .header("Accept", ACCEPT)
            .header("Prefer", "return-no-content");
        if !call.content_type.is_empty() {
            builder = builder.header("Content-Type", &call.content_type);
        }
        let builder = self.credential.authorize(builder, &signing).await?;
        rest::send(builder.body(call.body.clone()))
            .await
            .map_err(failed)
    }

    /// Sends the call, and again after a wait while the service is busy.
    async fn send(&self, call: &Call) -> Result<Answer, TableError> {
        let mut waits = RETRY_AFTER.iter();
        loop {
            let answer = self.attempt(call).await?;
            let busy = matches!(answer.status.as_u16(), 500 | 503);
            match waits.next().filter(|_| busy) {
                Some(wait) => tokio::time::sleep(*wait).await,
                None => return Ok(answer),
            }
        }
    }

    /// The pages of a listing or a query, until the service stops continuing. `None` when the
    /// table is not there. `continuation` pairs each header with the parameter that returns it.
    async fn pages(
        &self,
        mut call: Call,
        continuation: &[(&str, &'static str)],
    ) -> Result<Option<Vec<Value>>, TableError> {
        let mut values = Vec::new();
        loop {
            let answer = self.send(&call).await?;
            match answer.status {
                StatusCode::OK => {}
                StatusCode::NOT_FOUND => return Ok(None),
                _ => return Err(unexpected(&answer)),
            }
            let Value::Object(mut page) = json(&answer)? else {
                return Err(malformed("a page is not an object"));
            };
            if let Some(Value::Array(found)) = page.remove("value") {
                values.extend(found);
            }
            let next: Vec<(&'static str, String)> = continuation
                .iter()
                .filter_map(|(header, name)| Some((*name, answer.header(header)?.to_string())))
                .collect();
            if next.is_empty() {
                return Ok(Some(values));
            }
            call.query
                .retain(|(name, _)| !continuation.iter().any(|(_, next)| next == name));
            call.query.extend(next);
        }
    }
}

const BY_KEY: [(&str, &str); 2] = [
    ("x-ms-continuation-NextPartitionKey", "NextPartitionKey"),
    ("x-ms-continuation-NextRowKey", "NextRowKey"),
];

const BY_NAME: [(&str, &str); 1] = [("x-ms-continuation-NextTableName", "NextTableName")];
#[async_trait]
impl TableStore for AzureTables {
    async fn create_table(&self, name: &str) -> Result<(), TableError> {
        let body = serde_json::json!({ "TableName": name });
        let mut waits = DELETING_WAITS.iter();
        loop {
            let answer = self
                .send(&Call::new(Method::POST, "Tables").json(&body))
                .await?;
            let code = batch::error_code(&answer.body);
            let exists = answer.status == StatusCode::CONFLICT
                && code.as_deref() == Some("TableAlreadyExists");
            let deleting = code.as_deref() == Some("TableBeingDeleted");
            match (answer.status.is_success() || exists, deleting, waits.next()) {
                (true, _, _) => return Ok(()),
                (false, true, Some(wait)) => tokio::time::sleep(*wait).await,
                _ => return Err(unexpected(&answer)),
            }
        }
    }
    async fn delete_table(&self, name: &str) -> Result<(), TableError> {
        let call = Call::new(Method::DELETE, format!("Tables('{}')", encode_key(name)));
        let answer = self.send(&call).await?;
        match answer.status.is_success() || answer.status == StatusCode::NOT_FOUND {
            true => Ok(()),
            false => Err(unexpected(&answer)),
        }
    }

    async fn list_tables(&self, prefix: &str) -> Result<Vec<String>, TableError> {
        let mut call = Call::new(Method::GET, "Tables");
        let filter = format!(
            "TableName ge {} and TableName lt {}",
            quoted(prefix),
            quoted(&format!("{prefix}~"))
        );
        call.query.push(("$filter", filter));
        let pages = self.pages(call, &BY_NAME).await?;
        let names = pages.unwrap_or_default().into_iter();
        Ok(names
            .filter_map(|table| table.get("TableName")?.as_str().map(str::to_string))
            .filter(|name| name.starts_with(prefix))
            .collect())
    }

    async fn query(&self, table: &str, filter: &Filter) -> Result<Vec<Entity>, TableError> {
        let mut call = Call::new(Method::GET, format!("{table}()"));
        let rendered = filter.render();
        if !rendered.is_empty() {
            call.query.push(("$filter", rendered));
        }
        call.query
            .extend(filter.render_select().map(|select| ("$select", select)));
        let pages = self.pages(call, &BY_KEY).await?;
        pages
            .unwrap_or_default()
            .into_iter()
            .map(entity_of)
            .collect()
    }

    async fn get(
        &self,
        table: &str,
        partition: &str,
        row: &str,
    ) -> Result<Option<Entity>, TableError> {
        let call = Call::new(Method::GET, entity_path(table, partition, row));
        let answer = self.send(&call).await?;
        match answer.status {
            StatusCode::OK => entity_of(json(&answer)?).map(Some),
            StatusCode::NOT_FOUND => Ok(None),
            _ => Err(unexpected(&answer)),
        }
    }

    async fn transact(
        &self,
        table: &str,
        partition: &str,
        operations: &[Operation],
    ) -> Result<Outcome, TableError> {
        validate(partition, operations)?;
        if operations.is_empty() {
            return Ok(Outcome::Done(Vec::new()));
        }
        let boundary = uuid::Uuid::new_v4().simple().to_string();
        let base = self.base.as_str().trim_end_matches('/');
        let (content_type, body) = batch::changeset(base, table, partition, operations, &boundary);
        if body.len() > MAX_BATCH_BYTES {
            return Err(TableError::Refused("a batch holds at most 4 MiB"));
        }
        let mut call = Call::new(Method::POST, "$batch");
        call.content_type = content_type;
        call.body = body;
        let answer = self.send(&call).await?;
        match answer.status.is_success() {
            true => batch::outcome(&answer.body),
            false => Err(unexpected(&answer)),
        }
    }
}

#[cfg(test)]
mod tests;
