//! The access tiers of archive objects, which only Azure offers here. No code moves an object
//! to a tier: a lifecycle rule of the storage account does ([`crate::lifecycle`]). Push-audit
//! only reads the tier of a version, and asks an archived version back when an export needs it.
//!
//! The data plane sets the tier with `Set Blob Tier` on the version. The call needs the Azure
//! RBAC action `Microsoft.Storage/storageAccounts/blobServices/containers/blobs/write`, which
//! the built-in role Storage Blob Data Contributor holds, on the archive container.

use reqwest::{Method, StatusCode};

use super::SinkError;
use super::TrailStore;
use super::azure_container::{AzureContainer, Request, unexpected};
use super::bucket::{ObjectVersion, Tier, sole};

/// The tier an archived version is asked back to. Cold is the cheapest tier that can be read.
const BACK_TO: &str = "Cold";

/// How fast the copy runs. Standard takes up to 15 hours; High is dearer and not needed.
const PRIORITY: &str = "Standard";

/// A store that can bring an archived version back to an online tier.
#[async_trait::async_trait]
pub trait Rehydrate: std::fmt::Debug + Send + Sync {
    /// Asks for the version of the object `name` to be copied to an online tier.
    async fn rehydrate(&self, name: &str, version: &str) -> Result<(), SinkError>;
}

#[async_trait::async_trait]
impl Rehydrate for AzureContainer {
    async fn rehydrate(&self, name: &str, version: &str) -> Result<(), SinkError> {
        let query = [("comp", "tier"), ("versionid", version)];
        let headers = [
            ("x-ms-access-tier", BACK_TO.to_string()),
            ("x-ms-rehydrate-priority", PRIORITY.to_string()),
        ];
        let request = Request {
            query: &query,
            headers: &headers,
            ..Request::new(Method::PUT, Some(name))
        };
        let answer = self.send(request).await?;
        match answer.status {
            StatusCode::OK | StatusCode::ACCEPTED => Ok(()),
            _ => Err(unexpected(&answer)),
        }
    }
}

/// Whether an object can be read now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    Readable,
    /// The object is archived and was asked back by this call.
    Requested,
    /// The object was asked back before and is not online yet.
    Pending,
}

impl TrailStore {
    /// Whether the object `name` can be read. An archived object is asked back, once: the
    /// next call finds it pending. A store without tiers always reads.
    pub async fn availability(&self, name: &str) -> Result<Availability, SinkError> {
        let (Some(bucket), Some(rehydrator)) = (&self.bucket, &self.rehydrator) else {
            return Ok(Availability::Readable);
        };
        let versions = bucket.versions(name).await?;
        let Some(only) = sole(&versions, name)? else {
            return Ok(Availability::Readable);
        };
        match only.tier {
            Some(Tier::Rehydrating) => Ok(Availability::Pending),
            Some(Tier::Archive) => {
                rehydrator.rehydrate(name, &only.version).await?;
                Ok(Availability::Requested)
            }
            _ => Ok(Availability::Readable),
        }
    }

    /// The versions under `prefix` with their tiers and sizes. A store that keeps no versions
    /// lists none.
    pub async fn tiered(&self, prefix: &str) -> Result<Vec<ObjectVersion>, SinkError> {
        let Some(bucket) = &self.bucket else {
            return Ok(Vec::new());
        };
        let folder = format!("{}/", prefix.trim_end_matches('/'));
        let versions = bucket.versions(&folder).await?;
        Ok(versions
            .into_iter()
            .filter(|version| !version.delete_marker)
            .collect())
    }
}

#[cfg(test)]
mod tests;
