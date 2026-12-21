//! The entity-group transaction as the table service wants it: one `multipart/mixed` request
//! with one change set, and its answer read back into an [`Outcome`].

use serde_json::Value;

use super::store::{Entity, Operation, Outcome, TableError};

/// The text of a key in a URL: letters, digits and `-._~` as they are, a quote doubled, all
/// else percent-encoded.
pub fn encode_key(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'\'' => out.push_str("''"),
            b if b.is_ascii_alphanumeric() || b"-._~".contains(&b) => out.push(char::from(b)),
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The path of one entity: `table(PartitionKey='p',RowKey='r')`.
pub fn entity_path(table: &str, partition: &str, row: &str) -> String {
    let (partition, row) = (encode_key(partition), encode_key(row));
    format!("{table}(PartitionKey='{partition}',RowKey='{row}')")
}

/// The entity as the JSON the service takes: its properties and its keys.
pub fn entity_json(entity: &Entity) -> Value {
    let mut object = entity.properties.clone();
    object.insert("PartitionKey".into(), entity.partition.clone().into());
    object.insert("RowKey".into(), entity.row.clone().into());
    Value::Object(object)
}

/// One request of the change set: its line, its extra header and its body.
struct Step {
    line: String,
    if_match: Option<String>,
    body: Option<Value>,
}

fn step(base: &str, table: &str, partition: &str, operation: &Operation) -> Step {
    let entity_url = |entity: &Entity| {
        format!(
            "{base}/{}",
            entity_path(table, &entity.partition, &entity.row)
        )
    };
    match operation {
        Operation::Insert(entity) => Step {
            line: format!("POST {base}/{table} HTTP/1.1"),
            if_match: None,
            body: Some(entity_json(entity)),
        },
        Operation::InsertOrReplace(entity) => Step {
            line: format!("PUT {} HTTP/1.1", entity_url(entity)),
            if_match: None,
            body: Some(entity_json(entity)),
        },
        Operation::Merge { entity, if_match } => Step {
            line: format!("MERGE {} HTTP/1.1", entity_url(entity)),
            if_match: Some(if_match.clone()),
            body: Some(entity_json(entity)),
        },
        Operation::Delete { row, if_match } => Step {
            line: format!(
                "DELETE {base}/{} HTTP/1.1",
                entity_path(table, partition, row)
            ),
            if_match: Some(if_match.clone()),
            body: None,
        },
    }
}

/// The body of a batch request with one change set that holds `operations`, and its content
/// type. `base` is the service's URL, `boundary` any text that the entities do not hold.
pub fn changeset(
    base: &str,
    table: &str,
    partition: &str,
    operations: &[Operation],
    boundary: &str,
) -> (String, Vec<u8>) {
    let (batch, set) = (format!("batch_{boundary}"), format!("changeset_{boundary}"));
    let mut body = format!("--{batch}\r\nContent-Type: multipart/mixed; boundary={set}\r\n\r\n");
    for operation in operations {
        let step = step(base, table, partition, operation);
        body.push_str(&format!(
            "--{set}\r\nContent-Type: application/http\r\nContent-Transfer-Encoding: binary\r\n\r\n{}\r\n\
             Accept: application/json;odata=minimalmetadata\r\nPrefer: return-no-content\r\n\
             DataServiceVersion: 3.0;\r\n",
            step.line
        ));
        if let Some(if_match) = &step.if_match {
            body.push_str(&format!("If-Match: {if_match}\r\n"));
        }
        match &step.body {
            Some(json) => {
                body.push_str(&format!("Content-Type: application/json\r\n\r\n{json}\r\n"))
            }
            None => body.push_str("\r\n"),
        }
    }
    body.push_str(&format!("--{set}--\r\n--{batch}--\r\n"));
    (
        format!("multipart/mixed; boundary={batch}"),
        body.into_bytes(),
    )
}

/// One answer inside the change set.
#[derive(Default)]
struct Part {
    status: u16,
    etag: Option<String>,
    body: String,
}

fn parts(text: &str) -> Vec<Part> {
    let mut parts: Vec<Part> = Vec::new();
    for line in text.lines() {
        if let Some(status) = line.strip_prefix("HTTP/1.1 ") {
            let status = status
                .split_whitespace()
                .next()
                .and_then(|code| code.parse().ok());
            parts.push(Part {
                status: status.unwrap_or(0),
                ..Part::default()
            });
        } else if let Some(part) = parts.last_mut() {
            if line
                .get(..5)
                .is_some_and(|head| head.eq_ignore_ascii_case("etag:"))
            {
                part.etag = Some(line[5..].trim().to_string());
            } else if line.starts_with('{') {
                part.body = line.to_string();
            }
        }
    }
    parts
}

/// The error code in the JSON of an error answer.
pub fn error_code(body: &str) -> Option<String> {
    let json: Value = serde_json::from_str(body).ok()?;
    let error = json.get("odata.error").or_else(|| json.get("error"))?;
    Some(error.get("code")?.as_str()?.to_string())
}

/// What the answer of a batch request says about its change set.
pub fn outcome(body: &str) -> Result<Outcome, TableError> {
    let parts = parts(body);
    if parts.is_empty() {
        return Err(TableError::Malformed(
            "the batch answer holds no result".into(),
        ));
    }
    if let Some(failed) = parts.iter().find(|part| !(200..300).contains(&part.status)) {
        let code = error_code(&failed.body).unwrap_or_default();
        return match (failed.status, code.as_str()) {
            (409, "TableBeingDeleted") => Err(TableError::Status { status: 409, code }),
            (404, _) => Ok(Outcome::Missing),
            (409, _) => Ok(Outcome::Conflict),
            (412, _) => Ok(Outcome::PreconditionFailed),
            (status, _) => Err(TableError::Status { status, code }),
        };
    }
    Ok(Outcome::Done(
        parts.into_iter().map(|part| part.etag).collect(),
    ))
}

#[cfg(test)]
mod tests;
