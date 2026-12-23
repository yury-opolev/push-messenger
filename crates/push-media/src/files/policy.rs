//! The admin's file policy: which detected types may be stored.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use super::groups;
use super::{Detected, OCTET_STREAM};

/// The most bytes of an exact media type an admin may list.
const MAX_TYPE_BYTES: usize = 127;

/// How [`FilePolicy`] treats a type that is not always denied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyMode {
    /// Only the allowed types.
    Allowlist,
    /// Everything but the denied types.
    Denylist,
    /// Everything, unknown content too.
    Any,
}

impl FromStr for PolicyMode {
    type Err = PolicyError;

    /// Parses `allowlist`, `denylist` or `any`, ASCII case aside.
    fn from_str(s: &str) -> Result<Self, PolicyError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "allowlist" => Ok(Self::Allowlist),
            "denylist" => Ok(Self::Denylist),
            "any" => Ok(Self::Any),
            other => Err(PolicyError::UnknownMode(other.to_owned())),
        }
    }
}

/// Why the policy refuses a type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DenyReason {
    /// The type is on the always-deny list (executables, scripts, installers).
    AlwaysDenied,
    /// An allowlist policy does not list the type.
    NotAllowed,
    /// A denylist policy lists the type.
    Denied,
    /// The content is of no known type and the policy is not `any`.
    UnknownType,
}

impl fmt::Display for DenyReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::AlwaysDenied => "this type is always refused",
            Self::NotAllowed => "this type is not allowed",
            Self::Denied => "this type is denied",
            Self::UnknownType => "the type of this file is unknown",
        })
    }
}

/// The policy's answer for one type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny(DenyReason),
}

/// A policy setting that cannot be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    #[error("unknown file type or group: {0}")]
    UnknownEntry(String),
    #[error("unknown file policy: {0}")]
    UnknownMode(String),
}

/// The admin's file policy, built once from the settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilePolicy {
    mode: PolicyMode,
    allow: BTreeSet<String>,
    allow_exact: BTreeSet<String>,
    deny: BTreeSet<String>,
    always_deny: BTreeSet<String>,
    override_always_deny: bool,
}

impl FilePolicy {
    /// Builds a policy from group names (`pdf`, `office`, `executables`…) and exact media
    /// types, all ASCII case-insensitive. A name that is neither is refused, so a typo
    /// cannot widen or narrow the policy silently.
    pub fn parse(
        mode: PolicyMode,
        allow: &[String],
        deny: &[String],
        always_deny: &[String],
    ) -> Result<Self, PolicyError> {
        let (allow, allow_exact) = expand(allow)?;
        Ok(Self {
            mode,
            allow,
            allow_exact,
            deny: expand(deny)?.0,
            always_deny: expand(always_deny)?.0,
            override_always_deny: false,
        })
    }

    /// With `true`, an exact media type listed in `allow` is accepted although it is always
    /// denied. A group never lifts the always-deny list.
    #[must_use]
    pub fn with_override_always_deny(mut self, enabled: bool) -> Self {
        self.override_always_deny = enabled;
        self
    }

    /// Whether the policy accepts the detected type. The caller checks the hash blocklist
    /// after this.
    pub fn decide(&self, detected: &Detected) -> Decision {
        let media_type = detected.media_type;
        if self.is_always_denied(media_type) {
            return Decision::Deny(DenyReason::AlwaysDenied);
        }
        if media_type == OCTET_STREAM {
            return match self.mode {
                PolicyMode::Any => Decision::Allow,
                _ => Decision::Deny(DenyReason::UnknownType),
            };
        }
        match self.mode {
            PolicyMode::Any => Decision::Allow,
            PolicyMode::Allowlist if self.allow.contains(media_type) => Decision::Allow,
            PolicyMode::Allowlist => Decision::Deny(DenyReason::NotAllowed),
            PolicyMode::Denylist if self.deny.contains(media_type) => {
                Decision::Deny(DenyReason::Denied)
            }
            PolicyMode::Denylist => Decision::Allow,
        }
    }

    fn is_always_denied(&self, media_type: &str) -> bool {
        self.always_deny.contains(media_type)
            && !(self.override_always_deny && self.allow_exact.contains(media_type))
    }
}

/// The media types of the entries, and those the entries name exactly.
fn expand(entries: &[String]) -> Result<(BTreeSet<String>, BTreeSet<String>), PolicyError> {
    let mut types = BTreeSet::new();
    let mut exact = BTreeSet::new();
    for entry in entries {
        let name = entry.trim().to_ascii_lowercase();
        if groups::is_group(&name) {
            types.extend(groups::members(&name).map(str::to_owned));
        } else if is_media_type(&name) {
            types.insert(name.clone());
            exact.insert(name);
        } else {
            return Err(PolicyError::UnknownEntry(name));
        }
    }
    Ok((types, exact))
}

fn is_media_type(name: &str) -> bool {
    let token = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
    };
    name.len() <= MAX_TYPE_BYTES
        && name
            .split_once('/')
            .is_some_and(|(kind, subtype)| token(kind) && token(subtype))
}
