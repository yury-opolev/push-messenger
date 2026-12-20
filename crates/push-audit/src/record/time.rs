//! Times and days as records write them: UTC, with microseconds, and days as `YYYY-MM-DD`.

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Days, NaiveDate, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

/// A moment in UTC, written as RFC 3339 with six fraction digits and `Z`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Timestamp(pub DateTime<Utc>);

impl Timestamp {
    /// The UTC day of this moment.
    pub fn day(&self) -> Day {
        Day(self.0.date_naive())
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0.to_rfc3339_opts(SecondsFormat::Micros, true))
    }
}

impl FromStr for Timestamp {
    type Err = chrono::ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        DateTime::parse_from_rfc3339(text).map(|moment| Timestamp(moment.with_timezone(&Utc)))
    }
}

string_form!(Timestamp);

/// A UTC calendar day: the unit of segments, manifests and export filters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Day(pub NaiveDate);

impl Day {
    /// The day after this one, unless this is the last day there can be.
    pub fn next(self) -> Option<Day> {
        self.0.checked_add_days(Days::new(1)).map(Day)
    }

    /// The day before this one, unless this is the first day there can be.
    pub fn previous(self) -> Option<Day> {
        self.0.checked_sub_days(Days::new(1)).map(Day)
    }
}

impl fmt::Display for Day {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0.format("%Y-%m-%d"))
    }
}

impl FromStr for Day {
    type Err = chrono::ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").map(Day)
    }
}

string_form!(Day);
