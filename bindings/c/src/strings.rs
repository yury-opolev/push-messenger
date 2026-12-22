//! Strings the SDK hands to C: owned, NUL-free and freed with `push_string_free`.

use std::ffi::{CString, c_char};

use serde_json::Value;

/// `value` as a C string the caller owns; a NUL in it becomes a space.
pub(crate) fn owned(value: String) -> *mut c_char {
    CString::new(value.replace('\0', " "))
        .unwrap_or_default()
        .into_raw()
}

/// Stores `value` as JSON in `*out`, for the caller to free with `push_string_free`.
pub(crate) fn put_json(out: *mut *mut c_char, value: &Value) {
    unsafe { *out = owned(value.to_string()) };
}
