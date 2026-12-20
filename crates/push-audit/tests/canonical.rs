//! Canonical JSON: the one text that every record and manifest is hashed in.

use push_audit::{Bytes, CanonicalError, canonical_json};
use serde_json::json;

#[test]
fn sorts_keys_at_every_depth_and_leaves_out_spaces() {
    let value = json!({ "b": 1, "a": { "z": [true, null], "c": "x" } });

    assert_eq!(
        canonical_json(&value).unwrap(),
        r#"{"a":{"c":"x","z":[true,null]},"b":1}"#
    );
}

#[test]
fn keeps_the_order_of_array_items() {
    assert_eq!(canonical_json(&json!([3, 1, 2])).unwrap(), "[3,1,2]");
}

#[test]
fn escapes_strings_the_same_way_every_time() {
    let value = json!({ "text": "line\nquote\" é \u{1}" });

    assert_eq!(
        canonical_json(&value).unwrap(),
        "{\"text\":\"line\\nquote\\\" é \\u0001\"}"
    );
}

#[test]
fn writes_negative_and_large_whole_numbers_exactly() {
    let value = json!([-7, u64::MAX, i64::MIN]);

    assert_eq!(
        canonical_json(&value).unwrap(),
        "[-7,18446744073709551615,-9223372036854775808]"
    );
}

#[test]
fn refuses_a_float_and_names_where_it_is() {
    let value = json!({ "list": [1, { "ratio": 0.5 }] });

    assert_eq!(
        canonical_json(&value),
        Err(CanonicalError::Float("/list/1/ratio".to_string()))
    );
}

#[test]
fn writes_bytes_as_padded_base64() {
    let value = serde_json::to_value(Bytes(vec![0, 1, 2, 250])).unwrap();

    assert_eq!(canonical_json(&value).unwrap(), r#""AAEC+g==""#);
    assert_eq!(
        serde_json::from_value::<Bytes>(value).unwrap(),
        Bytes(vec![0, 1, 2, 250])
    );
}

#[test]
fn refuses_bytes_that_are_not_base64() {
    assert!(serde_json::from_value::<Bytes>(json!("not base64!")).is_err());
}
