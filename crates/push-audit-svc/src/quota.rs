//! How full the archive is against `quota.maxGb`, in four levels, and a watch that reports
//! each rise to a higher level once.

use std::sync::atomic::{AtomicU8, Ordering};

use serde::Serialize;

const GIB: u128 = 1 << 30;

/// The use of the quota. A level holds from its percentage up to the next one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaLevel {
    /// Below 80 percent.
    Ok,
    /// From 80 percent.
    Warn80,
    /// From 95 percent.
    Critical95,
    /// The quota is used up.
    Over,
}

impl QuotaLevel {
    /// The number a gauge shows: 0 for `Ok` up to 3 for `Over`.
    pub fn gauge(self) -> u8 {
        self as u8
    }

    fn from_gauge(value: u8) -> QuotaLevel {
        match value {
            0 => QuotaLevel::Ok,
            1 => QuotaLevel::Warn80,
            2 => QuotaLevel::Critical95,
            _ => QuotaLevel::Over,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            QuotaLevel::Ok => "ok",
            QuotaLevel::Warn80 => "warn_80",
            QuotaLevel::Critical95 => "critical_95",
            QuotaLevel::Over => "over",
        }
    }
}

/// The level of `used` bytes against `max_gb` gibibytes. A quota that is not positive has no
/// level above `Ok`.
pub fn level(used: u64, max_gb: i64) -> QuotaLevel {
    let Ok(max_gb) = u128::try_from(max_gb) else {
        return QuotaLevel::Ok;
    };
    let quota = max_gb * GIB;
    let used = u128::from(used) * 100;
    match used {
        _ if quota == 0 => QuotaLevel::Ok,
        _ if used >= quota * 100 => QuotaLevel::Over,
        _ if used >= quota * 95 => QuotaLevel::Critical95,
        _ if used >= quota * 80 => QuotaLevel::Warn80,
        _ => QuotaLevel::Ok,
    }
}

/// Remembers the highest level seen since the level last fell.
#[derive(Debug, Default)]
pub struct QuotaWatch(AtomicU8);

impl QuotaWatch {
    /// Takes a new `level`. Returns it when it is higher than the one before: the crossing.
    /// A fall is remembered silently, so a later rise reports again.
    pub fn observe(&self, level: QuotaLevel) -> Option<QuotaLevel> {
        let before = QuotaLevel::from_gauge(self.0.swap(level.gauge(), Ordering::Relaxed));
        (level > before).then_some(level)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX_GB: i64 = 100;

    fn percent(value: u64) -> u64 {
        (MAX_GB as u64 * (1 << 30) * value).div_ceil(100)
    }

    #[test]
    fn the_levels_start_at_80_95_and_100_percent() {
        let levels: Vec<_> = [79, 80, 94, 95, 99, 100, 120]
            .into_iter()
            .map(|used| level(percent(used), MAX_GB))
            .collect();

        assert_eq!(
            levels,
            [
                QuotaLevel::Ok,
                QuotaLevel::Warn80,
                QuotaLevel::Warn80,
                QuotaLevel::Critical95,
                QuotaLevel::Critical95,
                QuotaLevel::Over,
                QuotaLevel::Over,
            ]
        );
    }

    #[test]
    fn a_quota_that_is_not_positive_never_warns() {
        assert_eq!(level(u64::MAX, 0), QuotaLevel::Ok);
        assert_eq!(level(u64::MAX, -1), QuotaLevel::Ok);
    }

    #[test]
    fn a_crossing_is_reported_once_and_again_after_a_fall() {
        let watch = QuotaWatch::default();

        assert_eq!(watch.observe(QuotaLevel::Ok), None);
        assert_eq!(watch.observe(QuotaLevel::Warn80), Some(QuotaLevel::Warn80));
        assert_eq!(watch.observe(QuotaLevel::Warn80), None);
        assert_eq!(
            watch.observe(QuotaLevel::Critical95),
            Some(QuotaLevel::Critical95)
        );
        assert_eq!(watch.observe(QuotaLevel::Ok), None);
        assert_eq!(watch.observe(QuotaLevel::Warn80), Some(QuotaLevel::Warn80));
    }

    #[test]
    fn each_level_has_its_gauge_and_name() {
        assert_eq!(QuotaLevel::Over.gauge(), 3);
        assert_eq!(QuotaLevel::Critical95.as_str(), "critical_95");
        assert_eq!(QuotaLevel::Warn80.as_str(), "warn_80");
        assert_eq!(QuotaLevel::Ok.as_str(), "ok");
    }
}
