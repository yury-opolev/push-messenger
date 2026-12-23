//! The VAPID tokens in use, one for each push service host.
//!
//! A token is used again for some hours. Apple asks for that, and a push service can then
//! remember that it has checked the signature (RFC 8292, section 5).
//!
//! A user can invent host names below those of Apple and Microsoft, so the number of tokens
//! has a limit. Invented names must not push out the token of a real host. That is why the
//! store knows which hosts have taken a message, and drops the others first.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, TimeDelta, Utc};
use reqwest::header::HeaderValue;

use super::vapid::Vapid;

/// How long one token is used. It is good for twice as long, so it never runs out on the way
/// or because of a clock that is a little wrong.
const USE_FOR: TimeDelta = TimeDelta::hours(6);
/// The most tokens that are kept. The known services have far fewer hosts for one server.
const MAX_TOKENS: usize = 64;

struct Token {
    authorization: HeaderValue,
    signed_at: DateTime<Utc>,
    /// Whether the host has taken a message, so that it is a real one.
    is_proven: bool,
}

/// Signs tokens and keeps them. All sends share one store.
pub(super) struct Tokens {
    vapid: Vapid,
    by_audience: Mutex<HashMap<String, Token>>,
}

impl Tokens {
    pub(super) fn new(vapid: Vapid) -> Self {
        Self {
            vapid,
            by_audience: Mutex::default(),
        }
    }

    /// The `Authorization` header for `audience`, or nothing when it cannot be signed. Sends at
    /// the same time get the same one.
    pub(super) fn authorization(&self, audience: &str, now: DateTime<Utc>) -> Option<HeaderValue> {
        // Signing takes well under a millisecond, so the lock can be held meanwhile.
        let mut by_audience = self.lock();
        let known = by_audience.get(audience);
        if let Some(token) = known.filter(|token| token.is_usable(now)) {
            return Some(token.authorization.clone());
        }
        let is_proven = known.is_some_and(|token| token.is_proven);
        let authorization = self.sign(audience, now)?;
        if known.is_none() && by_audience.len() >= MAX_TOKENS {
            drop_least_needed(&mut by_audience, now);
        }
        let token = Token {
            authorization: authorization.clone(),
            signed_at: now,
            is_proven,
        };
        by_audience.insert(audience.to_owned(), token);
        Some(authorization)
    }

    /// Notes that the host of `audience` has taken a message.
    pub(super) fn confirm(&self, audience: &str) {
        if let Some(token) = self.lock().get_mut(audience) {
            token.is_proven = true;
        }
    }

    fn sign(&self, audience: &str, now: DateTime<Utc>) -> Option<HeaderValue> {
        let authorization = self.vapid.authorization(audience, now).ok()?;
        let mut authorization = HeaderValue::from_str(&authorization).ok()?;
        authorization.set_sensitive(true);
        Some(authorization)
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Token>> {
        self.by_audience
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl Token {
    /// Whether the token was signed less than [`USE_FOR`] ago. A token from the near future is
    /// fine too: another send read the clock a moment later.
    fn is_usable(&self, now: DateTime<Utc>) -> bool {
        (now - self.signed_at).abs() < USE_FOR
    }
}

/// Makes room for one token: drops the oldest of those that are too old or not proven, and
/// only without any of these the oldest proven one.
fn drop_least_needed(by_audience: &mut HashMap<String, Token>, now: DateTime<Utc>) {
    let least_needed = by_audience
        .iter()
        .min_by_key(|(_, token)| (token.is_proven && token.is_usable(now), token.signed_at))
        .map(|(audience, _)| audience.clone());
    if let Some(audience) = least_needed {
        by_audience.remove(&audience);
    }
}

#[cfg(test)]
mod tests;
