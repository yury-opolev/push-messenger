//! Strict JSON reading: a key that appears twice in one object is refused, at every depth.
//!
//! A reader that keeps the first or the last of two equal keys can be fooled. So archive lines
//! and manifests are read only through [`parse_strict`].

use std::fmt;

use serde::Serialize;
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor,
};
use serde_json::{Map, Number, Value};

/// Reads one JSON value and refuses repeated keys and trailing text.
pub fn parse_strict(text: &str) -> Result<Value, serde_json::Error> {
    let mut deserializer = serde_json::Deserializer::from_str(text);
    let value = StrictValue.deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(value)
}

/// Reads a value of a type strictly. Any field the type would drop is refused, at any depth.
pub(crate) fn decode_exact<T: DeserializeOwned + Serialize>(
    text: &str,
) -> Result<T, serde_json::Error> {
    exact(&parse_strict(text)?)
}

/// The value as a type, if writing the type back gives the same value. So an unknown field,
/// or a `null` that the writer leaves out, is refused rather than ignored. Parsed values are
/// compared, not bytes: key order and spaces in the text may differ.
pub(crate) fn exact<T: DeserializeOwned + Serialize>(
    value: &Value,
) -> Result<T, serde_json::Error> {
    let typed: T = serde_json::from_value(value.clone())?;
    if serde_json::to_value(&typed)? != *value {
        return Err(de::Error::custom(
            "a field that is unknown or in a form the writer never uses",
        ));
    }
    Ok(typed)
}

/// Reads a JSON value as `serde_json` does, but refuses repeated keys.
struct StrictValue;

impl<'de> DeserializeSeed<'de> for StrictValue {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for StrictValue {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Value, E> {
        Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("a number that is not finite"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(item) = items.next_element_seed(StrictValue)? {
            values.push(item);
        }
        Ok(Value::Array(values))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Value, A::Error> {
        let mut map = Map::new();
        while let Some(key) = entries.next_key::<String>()? {
            if map.contains_key(&key) {
                return Err(de::Error::custom(format!("duplicate key {key:?}")));
            }
            let item = entries.next_value_seed(StrictValue)?;
            map.insert(key, item);
        }
        Ok(Value::Object(map))
    }
}
