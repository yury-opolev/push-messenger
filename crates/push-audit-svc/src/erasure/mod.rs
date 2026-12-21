//! Erasure by crypto-shredding: data keys for each account and month, sealed payloads, and the
//! destruction of keys on request or at the end of retention.
//!
//! With `erasure: cryptoShred`, the drain seals the payload of each record of a person or an
//! agent with a data key of that account and month ([`Sealer`]). The key is wrapped by the
//! trail key and kept in the hot database ([`pg`]). Destroying it makes the payload
//! unreadable. The line stays, and the chain still verifies, because it hashes the ciphertext.

mod memory;
mod open;
pub mod pg;
pub mod request;
mod seal;
pub mod setup;
mod store;

use std::fmt;
use std::str::FromStr;

use chrono::{Datelike, NaiveDate};
use push_audit::record::{Day, Timestamp};
use push_blob::keys::{Dek, KeyWrapper, WrappedKey};
use rand::TryRngCore;
use uuid::Uuid;
use zeroize::Zeroizing;

pub use memory::MemoryKeys;
pub use open::{Opened, open};
pub use seal::{Sealer, should_seal, subject_of};
pub use store::{DataKeys, Destruction};

/// Why a data key cannot be had.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("the key store failed: {0}")]
    Database(#[from] sqlx::Error),
    #[error("the trail key cannot wrap or unwrap a data key")]
    Wrap,
    #[error("a stored key is not valid: {0}")]
    Invalid(String),
}

/// A calendar month in UTC, written as `YYYY-MM`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Month(NaiveDate);

impl Month {
    /// The first month there can be.
    pub const MIN: Month = Month(NaiveDate::MIN);

    /// The month of `day`.
    pub fn of(day: Day) -> Month {
        Month(day.0.with_day(1).unwrap_or(day.0))
    }

    /// The first day of the month, for a database column.
    pub fn first_day(self) -> NaiveDate {
        self.0
    }

    /// The month of a date read from a database column.
    pub fn from_column(date: NaiveDate) -> Month {
        Month::of(Day(date))
    }

    /// The latest month that ends before `day`, if there is one.
    pub fn ending_before(day: Day) -> Option<Month> {
        let month = Month::of(day);
        if month.last_day() < day {
            return Some(month);
        }
        month.0.pred_opt().map(|last| Month::of(Day(last)))
    }

    /// The last day of the month.
    pub fn last_day(self) -> Day {
        let next = self.0.checked_add_months(chrono::Months::new(1));
        let last = next.and_then(|first| first.pred_opt());
        Day(last.unwrap_or(NaiveDate::MAX))
    }
}

impl fmt::Display for Month {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0.format("%Y-%m"))
    }
}

impl FromStr for Month {
    type Err = chrono::ParseError;

    fn from_str(text: &str) -> Result<Month, Self::Err> {
        NaiveDate::parse_from_str(&format!("{text}-01"), "%Y-%m-%d").map(Month)
    }
}

/// The name of a data key: `<subject>/<YYYY-MM>/<generation>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyId {
    pub subject: Uuid,
    pub month: Month,
    /// Starts at 1. A key made after a destruction has the next generation.
    pub generation: u32,
}

impl fmt::Display for KeyId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}/{}/{}",
            self.subject, self.month, self.generation
        )
    }
}

impl FromStr for KeyId {
    type Err = KeyError;

    fn from_str(text: &str) -> Result<KeyId, KeyError> {
        let invalid = || KeyError::Invalid("a key id is subject/YYYY-MM/generation".into());
        let mut parts = text.split('/');
        let (Some(subject), Some(month), Some(generation), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(invalid());
        };
        Ok(KeyId {
            subject: subject.parse().map_err(|_| invalid())?,
            month: month.parse().map_err(|_| invalid())?,
            generation: generation.parse().map_err(|_| invalid())?,
        })
    }
}

/// What the store knows of a key.
pub enum KeyState {
    Live(Dek),
    Destroyed {
        at: Timestamp,
        reason: String,
    },
    /// The store never held it, or lost it.
    Missing,
}

/// A new random data key and the text that the store keeps: the key wrapped by the trail key.
async fn generate(wrapper: &dyn KeyWrapper) -> Result<(Dek, String), KeyError> {
    let mut key: Dek = Zeroizing::new([0; 32]);
    rand::rngs::OsRng
        .try_fill_bytes(key.as_mut())
        .map_err(|_| KeyError::Wrap)?;
    let wrapped = wrapper.wrap(&key).await.map_err(|_| KeyError::Wrap)?;
    let text =
        serde_json::to_string(&wrapped).map_err(|error| KeyError::Invalid(error.to_string()))?;
    Ok((key, text))
}

/// A random key that is never stored, with the name of the destroyed key `generation`.
fn throwaway(subject: Uuid, month: Month, generation: u32) -> Result<(KeyId, Dek), KeyError> {
    let mut key: Dek = Zeroizing::new([0; 32]);
    rand::rngs::OsRng
        .try_fill_bytes(key.as_mut())
        .map_err(|_| KeyError::Wrap)?;
    let id = KeyId {
        subject,
        month,
        generation,
    };
    Ok((id, key))
}

/// The data key held as `text`.
async fn unwrap(wrapper: &dyn KeyWrapper, text: &str) -> Result<Dek, KeyError> {
    let wrapped: WrappedKey =
        serde_json::from_str(text).map_err(|error| KeyError::Invalid(error.to_string()))?;
    wrapper.unwrap(&wrapped).await.map_err(|_| KeyError::Wrap)
}

#[cfg(test)]
mod tests;
