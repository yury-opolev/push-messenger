//! The legal hold of an archive object, which only Azure offers here: a hold on one blob
//! version keeps it until the hold is cleared, whatever its retention says.
//!
//! The data plane sets it with `Set Blob Legal Hold` and shows it in the headers of Get Blob
//! Properties. Azure checks the data action
//! `Microsoft.Storage/storageAccounts/blobServices/containers/blobs/immutableStorage/runAsSuperUser/action`
//! for it, although its REST page names another right. The built-in role Storage Blob Data Owner
//! holds the action, and Storage Blob Data Contributor does not. Reading a hold needs no more than
//! reading the blob.

use reqwest::{Method, StatusCode};

use super::SinkError;
use super::azure_container::{AzureContainer, Request, code, unexpected};
use super::bucket::{ObjectVersion, Provider};
use super::rest;

/// The header that sets, clears and shows a legal hold.
const HEADER: &str = "x-ms-legal-hold";

/// A store that can hold one version of an object.
#[async_trait::async_trait]
pub trait LegalHold: std::fmt::Debug + Send + Sync {
    /// Sets or clears the hold on one version of the object `name`. Without the right to do so,
    /// this is [`SinkError::HoldRefused`].
    async fn set_hold(&self, name: &str, version: &str, held: bool) -> Result<(), SinkError>;

    /// Whether the version is held, as the store shows it.
    async fn held(&self, name: &str, version: &str) -> Result<bool, SinkError>;

    /// The versions of the objects under `prefix`, each with whether it is held.
    async fn list(&self, prefix: &str) -> Result<Vec<(ObjectVersion, bool)>, SinkError>;
}

/// Writes down the holds that push-audit sets on new objects, so that it can clear them later.
#[async_trait::async_trait]
pub trait HoldLog: std::fmt::Debug + Send + Sync {
    /// The hold on this version was just set. A failure is logged: the hold then counts as one
    /// that push-audit did not set, and stays.
    async fn held(&self, name: &str, version: &str);
}

#[async_trait::async_trait]
impl LegalHold for AzureContainer {
    async fn set_hold(&self, name: &str, version: &str, held: bool) -> Result<(), SinkError> {
        let query = [("comp", "legalhold"), ("versionid", version)];
        let headers = [(HEADER, held.to_string())];
        let request = Request {
            query: &query,
            headers: &headers,
            ..Request::new(Method::PUT, Some(name))
        };
        let answer = self.send(request).await?;
        match answer.status {
            StatusCode::OK => Ok(()),
            // A version that is gone has no hold.
            StatusCode::NOT_FOUND if !held => Ok(()),
            StatusCode::FORBIDDEN => Err(SinkError::HoldRefused {
                name: name.into(),
                answer: rest::named(&answer, code(&answer)),
                right: Provider::Azure.hold_right(),
            }),
            _ => Err(unexpected(&answer)),
        }
    }

    async fn held(&self, name: &str, version: &str) -> Result<bool, SinkError> {
        let query = [("versionid", version)];
        let request = Request {
            query: &query,
            ..Request::new(Method::HEAD, Some(name))
        };
        let answer = self.send(request).await?;
        if answer.status == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        if answer.status != StatusCode::OK {
            return Err(unexpected(&answer));
        }
        Ok(answer
            .header(HEADER)
            .is_some_and(|value| value.eq_ignore_ascii_case("true")))
    }

    async fn list(&self, prefix: &str) -> Result<Vec<(ObjectVersion, bool)>, SinkError> {
        self.versions_with_holds(prefix).await
    }
}

#[cfg(test)]
mod tests;
