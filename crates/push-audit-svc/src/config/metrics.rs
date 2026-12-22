//! The address of the metrics listener (`PUSH_AUDIT_METRICS_ADDR`).

use std::net::SocketAddr;

use super::StartupError;

pub const ADDR_VARIABLE: &str = "PUSH_AUDIT_METRICS_ADDR";

/// The address to bind, or None when the variable is unset or empty.
pub fn address(
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<SocketAddr>, StartupError> {
    let Some(text) = lookup(ADDR_VARIABLE).filter(|text| !text.trim().is_empty()) else {
        return Ok(None);
    };
    text.trim()
        .parse()
        .map(Some)
        .map_err(|_| StartupError::Invalid {
            name: ADDR_VARIABLE,
            reason: "must be an address and a port, such as 0.0.0.0:9090".into(),
        })
}
