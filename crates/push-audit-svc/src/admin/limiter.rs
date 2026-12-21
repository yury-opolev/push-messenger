//! A limit on the failed sign-ins of one address: ten in a minute, then it is refused until
//! the minute is over. A fixed window, in the process: a restart forgets it, and each replica
//! counts alone.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The most addresses that are remembered. A flood of addresses cannot grow the map.
const MAX_TRACKED: usize = 10_000;

pub struct FailureLimiter {
    window: Duration,
    max: u32,
    seen: Mutex<HashMap<IpAddr, (Instant, u32)>>,
}

impl FailureLimiter {
    pub fn new(max: u32, window: Duration) -> FailureLimiter {
        FailureLimiter {
            window,
            max,
            seen: Mutex::new(HashMap::new()),
        }
    }

    /// Whether `ip` used up its failures in the window that holds `now`. When live entries
    /// fill the map, an address it does not know is blocked: it cannot be counted, so it is
    /// not let through.
    pub fn blocked(&self, ip: IpAddr, now: Instant) -> bool {
        let mut seen = self.lock();
        self.prune(&mut seen, now);
        match seen.get(&ip) {
            Some((start, failures)) => self.counts(*start, now) && *failures >= self.max,
            None => seen.len() >= MAX_TRACKED,
        }
    }

    /// Counts one failure of `ip` at `now`. A new address is not counted while live entries
    /// fill the map.
    pub fn failed(&self, ip: IpAddr, now: Instant) {
        let mut seen = self.lock();
        self.prune(&mut seen, now);
        if seen.len() >= MAX_TRACKED && !seen.contains_key(&ip) {
            return;
        }
        let entry = seen.entry(ip).or_insert((now, 0));
        if !self.counts(entry.0, now) {
            *entry = (now, 0);
        }
        entry.1 = entry.1.saturating_add(1);
    }

    /// Forgets the windows that are over, when the map is full.
    fn prune(&self, seen: &mut HashMap<IpAddr, (Instant, u32)>, now: Instant) {
        if seen.len() >= MAX_TRACKED {
            seen.retain(|_, (start, _)| self.counts(*start, now));
        }
    }
    /// Whether a window that started at `start` still holds `now`.
    fn counts(&self, start: Instant, now: Instant) -> bool {
        now.duration_since(start) < self.window
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<IpAddr, (Instant, u32)>> {
        self.seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(last: u8) -> IpAddr {
        IpAddr::from([192, 0, 2, last])
    }

    #[test]
    fn an_address_is_blocked_after_its_tenth_failure_in_a_minute() {
        let limiter = FailureLimiter::new(10, Duration::from_secs(60));
        let start = Instant::now();

        for _ in 0..9 {
            limiter.failed(ip(1), start);
        }
        assert!(!limiter.blocked(ip(1), start));
        limiter.failed(ip(1), start);

        assert!(limiter.blocked(ip(1), start));
        assert!(!limiter.blocked(ip(2), start));
    }

    #[test]
    fn the_window_ends_and_the_count_starts_again() {
        let limiter = FailureLimiter::new(2, Duration::from_secs(60));
        let start = Instant::now();
        limiter.failed(ip(1), start);
        limiter.failed(ip(1), start);
        assert!(limiter.blocked(ip(1), start + Duration::from_secs(59)));

        let later = start + Duration::from_secs(61);
        assert!(!limiter.blocked(ip(1), later));
        limiter.failed(ip(1), later);
        assert!(!limiter.blocked(ip(1), later));
    }

    #[test]
    fn live_entries_that_fill_the_map_block_a_new_address_instead_of_growing_it() {
        let limiter = FailureLimiter::new(10, Duration::from_secs(60));
        let start = Instant::now();
        for number in 0..u32::try_from(MAX_TRACKED).unwrap() {
            limiter.failed(IpAddr::from(number.to_be_bytes()), start);
        }

        assert!(limiter.blocked(ip(9), start));
        limiter.failed(ip(9), start);
        assert_eq!(limiter.lock().len(), MAX_TRACKED);
        assert!(!limiter.blocked(IpAddr::from(0u32.to_be_bytes()), start));
        assert!(!limiter.blocked(ip(9), start + Duration::from_secs(61)));
    }

    #[test]
    fn a_flood_of_addresses_does_not_grow_the_map_past_its_bound() {
        let limiter = FailureLimiter::new(10, Duration::from_secs(60));
        let start = Instant::now();
        for number in 0..u32::try_from(MAX_TRACKED).unwrap() {
            limiter.failed(IpAddr::from(number.to_be_bytes()), start);
        }

        let later = start + Duration::from_secs(120);
        limiter.failed(ip(9), later);

        assert_eq!(limiter.lock().len(), 1);
    }
}
