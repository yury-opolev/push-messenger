//! The files of an export package and how they are written: each data file, then the
//! description `package.json` last, so a package without it is not a package.
//!
//! The server writes the package, and the CLI only names the target. The writer hashes each
//! file as it goes, lists the hashes in `package.json`, and deletes what it wrote when the
//! export fails.

use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Days, Utc};
use futures_util::TryStreamExt;
use push_audit::Exports;
use push_audit::record::Timestamp;
use push_audit::record::trail::AccessFilter;
use push_domain::ByteStream;
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::access::AdminActor;
use crate::sink::{SinkError, StreamedObject, TrailStore};

/// The name of the description that is written last.
pub const PACKAGE_FILE: &str = "package.json";

/// Where the files of one package go.
#[async_trait]
pub trait PackageTarget: Send + Sync {
    async fn create(&self, name: &str, bytes: Vec<u8>) -> Result<(), SinkError>;

    async fn create_streamed(&self, name: &str) -> Result<StreamedObject, SinkError>;

    async fn delete(&self, name: &str) -> Result<(), SinkError>;
}

/// The folder `<export id>` of a store.
pub struct StorePackage {
    store: TrailStore,
    folder: String,
}

impl StorePackage {
    pub fn new(store: TrailStore, export_id: Uuid) -> StorePackage {
        StorePackage {
            store,
            folder: export_id.to_string(),
        }
    }

    fn path(&self, name: &str) -> String {
        format!("{}/{name}", self.folder)
    }
}

#[async_trait]
impl PackageTarget for StorePackage {
    async fn create(&self, name: &str, bytes: Vec<u8>) -> Result<(), SinkError> {
        self.store.create(&self.path(name), bytes).await
    }

    async fn create_streamed(&self, name: &str) -> Result<StreamedObject, SinkError> {
        self.store.create_streamed(&self.path(name)).await
    }

    async fn delete(&self, name: &str) -> Result<(), SinkError> {
        self.store.delete(&self.path(name)).await
    }
}

/// Who asked for the export.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Requester {
    pub kind: &'static str,
    pub id: Uuid,
    pub session: String,
}

/// `package.json`: what the package is, who asked, how long it is kept and what it holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PackageMeta {
    pub export_id: Uuid,
    /// The classification label that the settings give to exports.
    pub label: String,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
    pub requested_by: Requester,
    pub filter: AccessFilter,
    pub records: u64,
    /// The SHA-256 of each file, by name. `package.json` is not listed.
    pub files: BTreeMap<String, String>,
}

/// What a package describes about itself, besides its files.
pub struct Describe<'export> {
    pub export_id: Uuid,
    pub created_at: DateTime<Utc>,
    pub requested_by: &'export AdminActor,
    pub filter: &'export AccessFilter,
    pub records: u64,
}

impl PackageMeta {
    /// The description of a package that expires `exports.expiry_days` after it was made.
    pub fn new(
        describe: Describe<'_>,
        exports: &Exports,
        files: BTreeMap<String, String>,
    ) -> PackageMeta {
        let days = u64::try_from(exports.expiry_days).unwrap_or(0);
        let expires = describe
            .created_at
            .checked_add_days(Days::new(days))
            .unwrap_or(describe.created_at);
        PackageMeta {
            export_id: describe.export_id,
            label: exports.label.clone(),
            created_at: Timestamp(describe.created_at),
            expires_at: Timestamp(expires),
            requested_by: Requester {
                kind: "admin",
                id: describe.requested_by.id,
                session: describe.requested_by.session.clone(),
            },
            filter: describe.filter.clone(),
            records: describe.records,
            files,
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec_pretty(self)
    }
}

/// A file of JSON lines that is being written.
struct LineFile {
    name: String,
    object: StreamedObject,
    hasher: Sha256,
}

/// Names an open stream of a [`PackageWriter`].
#[derive(Clone, Copy, Debug)]
pub struct StreamId(usize);

/// Writes the files of one package and remembers what it wrote.
pub struct PackageWriter<'target> {
    target: &'target dyn PackageTarget,
    /// Every file that was created, so a failed export can delete them.
    created: Vec<String>,
    files: BTreeMap<String, String>,
    streams: Vec<Option<LineFile>>,
}

impl<'target> PackageWriter<'target> {
    pub fn new(target: &'target dyn PackageTarget) -> PackageWriter<'target> {
        PackageWriter {
            target,
            created: Vec::new(),
            files: BTreeMap::new(),
            streams: Vec::new(),
        }
    }

    /// Writes a whole file.
    pub async fn put(&mut self, name: &str, bytes: Vec<u8>) -> Result<(), SinkError> {
        let hash = hex(&Sha256::digest(&bytes));
        self.target.create(name, bytes).await?;
        self.created.push(name.to_string());
        self.files.insert(name.to_string(), hash);
        Ok(())
    }

    /// Writes a file from `body`, part by part. A body that fails leaves nothing of the file:
    /// the file is aborted and the failure is returned, because the store itself is fine.
    pub async fn put_stream(
        &mut self,
        name: &str,
        mut body: ByteStream,
    ) -> Result<Streamed, SinkError> {
        let mut object = self.target.create_streamed(name).await?;
        let mut hasher = Sha256::new();
        let failure = match pump(&mut object, &mut body, &mut hasher).await {
            Ok(failure) => failure,
            Err(error) => {
                object.abort().await;
                return Err(error);
            }
        };
        if let Some(reason) = failure {
            object.abort().await;
            return Ok(Streamed::Unreadable(reason));
        }
        object.finish().await?;
        self.created.push(name.to_string());
        self.files.insert(name.to_string(), hex(&hasher.finalize()));
        Ok(Streamed::Written)
    }

    /// Starts a file of lines.
    pub async fn open_lines(&mut self, name: &str) -> Result<StreamId, SinkError> {
        let object = self.target.create_streamed(name).await?;
        self.streams.push(Some(LineFile {
            name: name.to_string(),
            object,
            hasher: Sha256::new(),
        }));
        Ok(StreamId(self.streams.len() - 1))
    }

    /// Appends one line, and its line break, to an open file. It waits while the store is
    /// behind, so the lines queued for upload stay bounded.
    pub async fn line(&mut self, id: StreamId, text: &str) -> Result<(), SinkError> {
        let Some(Some(file)) = self.streams.get_mut(id.0) else {
            return Ok(());
        };
        file.hasher.update(text.as_bytes());
        file.hasher.update(b"\n");
        file.object.write(text.as_bytes()).await?;
        file.object.write(b"\n").await
    }

    /// Completes an open file.
    pub async fn close_lines(&mut self, id: StreamId) -> Result<(), SinkError> {
        let Some(file) = self.streams.get_mut(id.0).and_then(Option::take) else {
            return Ok(());
        };
        let LineFile {
            name,
            object,
            hasher,
        } = file;
        object.finish().await?;
        self.created.push(name.clone());
        self.files.insert(name, hex(&hasher.finalize()));
        Ok(())
    }

    /// The SHA-256 of each file written so far.
    pub fn files(&self) -> BTreeMap<String, String> {
        self.files.clone()
    }

    /// Gives up the package: open files are aborted and written ones are deleted. A file that
    /// cannot be deleted is logged, and the export fails with its first error all the same.
    pub async fn discard(mut self) {
        for file in self.streams.drain(..).flatten() {
            file.object.abort().await;
        }
        for name in &self.created {
            if let Err(error) = self.target.delete(name).await {
                tracing::warn!(file = %name, error = %error, "an export file was not deleted");
            }
        }
    }
}

/// How a file that is written from a stream ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Streamed {
    Written,
    /// The stream failed, and nothing of the file was kept.
    Unreadable(String),
}

/// Writes the parts of `body` to `object` and hashes them. The failure of the body is returned
/// as its reason, and the failure of the store as an error.
async fn pump(
    object: &mut StreamedObject,
    body: &mut ByteStream,
    hasher: &mut Sha256,
) -> Result<Option<String>, SinkError> {
    loop {
        match body.try_next().await {
            Ok(Some(part)) => {
                hasher.update(&part);
                object.write(&part).await?;
            }
            Ok(None) => return Ok(None),
            Err(error) => return Ok(Some(error.to_string())),
        }
    }
}

fn hex(digest: &[u8]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests;
