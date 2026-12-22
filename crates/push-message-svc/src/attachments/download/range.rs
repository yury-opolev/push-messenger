//! The `Range` header of a file download (RFC 9110, section 14): one byte range, resolved
//! against the size of the file. A header that is not one valid byte range is ignored.

use std::ops::Range;

/// What a download sends of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Slice {
    /// All of it, verified against its digest as it streams.
    Whole,
    /// The bytes of a range that is not all of the file.
    Part(Range<u64>),
    /// A range that starts past the end of the file: `416`.
    Unsatisfiable,
}

impl Slice {
    /// What `header` asks of a file of `total` bytes.
    pub(super) fn of(header: &str, total: u64) -> Self {
        let Some((first, last)) = parse(header) else {
            return Self::Whole;
        };
        let range = match (first, last) {
            (Some(first), Some(last)) if first > last => return Self::Whole,
            (Some(first), last) => first..last.map_or(total, |last| last.saturating_add(1)),
            (None, Some(length)) => total.saturating_sub(length)..total,
            (None, None) => return Self::Whole,
        };
        let empty = first.is_none() && last == Some(0);
        if empty || range.start >= total {
            return Self::Unsatisfiable;
        }
        let range = range.start..range.end.min(total);
        if range == (0..total) {
            Self::Whole
        } else {
            Self::Part(range)
        }
    }

    /// The bytes to read, when not all of them.
    pub(super) fn part(&self) -> Option<Range<u64>> {
        match self {
            Self::Part(range) => Some(range.clone()),
            _ => None,
        }
    }
}

/// The first and last byte of `bytes=<first>-<last>`, either of which may be missing but
/// not both; none for any other form, including several ranges.
fn parse(header: &str) -> Option<(Option<u64>, Option<u64>)> {
    let (unit, spec) = header.split_once('=')?;
    if !unit.trim().eq_ignore_ascii_case("bytes") || spec.contains(',') {
        return None;
    }
    let (first, last) = spec.trim().split_once('-')?;
    let number = |text: &str| match text {
        "" => Some(None),
        digits if digits.bytes().all(|byte| byte.is_ascii_digit()) => {
            Some(Some(digits.parse().ok()?))
        }
        _ => None,
    };
    Some((number(first)?, number(last)?)).filter(|ends| *ends != (None, None))
}
