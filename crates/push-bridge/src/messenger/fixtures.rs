//! Helpers of the scripted messenger.

use push_domain::templates::{RichBody, builtins};
use push_sdk::SdkError;

/// As the server does: a RICH body must fit its (built-in) template.
pub(super) fn check_rich(body: &str) -> Result<(), SdkError> {
    let invalid = |error: String| SdkError::Invalid(error);
    let parsed = RichBody::parse(body.as_bytes()).map_err(|error| invalid(error.to_string()))?;
    let definition = builtins()
        .into_iter()
        .find(|definition| definition.template_ref() == parsed.template)
        .ok_or_else(|| invalid("not a built-in template".to_owned()))?;
    parsed
        .check(&definition)
        .map_err(|error| invalid(error.to_string()))
}

/// Now, in Unix microseconds (the server's `server_ts`).
pub(super) fn now_us() -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(now.as_micros()).unwrap_or(i64::MAX)
}
