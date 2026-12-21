//! Running an export: each day in order through the day source, the data files, the access
//! record, and `package.json` last.
//!
//! The access record is queued before the package is published. If it cannot be queued, the
//! files are deleted and nothing is published, so no package exists without its record.

use push_audit::Exports;
use push_audit::record::trail::{AccessAction, AccessFilter, ActorFilter, FilterMode};
use serde::Serialize;
use uuid::Uuid;

use super::ExportError;
use super::attachments;
use super::package::{Describe, PACKAGE_FILE, PackageMeta, PackageTarget, PackageWriter, StreamId};
use super::plan::{DayPlan, DayRange};
use super::report::{Anchor, DayReport, ExportReport};
use super::source::{DayOutcome, DaySource};
use crate::access::{AccessEntry, AccessLog, AdminActor, security_line};
use crate::hot::Query;
use crate::hot::query::{ActorRole, Matcher};

/// What was asked for: the days, the filters and the target as it is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportRequest {
    pub range: DayRange,
    pub conversation: Option<Uuid>,
    pub actor: Option<(Uuid, ActorRole)>,
    /// The target as the access record and the report show it.
    pub target: String,
}

impl ExportRequest {
    pub fn query(&self) -> Query {
        Query {
            from: self.range.from,
            to: self.range.to,
            conversation: self.conversation,
            actor: self.actor,
        }
    }

    /// The filters as the access record states them.
    pub fn filter(&self) -> AccessFilter {
        AccessFilter {
            conversation_id: self.conversation,
            actor: self.actor.map(|(id, role)| ActorFilter {
                id,
                mode: match role {
                    ActorRole::Author => FilterMode::Author,
                    ActorRole::Member => FilterMode::Member,
                    ActorRole::Both => FilterMode::Both,
                },
            }),
            from_day: self.range.from,
            to_day: self.range.to,
        }
    }
}

/// What an export reads from and writes to.
pub struct Job<'job> {
    pub source: &'job mut dyn DaySource,
    pub package: &'job dyn PackageTarget,
    pub access: &'job dyn AccessLog,
    pub exports: &'job Exports,
    pub plans: Vec<DayPlan>,
    pub anchor: Option<Anchor>,
}

/// A published package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Finished {
    pub export_id: Uuid,
    pub report: ExportReport,
    pub package: PackageMeta,
}

/// Runs the export and publishes its package. The access is recorded first, as an intent, so
/// that an export that fails or is cut off still leaves its record. On failure it deletes what
/// it wrote. The caller must run it to its end: a dropped future skips the cleanup.
pub async fn run_export(
    job: Job<'_>,
    request: &ExportRequest,
    requester: &AdminActor,
    export_id: Uuid,
) -> Result<Finished, ExportError> {
    let intent = entry(request, requester, None);
    job.access.record(&intent).await?;
    let mut writer = PackageWriter::new(job.package);
    match write_package(job, request, requester, export_id, &mut writer).await {
        Ok(finished) => Ok(finished),
        Err(error) => {
            writer.discard().await;
            Err(error)
        }
    }
}

/// The access record of an export: with the count once it is known.
fn entry(request: &ExportRequest, requester: &AdminActor, records: Option<u64>) -> AccessEntry {
    AccessEntry {
        actor: requester.clone(),
        action: AccessAction::Export,
        filter: Some(request.filter()),
        records,
        target: Some(request.target.clone()),
    }
}

async fn write_package(
    job: Job<'_>,
    request: &ExportRequest,
    requester: &AdminActor,
    export_id: Uuid,
    writer: &mut PackageWriter<'_>,
) -> Result<Finished, ExportError> {
    let days = write_data(job.source, &job.plans, request, writer).await?;
    let report = ExportReport::new(days, job.anchor);
    writer
        .put("report.json", serde_json::to_vec_pretty(&report)?)
        .await?;
    let completed = entry(request, requester, Some(report.records()));
    job.access.record(&completed).await?;
    let filter = request.filter();
    let describe = Describe {
        export_id,
        created_at: chrono::Utc::now(),
        requested_by: requester,
        filter: &filter,
        records: report.records(),
    };
    let package = PackageMeta::new(describe, job.exports, writer.files());
    writer.put(PACKAGE_FILE, package.encode()?).await?;
    security_line(&completed);
    Ok(Finished {
        export_id,
        report,
        package,
    })
}

/// Writes the record lines, the attachments they name and the manifests, day by day.
async fn write_data(
    source: &mut dyn DaySource,
    plans: &[DayPlan],
    request: &ExportRequest,
    writer: &mut PackageWriter<'_>,
) -> Result<Vec<DayReport>, ExportError> {
    let mut matcher = Matcher::new(&request.query());
    let records = writer.open_lines("records.jsonl").await?;
    let attached = writer.open_lines("attachments.jsonl").await?;
    let mut reports = Vec::with_capacity(plans.len());
    for plan in plans {
        let outcome = source.day(plan, &mut matcher).await?;
        write_day(writer, (records, attached), &outcome).await?;
        reports.push(outcome.report);
    }
    writer.close_lines(records).await?;
    writer.close_lines(attached).await?;
    Ok(reports)
}

async fn write_day(
    writer: &mut PackageWriter<'_>,
    (records, attached): (StreamId, StreamId),
    outcome: &DayOutcome,
) -> Result<(), ExportError> {
    for line in &outcome.lines {
        writer.line(records, line).await?;
        for entry in attachments::entries(line) {
            writer
                .line(attached, &serde_json::to_string(&entry)?)
                .await?;
        }
    }
    if let Some(manifest) = &outcome.manifest {
        let name = format!("manifests/{}/{}.json", manifest.shard, manifest.day);
        writer.put(&name, manifest.encode().into_bytes()).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
