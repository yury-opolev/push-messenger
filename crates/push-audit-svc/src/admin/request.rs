//! The body of an export request, and its checks. A bad request never reaches the trail.

use push_audit::record::Day;
use serde::Deserialize;
use uuid::Uuid;

use crate::export::plan::DayRange;
use crate::hot::query::ActorRole;

/// The longest range one request may cover, in days.
pub const MAX_RANGE_DAYS: u64 = 400;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportBody {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub conversation: Option<Uuid>,
    #[serde(default)]
    pub actor: Option<ActorBody>,
    pub target: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActorBody {
    pub id: Uuid,
    /// `author`, `member` or `both`. Without it, `both`.
    #[serde(default)]
    pub mode: Option<String>,
}

/// An export request that passed its checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportInput {
    pub range: DayRange,
    pub conversation: Option<Uuid>,
    pub actor: Option<(Uuid, ActorRole)>,
    /// The target as the caller wrote it. The service resolves it.
    pub target: String,
}

/// Why a request is refused, in words for the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invalid(pub &'static str);

/// Checks the days, the range and the filter of a request made on `today`.
pub fn validate(body: ExportBody, today: Day) -> Result<ExportInput, Invalid> {
    let (range, actor) = scope(&body.from, &body.to, body.actor, today)?;
    Ok(ExportInput {
        range,
        conversation: body.conversation,
        actor,
        target: body.target,
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoadBody {
    pub from: String,
    pub to: String,
    /// What the load is for. It is recorded in the access record; whole days are loaded.
    #[serde(default)]
    pub conversation: Option<Uuid>,
    #[serde(default)]
    pub actor: Option<ActorBody>,
}

/// A load request that passed its checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadInput {
    pub range: DayRange,
    pub conversation: Option<Uuid>,
    pub actor: Option<(Uuid, ActorRole)>,
}

/// Checks a load request made on `today`, like an export request.
pub fn validate_load(body: LoadBody, today: Day) -> Result<LoadInput, Invalid> {
    let (range, actor) = scope(&body.from, &body.to, body.actor, today)?;
    Ok(LoadInput {
        range,
        conversation: body.conversation,
        actor,
    })
}

type Actor = Option<(Uuid, ActorRole)>;

fn scope(
    from: &str,
    to: &str,
    actor_body: Option<ActorBody>,
    today: Day,
) -> Result<(DayRange, Actor), Invalid> {
    let from: Day = from
        .parse()
        .map_err(|_| Invalid("from must be a day written YYYY-MM-DD"))?;
    let to: Day = to
        .parse()
        .map_err(|_| Invalid("to must be a day written YYYY-MM-DD"))?;
    let range = DayRange { from, to };
    match range.day_count() {
        None => return Err(Invalid("from must not be after to")),
        Some(days) if days > MAX_RANGE_DAYS => {
            return Err(Invalid("the range must not be longer than 400 days"));
        }
        Some(_) => {}
    }
    if to > today {
        return Err(Invalid("to must not be a day that has not begun"));
    }
    Ok((range, actor_body.map(actor).transpose()?))
}
fn actor(body: ActorBody) -> Result<(Uuid, ActorRole), Invalid> {
    let role = match body.mode.as_deref() {
        None | Some("both") => ActorRole::Both,
        Some("author") => ActorRole::Author,
        Some("member") => ActorRole::Member,
        Some(_) => return Err(Invalid("mode must be author, member or both")),
    };
    Ok((body.id, role))
}

#[cfg(test)]
mod tests;
