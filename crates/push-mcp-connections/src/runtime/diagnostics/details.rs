use super::{Description, ErrorKind, OAuthError, RejectedField};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Details {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_error: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oauth_code: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback_outcome: Option<crate::CallbackOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oauth_error: Option<OAuthError>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub error_codes: Vec<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<uuid::Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<uuid::Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<uuid::Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timed_out: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rejected_field: Option<RejectedField>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Description>,
}

impl Details {
    pub fn provider(value: &serde_json::Value, status: u16) -> Self {
        let error_codes: Vec<u32> = value
            .get("error_codes")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Self::read_code)
            .take(8)
            .collect();
        let oauth_code = error_codes
            .first()
            .copied()
            .or_else(|| Self::aadsts_code(value));
        Self {
            http_status: Self::valid_status(status),
            oauth_error: value
                .get("error")
                .and_then(serde_json::Value::as_str)
                .filter(|text| text.len() <= 64)
                .and_then(|text| serde_json::from_value(text.into()).ok()),
            oauth_code,
            description: oauth_code.and_then(Description::for_code),
            error_codes,
            trace_id: value.get("trace_id").and_then(Self::read_uuid),
            request_id: value.get("request_id").and_then(Self::read_uuid),
            correlation_id: value.get("correlation_id").and_then(Self::read_uuid),
            ..Self::default()
        }
    }

    pub fn http(response: &reqwest::Response) -> Self {
        Self {
            http_status: Self::valid_status(response.status().as_u16()),
            request_id: Self::header_uuid(
                response,
                &["request-id", "x-ms-request-id", "x-request-id"],
            ),
            trace_id: Self::header_uuid(response, &["trace-id"]),
            correlation_id: Self::header_uuid(
                response,
                &[
                    "x-ms-correlation-request-id",
                    "correlation-id",
                    "x-correlation-id",
                ],
            ),
            ..Self::default()
        }
    }

    pub fn storage(error: &str) -> Self {
        let (kind, os_error) = match Self::native_kind(error) {
            Some((kind, code)) => (kind, Some(code)),
            None => (
                Self::storage_kind(error),
                crate::runtime::store::file_error_code(error).map(|(_, code)| code),
            ),
        };
        Self {
            error: Some(kind),
            os_error,
            ..Self::default()
        }
    }

    fn native_kind(error: &str) -> Option<(ErrorKind, u32)> {
        [
            ("write", ErrorKind::SecureStoreWrite),
            ("read", ErrorKind::SecureStoreUnavailable),
            ("delete", ErrorKind::SecureStoreDelete),
        ]
        .into_iter()
        .find_map(|(operation, kind)| {
            crate::runtime::store::native_error_code(error, operation).map(|code| (kind, code))
        })
    }

    fn valid_status(status: u16) -> Option<u16> {
        (100..600).contains(&status).then_some(status)
    }

    fn read_code(value: &serde_json::Value) -> Option<u32> {
        value.as_u64()?.try_into().ok()
    }

    fn aadsts_code(value: &serde_json::Value) -> Option<u32> {
        if value.get("error_codes").is_some() {
            return None;
        }
        let description = value.get("error_description")?.as_str()?;
        let (code, _) = description.strip_prefix("AADSTS")?.split_once(':')?;
        if code.is_empty() || code.len() > 10 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        code.parse().ok()
    }

    fn read_uuid(value: &serde_json::Value) -> Option<uuid::Uuid> {
        value
            .as_str()
            .and_then(|text| uuid::Uuid::parse_str(text).ok())
    }

    fn header_uuid(response: &reqwest::Response, names: &[&str]) -> Option<uuid::Uuid> {
        names.iter().find_map(|name| {
            response
                .headers()
                .get(*name)?
                .to_str()
                .ok()
                .and_then(|text| uuid::Uuid::parse_str(text).ok())
        })
    }

    fn storage_kind(error: &str) -> ErrorKind {
        const KINDS: &[(&str, ErrorKind)] = &[
            (
                "OS secure store unavailable",
                ErrorKind::SecureStoreUnavailable,
            ),
            ("OS secure store write failed", ErrorKind::SecureStoreWrite),
            (
                "OS secure store deletion failed",
                ErrorKind::SecureStoreDelete,
            ),
            ("invalid stored credential", ErrorKind::InvalidCredential),
            ("credential binding mismatch", ErrorKind::BindingMismatch),
        ];
        KINDS
            .iter()
            .find_map(|(message, kind)| (*message == error).then_some(*kind))
            .unwrap_or(ErrorKind::Storage)
    }

    pub fn valid(&self) -> bool {
        self.http_status
            .is_none_or(|status| (100..600).contains(&status))
            && self.error_codes.len() <= 8
            && self.description.is_none_or(|description| {
                self.oauth_code.and_then(Description::for_code) == Some(description)
            })
    }

    pub fn valid_for(&self, stage: super::Stage) -> bool {
        self.valid() && super::policy::permits(stage, self)
    }
}

#[cfg(test)]
mod tests;
