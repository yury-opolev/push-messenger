//! The places for connections that have not signed in yet: so many on this gateway, and fewer
//! for one address (an IPv6 /56) where the gateway knows the address of a client. A connection
//! holds its place until its sign-in is decided. When the places are full, a new connection takes
//! the one of the oldest that has not sent `Identify`, so those that only wait never keep others
//! out. When the gateway is full, those that are silent for long go first. The counts are in memory, so they hold for this gateway and need no Redis.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, WaitForCancellationFuture};

use crate::config::Config;
use crate::limits::ip_network;

/// The bits that the addresses of one IPv6 subscriber share.
const SUBSCRIBER_BITS: u8 = 56;

/// An app sends `Identify` sooner than this.
const SILENT_FOR_LONG: Duration = Duration::from_secs(2);

/// Why there is no place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Full {
    /// The address has as many connections waiting as it may.
    Address,
    /// The gateway has.
    Gateway,
}

impl IntoResponse for Full {
    fn into_response(self) -> Response {
        let (status, text) = match self {
            Self::Address => (
                StatusCode::TOO_MANY_REQUESTS,
                "too many connections from this address are signing in; retry",
            ),
            Self::Gateway => (
                StatusCode::SERVICE_UNAVAILABLE,
                "too many connections are signing in; retry",
            ),
        };
        let after = [(header::RETRY_AFTER, HeaderValue::from_static("1"))];
        (status, after, text).into_response()
    }
}

#[derive(Debug)]
struct Guest {
    address: String,
    came: Instant,
    /// Whether a newer connection may take the place.
    gives_way: bool,
    /// Cancelled when one did.
    taken: CancellationToken,
}

#[derive(Debug, Default)]
struct Waiting {
    /// By when they came: a higher number is newer.
    guests: BTreeMap<u64, Guest>,
    by_address: HashMap<String, BTreeSet<u64>>,
    last: u64,
    /// When a full house was last logged, and how often it was since.
    told_at: Option<Instant>,
    untold: u64,
}

impl Waiting {
    fn add(&mut self, address: String) -> (u64, CancellationToken) {
        self.last += 1;
        let taken = CancellationToken::new();
        let guest = Guest {
            address: address.clone(),
            came: Instant::now(),
            gives_way: true,
            taken: taken.clone(),
        };
        self.guests.insert(self.last, guest);
        let here = self.by_address.entry(address).or_default();
        here.insert(self.last);
        (self.last, taken)
    }

    fn remove(&mut self, id: u64) -> Option<Guest> {
        let guest = self.guests.remove(&id)?;
        if let Some(here) = self.by_address.get_mut(&guest.address) {
            here.remove(&id);
            if here.is_empty() {
                self.by_address.remove(&guest.address);
            }
        }
        Some(guest)
    }

    fn of(&self, address: &str) -> usize {
        self.by_address.get(address).map_or(0, BTreeSet::len)
    }

    /// The oldest of these that gives way.
    fn oldest(&self, here: &BTreeSet<u64>) -> Option<u64> {
        let gives_way = |id: &&u64| self.guests.get(id).is_some_and(|guest| guest.gives_way);
        here.iter().find(gives_way).copied()
    }

    /// The oldest of all that gives way, if it is silent for long.
    fn silent_for_long(&self) -> Option<u64> {
        let (id, guest) = self.guests.iter().find(|(_, guest)| guest.gives_way)?;
        (guest.came.elapsed() > SILENT_FOR_LONG).then_some(*id)
    }

    /// The oldest that gives way, of `address`. On a full gateway the oldest of all that is
    /// silent for long, else the oldest of the address that holds the most places.
    fn candidate(&self, full: Full, address: &str) -> Option<u64> {
        match full {
            Full::Address => self.oldest(self.by_address.get(address)?),
            Full::Gateway => self.silent_for_long().or_else(|| {
                let oldest = |here: &BTreeSet<u64>| Some((here.len(), Reverse(self.oldest(here)?)));
                let most = self.by_address.values().filter_map(oldest).max();
                most.map(|(_, Reverse(id))| id)
            }),
        }
    }

    /// Logs that the places are full, one line a second at most.
    fn tell(&mut self, ip: IpAddr, full: Full) {
        let is_early = (self.told_at).is_some_and(|told| told.elapsed() < Duration::from_secs(1));
        if is_early {
            self.untold += 1;
            return;
        }
        self.told_at = Some(Instant::now());
        let left_out = std::mem::take(&mut self.untold);
        tracing::warn!(
            target: "security",
            event = "gateway.unidentified_limited",
            %ip,
            ?full,
            left_out,
            "the places for connections that have not signed in are full"
        );
    }
}

/// The door that connections come in by.
#[derive(Debug, Clone)]
pub(super) struct Door {
    most: usize,
    most_per_address: usize,
    waiting: Arc<Mutex<Waiting>>,
}

/// A place of a connection that has not signed in, free again when it is dropped.
#[derive(Debug)]
pub(super) struct Place {
    door: Door,
    id: u64,
    taken: CancellationToken,
}

impl Door {
    /// Only a configured header names the client behind a proxy. Without it every client may have
    /// the proxy's address, so an address has no limit of its own.
    pub(super) fn configured(config: &Config) -> Self {
        let per_address = config.limits.unidentified_per_address;
        let is_known = config.client_ip_header.is_some();
        Self::new(config.limits.unidentified, is_known.then_some(per_address))
    }

    /// Without `most_per_address` only all connections together are limited.
    pub(super) fn new(most: usize, most_per_address: Option<usize>) -> Self {
        Self {
            most,
            most_per_address: most_per_address.unwrap_or(usize::MAX),
            waiting: Arc::default(),
        }
    }

    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A place for a connection from `ip`, which may be that of an older one. None when every
    /// older one is signing in.
    pub(super) fn enter(&self, ip: IpAddr) -> Result<Place, Full> {
        let address = ip_network(ip, SUBSCRIBER_BITS);
        let mut waiting = self.waiting();
        let full = if waiting.of(&address) >= self.most_per_address {
            Some(Full::Address)
        } else {
            (waiting.guests.len() >= self.most).then_some(Full::Gateway)
        };
        if let Some(full) = full {
            waiting.tell(ip, full);
            let oldest = waiting.candidate(full, &address).ok_or(full)?;
            if let Some(guest) = waiting.remove(oldest) {
                guest.taken.cancel();
            }
        }
        let (id, taken) = waiting.add(address);
        Ok(Place {
            door: self.clone(),
            id,
            taken,
        })
    }
}

impl Place {
    /// The connection sent `Identify`: it keeps the place while that is checked.
    pub(super) fn keep(&self) {
        self.give_way(false);
    }

    /// The sign-in was refused: the place may go while the connection says goodbye.
    pub(super) fn refused(&self) {
        self.give_way(true);
    }

    fn give_way(&self, gives_way: bool) {
        if let Some(guest) = self.door.waiting().guests.get_mut(&self.id) {
            guest.gives_way = gives_way;
        }
    }

    /// Ends when a newer connection took the place.
    pub(super) fn taken(&self) -> WaitForCancellationFuture<'_> {
        self.taken.cancelled()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.door.waiting().remove(self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn is_taken(place: &Place) -> bool {
        place.taken.is_cancelled()
    }

    #[test]
    fn an_address_gives_its_oldest_silent_place_to_its_newest_connection() {
        let door = Door::new(10, Some(2));
        let first = door.enter(ip("192.0.2.1")).unwrap();
        let second = door.enter(ip("::ffff:192.0.2.1")).unwrap();
        let other = door.enter(ip("192.0.2.2")).unwrap();

        let third = door.enter(ip("192.0.2.1")).unwrap();

        assert!(is_taken(&first));
        assert!(!is_taken(&second) && !is_taken(&third) && !is_taken(&other));
        // What lost its place frees nobody else's.
        drop(first);
        assert_eq!(door.waiting().of("192.0.2.1"), 2);
    }

    #[test]
    fn a_connection_that_signs_in_keeps_its_place_until_it_is_refused() {
        let door = Door::new(10, Some(2));
        let first = door.enter(ip("192.0.2.1")).unwrap();
        let second = door.enter(ip("192.0.2.1")).unwrap();
        first.keep();
        second.keep();
        assert_eq!(door.enter(ip("192.0.2.1")).unwrap_err(), Full::Address);

        second.refused();

        door.enter(ip("192.0.2.1")).unwrap();
        assert!(is_taken(&second) && !is_taken(&first));
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_gateway_first_takes_the_place_of_one_that_is_silent_for_long() {
        let door = Door::new(4, None);
        let signing_in = door.enter(ip("192.0.2.1")).unwrap();
        signing_in.keep();
        let silent = door.enter(ip("192.0.2.2")).unwrap();
        tokio::time::advance(Duration::from_millis(2001)).await;
        let [first, second] = [0; 2].map(|_| door.enter(ip("192.0.2.3")).unwrap());

        let third = door.enter(ip("192.0.2.3")).unwrap();
        assert!(is_taken(&silent), "whatever its address");
        assert!(!is_taken(&first) && !is_taken(&signing_in));

        let _fourth = door.enter(ip("192.0.2.4")).unwrap();
        assert!(is_taken(&first), "of the address with the most");
        assert!(!is_taken(&second) && !is_taken(&third) && !is_taken(&signing_in));
    }

    #[test]
    fn a_full_gateway_looks_at_the_address_that_holds_the_most() {
        let door = Door::new(4, None);
        let single = door.enter(ip("192.0.2.1")).unwrap();
        let places = [
            "2001:db8:0:1200::1",
            "2001:db8:0:12ff::9",
            "2001:db8:0:1300::1",
        ];
        let places = places.map(|text| door.enter(ip(text)).unwrap());

        let new = door.enter(ip("192.0.2.9")).unwrap();

        assert_eq!(
            places.each_ref().map(is_taken),
            [true, false, false],
            "two of one /56 hold the most"
        );
        assert!(!is_taken(&single));
        for place in [&single, &places[1], &places[2], &new] {
            place.keep();
        }
        assert_eq!(door.enter(ip("192.0.2.1")).unwrap_err(), Full::Gateway);
        drop((single, places, new));
        assert!(door.waiting().guests.is_empty());
        assert!(door.waiting().by_address.is_empty());
    }
}
