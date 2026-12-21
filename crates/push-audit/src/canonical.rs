//! Canonical JSON: sorted keys, no spaces, whole numbers only, and bytes as base64.
//!
//! Every record and manifest is hashed in this form, so one value always gives the same text.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

/// Why a value has no canonical form.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CanonicalError {
    /// A number with a fraction or exponent, at this JSON pointer. Floats can be written in
    /// more than one way, so records carry whole numbers or text instead.
    #[error("a float at {0} has no canonical form")]
    Float(String),
}

/// The canonical text of a JSON value.
pub fn canonical_json(value: &Value) -> Result<String, CanonicalError> {
    let mut text = String::new();
    write_value(value, "", &mut text)?;
    Ok(text)
}

fn write_value(value: &Value, pointer: &str, out: &mut String) -> Result<(), CanonicalError> {
    match value {
        Value::Object(map) => write_object(map, pointer, out),
        Value::Array(items) => write_array(items, pointer, out),
        Value::Number(number) if number.is_f64() => Err(CanonicalError::Float(pointer.to_string())),
        scalar => {
            out.push_str(&scalar.to_string());
            Ok(())
        }
    }
}

fn write_object(
    map: &Map<String, Value>,
    pointer: &str,
    out: &mut String,
) -> Result<(), CanonicalError> {
    let mut entries: Vec<_> = map.iter().collect();
    entries.sort_by(|left, right| left.0.cmp(right.0));
    out.push('{');
    for (index, (key, item)) in entries.into_iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&Value::from(key.as_str()).to_string());
        out.push(':');
        write_value(item, &format!("{pointer}/{}", escape_pointer(key)), out)?;
    }
    out.push('}');
    Ok(())
}

fn write_array(items: &[Value], pointer: &str, out: &mut String) -> Result<(), CanonicalError> {
    out.push('[');
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_value(item, &format!("{pointer}/{index}"), out)?;
    }
    out.push(']');
    Ok(())
}

fn escape_pointer(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// Raw bytes, written as standard base64 with padding.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bytes(pub Vec<u8>);

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        STANDARD
            .decode(text)
            .map(Bytes)
            .map_err(serde::de::Error::custom)
    }
}
