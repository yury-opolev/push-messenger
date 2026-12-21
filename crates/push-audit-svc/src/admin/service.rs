//! The admin actions on a running trail: the status, the export and (in `loads`) the load.
//!
//! An export resolves its target against the allow list first, before anything is read or
//! recorded, so a refused target leaves no access record. It then reads the ledger and the
//! stores, writes the package, queues the access record and publishes `package.json` last.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use push_audit::Exports;
use push_audit::record::Timestamp;
use push_audit::record::trail::AccessAction;
use push_store::Connector;
use tokio::sync::Semaphore;
use uuid::Uuid;

use super::actions::{ActionError, AdminActions, ExportDone, LoadDone};
use super::loads::Rehydrate;
use super::request::{ExportInput, LoadInput};
use crate::access::{AccessEntry, AccessLog, AdminActor, security_line};
use crate::archive::Stores;
use crate::archive::read_ledger::ReadLedger;
use crate::export::facts;
use crate::export::package::StorePackage;
use crate::export::plan::plan;
use crate::export::run::{ExportRequest, Job, run_export};
use crate::export::source::Combined;
use crate::export::target::{TargetError, TargetUrl, confine, resolve};
use crate::hot::Hot;
use crate::sink::{self, S3Options};
use crate::status::{Status, StatusSettings, StatusSources, collect};

/// How many exports may run at once. A wide export reads many days.
const CONCURRENT_EXPORTS: usize = 2;

/// What the admin actions use.
pub struct TrailAdmin {
    pub connector: Connector,
    pub stores: Stores,
    pub hot: Hot,
    /// The limits of a load, or `None` when the hot store is off.
    pub rehydrate: Option<Rehydrate>,
    pub shard: u32,
    pub exports: Exports,
    /// The archive and staging URLs: no export is written into them.
    pub forbidden: Vec<String>,
    pub s3: S3Options,
    pub access: Arc<dyn AccessLog>,
    pub status: StatusSettings,
    pub sources: Arc<dyn StatusSources>,
    pub permits: Semaphore,
}

impl TrailAdmin {
    pub fn permits() -> Semaphore {
        Semaphore::new(CONCURRENT_EXPORTS)
    }

    async fn open_package(
        &self,
        target: &TargetUrl,
        export_id: Uuid,
    ) -> Result<StorePackage, ActionError> {
        if let Some(directory) = target.local_path() {
            tokio::fs::create_dir_all(&directory)
                .await
                .map_err(unavailable)?;
        }
        let store = sink::open(&target.open_url(), &self.s3)
            .await
            .map_err(unavailable)?;
        Ok(StorePackage::new(store, export_id))
    }
}

#[async_trait]
impl AdminActions for TrailAdmin {
    async fn status(&self, actor: &AdminActor) -> Result<Status, ActionError> {
        let status = collect(self.sources.as_ref(), &self.status, Utc::now())
            .await
            .map_err(unavailable)?;
        let entry = AccessEntry {
            actor: actor.clone(),
            action: AccessAction::Status,
            filter: None,
            records: None,
            target: None,
        };
        self.access.record(&entry).await.map_err(unavailable)?;
        security_line(&entry);
        Ok(status)
    }

    async fn load(&self, actor: &AdminActor, input: LoadInput) -> Result<LoadDone, ActionError> {
        self.load_days(actor, input).await
    }

    async fn export(
        &self,
        actor: &AdminActor,
        input: ExportInput,
    ) -> Result<ExportDone, ActionError> {
        let _permit = self.permits.try_acquire().map_err(|_| ActionError::Busy)?;
        let forbidden: Vec<&str> = self.forbidden.iter().map(String::as_str).collect();
        let target = resolve(&input.target, &self.exports.allowed_targets, &forbidden)
            .map_err(refused_target)?;
        confine(&target, &self.exports.allowed_targets, &forbidden).map_err(refused_target)?;
        let request = ExportRequest {
            range: input.range,
            conversation: input.conversation,
            actor: input.actor,
            target: target.shown(),
        };
        let export_id = Uuid::now_v7();
        let package = self.open_package(&target, export_id).await?;
        let mut ledger = ReadLedger::connect(&self.connector.options())
            .await
            .map_err(unavailable)?;
        let today = Timestamp(Utc::now()).day();
        let reader = self.hot.reader();
        let facts = facts::collect(
            &mut ledger,
            reader.as_ref(),
            self.shard,
            request.range,
            today,
        )
        .await
        .map_err(unavailable)?;
        let anchor = facts::anchor(&mut ledger, self.shard)
            .await
            .map_err(unavailable)?;
        let mut source = Combined::new(self.stores.clone(), Box::new(ledger), reader, self.shard);
        let job = Job {
            source: &mut source,
            package: &package,
            access: self.access.as_ref(),
            exports: &self.exports,
            plans: plan(request.range, &facts),
            anchor,
        };
        let finished = run_export(job, &request, actor, export_id)
            .await
            .map_err(unavailable)?;
        Ok(ExportDone {
            target: request.target,
            finished,
        })
    }
}

pub(super) fn unavailable(error: impl std::fmt::Display) -> ActionError {
    ActionError::Unavailable(error.to_string())
}

fn refused_target(error: TargetError) -> ActionError {
    match error {
        TargetError::NotAllowed => ActionError::TargetNotAllowed,
        TargetError::Unsupported => ActionError::TargetUnsupported,
        TargetError::Malformed => ActionError::TargetMalformed,
    }
}
