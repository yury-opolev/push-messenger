//! The lifecycle policy of the archive's storage account (docs/audit-trail.md, "Capacity and
//! tiers"). No code of push-audit moves or deletes an object: the account's management
//! policy does, and `push-audit lifecycle-policy` only prints that policy from the settings,
//! for the operator to apply.
//!
//! Objects move to cooler tiers at the ages of `audit.tiering`. They are deleted a week after
//! the storage lock ends, so the lock is always the one that decides. The data plane cannot
//! read the policy, so the status only shows hints when objects are older than the policy
//! says they should be ([`Rules::lag`]).

use anyhow::Context;
use chrono::{DateTime, Utc};
use push_audit::AuditConfig;
use serde_json::{Value, json};

use crate::config::ARCHIVE_URL;
use crate::lock_probe::{Backend, lock_days};
use crate::sink::bucket::{ObjectVersion, Tier};

/// How many days after the end of the lock the policy deletes an object.
pub const GRACE_DAYS: i64 = 7;

/// How many days an object may be past its age before the status calls the policy late. The
/// policy runs once a day, and can take a day or two to reach every blob.
const SLACK_DAYS: i64 = 3;

const SETTLE: &str = "daysAfterLastTierChangeGreaterThan";

/// How long a blob stays in its tier before it may move to the archive tier.
const SETTLE_DAYS: i64 = 7;

/// The ages that the policy applies, in days. A tier without an age is skipped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rules {
    pub cool_after_days: Option<i64>,
    pub cold_after_days: Option<i64>,
    pub archive_after_days: Option<i64>,
    /// When the policy deletes an object: the lock's days and a week.
    pub delete_after_days: i64,
    /// A legal hold is on: Azure keeps held blobs, so a late deletion is expected.
    pub legal_hold: bool,
}

/// What the status can say about the policy from the objects it sees.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lag {
    /// An object is in a warmer tier than its age says.
    pub tiering: bool,
    /// An object still exists after the policy should have deleted it.
    pub expiry: bool,
}

impl Rules {
    pub fn of(audit: &AuditConfig) -> Rules {
        let tiering = &audit.tiering;
        Rules {
            cool_after_days: tiering.cool_after_days,
            cold_after_days: tiering.cold_after_days,
            archive_after_days: tiering.archive_after_days,
            delete_after_days: lock_days(&audit.retention) + GRACE_DAYS,
            legal_hold: audit.retention.legal_hold,
        }
    }

    /// The tiers with their ages, coolest last.
    fn ages(&self) -> [(Tier, Option<i64>); 3] {
        [
            (Tier::Cool, self.cool_after_days),
            (Tier::Cold, self.cold_after_days),
            (Tier::Archive, self.archive_after_days),
        ]
    }

    /// The tier that an object of `age_days` days should have by now.
    fn expected(&self, age_days: i64) -> Tier {
        let reached = |age: Option<i64>| age.is_some_and(|age| age_days >= age);
        self.ages()
            .into_iter()
            .rev()
            .find(|(_, age)| reached(*age))
            .map_or(Tier::Hot, |(tier, _)| tier)
    }

    /// Whether the policy looks late for `versions`, as of `now`. An archived object that was
    /// brought back to cold is not late.
    pub fn lag(&self, versions: &[ObjectVersion], now: DateTime<Utc>) -> Lag {
        let mut lag = Lag::default();
        for version in versions {
            let (Some(written), Some(tier)) = (version.written, version.tier) else {
                continue;
            };
            let age = (now - written).num_days();
            lag.expiry |= !self.legal_hold && age >= self.delete_after_days + SLACK_DAYS;
            let needed = rank(self.expected(age - SLACK_DAYS)).min(rank(Tier::Cold));
            lag.tiering |= rank(tier) < needed;
        }
        lag
    }

    /// The management policy as the Azure management API takes it. `container` and `prefix`
    /// are where the archive lives in the account. Day objects and attachment copies may go to
    /// the archive tier. Manifests stay online, at cool or cold at the coolest, because every
    /// export reads them.
    pub fn policy(&self, container: &str, prefix: &str) -> Value {
        let folder = |name: &str| format!("{container}/{prefix}{name}");
        json!({
            "rules": [
                self.rule("push-audit-archive", vec![folder("days/"), folder("attachments/")], true),
                self.rule("push-audit-manifests", vec![folder("manifests/")], false),
            ]
        })
    }

    fn rule(&self, name: &str, matches: Vec<String>, archive: bool) -> Value {
        json!({
            "enabled": true,
            "name": name,
            "type": "Lifecycle",
            "definition": {
                "filters": { "blobTypes": ["blockBlob"], "prefixMatch": matches },
                "actions": {
                    "baseBlob": self.actions("daysAfterModificationGreaterThan", archive),
                    "version": self.actions("daysAfterCreationGreaterThan", archive),
                }
            }
        })
    }

    /// The tier and delete actions, each counting its days from the event `since`. A move to
    /// the archive tier also waits until the blob has been in its tier for a week, so a blob
    /// that was asked back is not archived again at once.
    fn actions(&self, since: &str, archive: bool) -> Value {
        let mut actions = serde_json::Map::new();
        let archive_after = self.archive_after_days.filter(|_| archive);
        for (name, age) in [
            ("tierToCool", self.cool_after_days),
            ("tierToCold", self.cold_after_days),
            ("tierToArchive", archive_after),
            ("delete", Some(self.delete_after_days)),
        ] {
            let Some(days) = age else { continue };
            let mut action = json!({ since: days });
            if name == "tierToArchive" {
                action[SETTLE] = json!(SETTLE_DAYS);
            }
            actions.insert(name.into(), action);
        }
        Value::Object(actions)
    }
}

/// How warm a tier is: 0 for hot up to 3 for archive. A blob that is coming back counts as
/// cold.
fn rank(tier: Tier) -> u8 {
    match tier {
        Tier::Hot => 0,
        Tier::Cool => 1,
        Tier::Cold | Tier::Rehydrating => 2,
        Tier::Archive => 3,
    }
}

/// The container and the folder of an Azure archive URL, such as
/// `https://account.blob.core.windows.net/container/prefix`.
fn location(url: &str) -> anyhow::Result<(String, String)> {
    anyhow::ensure!(
        Backend::of(url) == Some(Backend::Azure),
        "a lifecycle policy is an Azure feature: {ARCHIVE_URL} must name an Azure archive"
    );
    let parsed = url::Url::parse(url).context("the archive URL is not valid")?;
    let path = parsed.path().trim_matches('/');
    let (container, prefix) = path.split_once('/').unwrap_or((path, ""));
    anyhow::ensure!(!container.is_empty(), "the archive URL names no container");
    let prefix = match prefix.is_empty() {
        true => String::new(),
        false => format!("{}/", prefix.trim_end_matches('/')),
    };
    Ok((container.to_string(), prefix))
}

/// `push-audit lifecycle-policy`: the policy for the settings in the environment, as JSON.
pub fn command(lookup: &dyn Fn(&str) -> Option<String>) -> anyhow::Result<String> {
    let audit = AuditConfig::from_lookup(lookup).context("the audit settings")?;
    audit.validate().context("the audit settings")?;
    let url = lookup(ARCHIVE_URL).with_context(|| format!("{ARCHIVE_URL} must be set"))?;
    let (container, prefix) = location(&url)?;
    let policy = Rules::of(&audit).policy(&container, &prefix);
    Ok(format!("{}\n", serde_json::to_string_pretty(&policy)?))
}

#[cfg(test)]
mod tests;
