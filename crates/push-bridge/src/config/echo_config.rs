//! The echo backend's section.

use serde::{Deserialize, Serialize};

/// The echo backend's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EchoConfig {
    /// How long an `ask` or `pick` card waits for the answer, in seconds.
    #[serde(rename = "answerTimeoutS", default = "EchoConfig::default_timeout")]
    pub answer_timeout_s: u64,
}

impl EchoConfig {
    /// The answer timeout's bounds, in seconds.
    pub const TIMEOUT_RANGE: std::ops::RangeInclusive<u64> = 10..=3600;

    fn default_timeout() -> u64 {
        300
    }
}

impl Default for EchoConfig {
    fn default() -> Self {
        Self {
            answer_timeout_s: Self::default_timeout(),
        }
    }
}
