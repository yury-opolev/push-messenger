//! The legal hold of the archive. With `retention.legalHold` on, every version of a day is held.
//! With it off, push-audit clears the holds that it set.
//!
//! Azure's hold has no owner, so a person may have set one for a legal case. push-audit writes
//! down each hold that it sets ([`HoldBook`]) and clears no other.
//!
//! Each pass lists the archive with its holds and compares that with the book. So it finds what
//! anybody changed, and nothing depends on an earlier pass that got to the end. Objects written
//! while the hold is on are held as they are written ([`TrailStore::holding_new`]).

use std::collections::BTreeSet;

use push_audit::record::Day;

use super::RetentionError;
use super::holds::{HoldBook, Noted, VersionKey};
use crate::sink::{LegalHold, SinkError, TrailStore};

/// The folders of the archive that hold days. All but `attachments` are named
/// `<folder>/<shard>/<day>...`; a copy of attachment bytes is `attachments/<day>/<id>`.
const FOLDERS: [&str; 4] = ["days", "manifests", "committed", "attachments"];

/// A version of an archive object as the archive lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub key: VersionKey,
    pub day: Day,
    pub held: bool,
}

/// What a pass did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub set: u64,
    pub cleared: u64,
    pub refused: u64,
    /// Those that could not be cleared for another reason.
    pub failed: u64,
    /// Why the first of these was not cleared, for the log.
    pub why: Option<String>,
}

/// What a pass has to do, from the archive and the book.
#[derive(Debug, Default)]
struct Plan {
    /// Not held, and the hold is wanted.
    set: Vec<(VersionKey, Day)>,
    /// Holds of push-audit that are not wanted any more.
    clear: Vec<Noted>,
    /// Held, and not known to be of push-audit.
    others: Vec<(VersionKey, Day)>,
    /// In the book, and not held any more.
    gone: Vec<VersionKey>,
}

/// Compares the archive with the book and sets or clears at most `limit` holds. A hold that the
/// archive refuses to clear stays in the book for the next pass, and the others go on.
pub async fn sweep(
    book: &mut dyn HoldBook,
    archive: &TrailStore,
    wanted: bool,
    limit: usize,
) -> Result<Swept, RetentionError> {
    let Some(holder) = archive.holder() else {
        return match wanted {
            true => Err(RetentionError::NoHolder),
            false => Ok(Swept::default()),
        };
    };
    // The book first: a hold that is written down after this is not in it, so an older list
    // cannot make it look gone.
    let known = book.all().await?;
    if wanted && known.iter().any(|noted| noted.refused_at.is_some()) {
        book.forget_refusals().await?;
    }
    let plan = plan(known, list(holder.as_ref()).await?, wanted);
    book.gone(&plan.gone).await?;
    book.note_others(&plan.others).await?;
    let mut swept = Swept::default();
    for (key, day) in plan.set.iter().take(limit) {
        holder.set_hold(&key.0, &key.1, true).await?;
        book.note_own(key, *day).await?;
        swept.set += 1;
    }
    for noted in plan.clear.iter().take(limit) {
        clear(book, holder.as_ref(), &noted.key, &mut swept).await?;
    }
    Ok(swept)
}

fn plan(known: Vec<Noted>, listed: Vec<Listed>, wanted: bool) -> Plan {
    let mut plan = Plan::default();
    let mut book: std::collections::BTreeMap<VersionKey, Noted> = known
        .into_iter()
        .map(|noted| (noted.key.clone(), noted))
        .collect();
    for Listed { key, day, held } in listed {
        let noted = book.remove(&key);
        match (held, noted) {
            // An earlier pass stopped while it cleared this one, and it is held. A person may have
            // held it since, so it is not push-audit's own any more.
            (true, Some(noted)) if noted.clearing => plan.others.push((key, day)),
            (true, Some(noted)) if noted.own && !wanted => plan.clear.push(noted),
            (true, Some(_)) => {}
            (true, None) => plan.others.push((key, day)),
            (false, noted) => {
                plan.gone.extend(noted.map(|noted| noted.key));
                if wanted {
                    plan.set.push((key, day));
                }
            }
        }
    }
    plan.gone.extend(book.into_keys());
    // The oldest first: their lock ends first, and then only the hold keeps them.
    plan.set.sort_by_key(|(_, day)| *day);
    // Refused ones come last, the longest ago first, so they keep nobody waiting.
    plan.clear.sort_by_key(|noted| noted.refused_at);
    plan
}

/// Clears one hold of push-audit. The book says so before, because a pass can stop in between.
async fn clear(
    book: &mut dyn HoldBook,
    holder: &dyn LegalHold,
    key: &VersionKey,
    swept: &mut Swept,
) -> Result<(), RetentionError> {
    book.clearing(key).await?;
    match holder.set_hold(&key.0, &key.1, false).await {
        Ok(()) => {
            book.gone(std::slice::from_ref(key)).await?;
            swept.cleared += 1;
        }
        Err(refused @ SinkError::HoldRefused { .. }) => {
            book.refused(key).await?;
            swept.refused += 1;
            swept.why.get_or_insert_with(|| refused.to_string());
        }
        // Such as a server that is busy. The book must not stay in doubt about who holds this one.
        Err(failed) => match holder.held(&key.0, &key.1).await? {
            true => {
                book.kept(key).await?;
                swept.failed += 1;
                swept.why.get_or_insert_with(|| failed.to_string());
            }
            false => {
                book.gone(std::slice::from_ref(key)).await?;
                swept.cleared += 1;
            }
        },
    }
    Ok(())
}

/// Every version of the archive's days, with its hold. A delete marker has no version to hold,
/// and an object that belongs to no day is left out.
pub(super) async fn list(holder: &dyn LegalHold) -> Result<Vec<Listed>, SinkError> {
    let mut listed = Vec::new();
    for folder in FOLDERS {
        let versions = holder.list(&format!("{folder}/")).await?;
        listed.extend(versions.into_iter().filter_map(|(version, held)| {
            let day = day_of(&version.name).filter(|_| !version.delete_marker)?;
            Some(Listed {
                key: (version.name, version.version),
                day,
                held,
            })
        }));
    }
    Ok(listed)
}

/// The days that have a held object.
pub(super) async fn held_days(holder: &dyn LegalHold) -> Result<BTreeSet<Day>, SinkError> {
    let listed = list(holder).await?;
    let held = listed.into_iter().filter(|listed| listed.held);
    Ok(held.map(|listed| listed.day).collect())
}

/// The day an archive object belongs to, from `<folder>/<shard>/<day>[...]` or
/// `attachments/<day>/<id>`.
pub(super) fn day_of(name: &str) -> Option<Day> {
    let mut parts = name.split('/');
    let index = if parts.next() == Some("attachments") {
        0
    } else {
        1
    };
    let part = parts.nth(index)?;
    part.trim_end_matches(".json").parse().ok()
}

#[cfg(test)]
pub(crate) mod tests;
