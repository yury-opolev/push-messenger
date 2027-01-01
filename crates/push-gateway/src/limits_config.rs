//! The limits of the gateway that an admin sets.
//!
//! | Variable | Meaning | Default |
//! |---|---|---|
//! | `PUSH_LIMIT_READS_PER_MINUTE` | lists, pages of history and links a user asks for per minute, over all their connections and devices, 60 to 100000 | `3000` |
//! | `PUSH_LIMIT_CHANGES_PER_MINUTE` | changes of contacts, chats, groups and settings a user makes per minute, over all their connections and devices, 10 to 10000 | `300` |
//! | `PUSH_LIMIT_UNIDENTIFIED` | connections to this gateway that have not signed in yet, at once, 10 to 100000. When they are full, a new one takes the place of an older one that only waits | `1000` |
//! | `PUSH_LIMIT_UNIDENTIFIED_PER_ADDRESS` | of those, the connections of one address (an IPv6 /56), 1 to 99999 and below `PUSH_LIMIT_UNIDENTIFIED`. It counts only with `PUSH_CLIENT_IP_HEADER` | `200` |
//! | `PUSH_ATTACHMENT_UPLOAD_MIN_BYTES_PER_SECOND` | the least speed of an upload, 1024 to 1048576 bytes a second, the same value as message-svc's: a large body gets the time that this speed needs | `8192` |

use std::fmt::Display;
use std::ops::RangeInclusive;
use std::str::FromStr;
use std::sync::Arc;

use redis::aio::ConnectionManager;
use tokio_util::sync::CancellationToken;

use crate::config::{Config, ConfigError, parsed};
use crate::limits::{DEFAULT_CHANGES, DEFAULT_READS, Limits, RedisCounter};

/// The limits as configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitsConfig {
    /// Lists, pages of history and links per user and minute.
    pub reads_per_minute: u32,
    /// Changes of contacts, chats, groups and settings per user and minute.
    pub changes_per_minute: u32,
    /// Connections to this gateway that have not signed in yet.
    pub unidentified: usize,
    /// Those of one address.
    pub unidentified_per_address: usize,
    /// The least speed of an upload, in bytes a second. message-svc ends a slower one.
    pub upload_min_bytes_per_second: u64,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            reads_per_minute: DEFAULT_READS,
            changes_per_minute: DEFAULT_CHANGES,
            unidentified: 1000,
            unidentified_per_address: 200,
            upload_min_bytes_per_second: 8 * 1024,
        }
    }
}

/// A whole number of `range`, or `default`.
fn number_in<T>(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &'static str,
    default: T,
    range: RangeInclusive<T>,
) -> Result<T, ConfigError>
where
    T: FromStr<Err: Display> + PartialOrd + Display,
{
    let value = parsed(lookup, name, default)?;
    if range.contains(&value) {
        return Ok(value);
    }
    Err(ConfigError::Invalid {
        name,
        value: value.to_string(),
        reason: format!("use {} to {}", range.start(), range.end()),
    })
}

impl LimitsConfig {
    pub(crate) fn from_lookup(
        lookup: &impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        const PER_ADDRESS: &str = "PUSH_LIMIT_UNIDENTIFIED_PER_ADDRESS";
        let default = Self::default();
        let unidentified = number_in(
            lookup,
            "PUSH_LIMIT_UNIDENTIFIED",
            default.unidentified,
            10..=100_000,
        )?;
        let per_address = default.unidentified_per_address;
        // One address never takes every place.
        let most_per_address = 1..=unidentified - 1;
        Ok(Self {
            unidentified,
            unidentified_per_address: number_in(
                lookup,
                PER_ADDRESS,
                per_address,
                most_per_address,
            )?,
            reads_per_minute: number_in(
                lookup,
                "PUSH_LIMIT_READS_PER_MINUTE",
                default.reads_per_minute,
                60..=100_000,
            )?,
            changes_per_minute: number_in(
                lookup,
                "PUSH_LIMIT_CHANGES_PER_MINUTE",
                default.changes_per_minute,
                10..=10_000,
            )?,
            upload_min_bytes_per_second: number_in(
                lookup,
                "PUSH_ATTACHMENT_UPLOAD_MIN_BYTES_PER_SECOND",
                default.upload_min_bytes_per_second,
                1024..=1024 * 1024,
            )?,
        })
    }
}

impl Limits {
    /// The limits that `config` asks for, counted in Redis.
    pub(crate) fn configured(
        config: &Config,
        redis: ConnectionManager,
        shutdown: CancellationToken,
    ) -> Self {
        let limits = &config.limits;
        Self::new(Arc::new(RedisCounter::new(redis, shutdown)))
            .with_call_attempts(config.call_attempts_per_hour)
            .with_requests(limits.reads_per_minute, limits.changes_per_minute)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(variables: &[(&str, &str)]) -> Result<LimitsConfig, ConfigError> {
        LimitsConfig::from_lookup(&|name| {
            let found = variables.iter().find(|(known, _)| *known == name);
            found.map(|(_, value)| (*value).to_owned())
        })
    }

    fn assert_refused(name: &'static str, values: &[&str]) {
        for value in values {
            let refused = config(&[(name, value)]);
            assert!(
                matches!(refused, Err(ConfigError::Invalid { name: n, .. }) if n == name),
                "{name}={value}: {refused:?}"
            );
        }
    }

    #[test]
    fn reads_and_changes_are_checked() {
        const READS: &str = "PUSH_LIMIT_READS_PER_MINUTE";
        const CHANGES: &str = "PUSH_LIMIT_CHANGES_PER_MINUTE";
        let set = config(&[(READS, "60"), (CHANGES, "10000")]).unwrap();
        assert_eq!((set.reads_per_minute, set.changes_per_minute), (60, 10_000));
        assert_refused(READS, &["59", "100001", "many"]);
        assert_refused(CHANGES, &["9", "10001", "-1"]);
    }

    #[test]
    fn one_address_has_fewer_places_than_the_gateway() {
        const ALL: &str = "PUSH_LIMIT_UNIDENTIFIED";
        const ADDRESS: &str = "PUSH_LIMIT_UNIDENTIFIED_PER_ADDRESS";
        let set = config(&[(ALL, "10"), (ADDRESS, "9")]).unwrap();
        assert_eq!((set.unidentified, set.unidentified_per_address), (10, 9));
        assert_refused(ALL, &["9", "100001", "all"]);
        assert_refused(ADDRESS, &["0", "1000", "some"]);
        // The default for an address is over this total: it has to be set too.
        let small = config(&[(ALL, "200")]);
        assert!(matches!(small, Err(ConfigError::Invalid { name, .. }) if name == ADDRESS));
    }

    #[test]
    fn the_least_speed_of_an_upload_is_checked() {
        const NAME: &str = "PUSH_ATTACHMENT_UPLOAD_MIN_BYTES_PER_SECOND";
        assert_eq!(config(&[]), Ok(LimitsConfig::default()));
        let fast = config(&[(NAME, "1048576")]).unwrap();
        assert_eq!(fast.upload_min_bytes_per_second, 1_048_576);
        assert_refused(NAME, &["1023", "1048577", "fast"]);
    }
}
