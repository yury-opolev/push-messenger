//! Reading an object as a stream, in whole or in part, so that a large object never sits in
//! memory as one buffer. A store that keeps versions reads the object's only version, as
//! [`TrailStore::read`] does, and pins it for the lock check.

use bytes::Bytes;
use futures_util::TryStreamExt;
use futures_util::stream::BoxStream;
use object_store::path::Path;
use object_store::{GetOptions, GetRange, ObjectStoreExt};

use super::{SinkError, TrailStore, bucket};

/// An object, or a part of it, being read.
pub struct ObjectRead {
    /// The size of the whole object, whatever part is read.
    pub total: u64,
    pub body: BoxStream<'static, Result<Bytes, SinkError>>,
}

impl TrailStore {
    /// The object `name` read as a stream: all of it, or the `range` of it. `None` when there is
    /// no such object.
    pub async fn open_range(
        &self,
        name: &str,
        range: Option<GetRange>,
    ) -> Result<Option<ObjectRead>, SinkError> {
        let Some(version) = self.sole_version(name).await? else {
            return Ok(None);
        };
        let options = GetOptions {
            range,
            version: version.clone(),
            ..GetOptions::default()
        };
        match self.objects.get_opts(&Path::from(name), options).await {
            Ok(found) => {
                if let Some(version) = &version {
                    self.pin(name, version);
                }
                let total = found.meta.size;
                let body = found.into_stream().map_err(SinkError::from);
                Ok(Some(ObjectRead {
                    total,
                    body: Box::pin(body),
                }))
            }
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Whether the object `name` exists. A store that keeps versions refuses an object that has
    /// another version or is hidden by a delete marker, as a read does.
    pub async fn exists(&self, name: &str) -> Result<bool, SinkError> {
        match &self.bucket {
            Some(_) => Ok(self.sole_version(name).await?.is_some()),
            None => match self.objects.head(&Path::from(name)).await {
                Ok(_) => Ok(true),
                Err(object_store::Error::NotFound { .. }) => Ok(false),
                Err(error) => Err(error.into()),
            },
        }
    }

    /// The only version of `name`: `Some(None)` for a store that keeps none, and `None` when
    /// there is no such object.
    async fn sole_version(&self, name: &str) -> Result<Option<Option<String>>, SinkError> {
        let Some(versioned) = &self.bucket else {
            return Ok(Some(None));
        };
        let versions = versioned.versions(name).await?;
        Ok(bucket::sole_version(&versions, name)?.map(Some))
    }
}

#[cfg(test)]
mod tests;
