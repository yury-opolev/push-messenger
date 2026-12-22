use std::{collections::HashMap, ops::Range, sync::Arc};

use async_trait::async_trait;
use bytes::BytesMut;
use chrono::{DateTime, Utc};
use futures_util::{StreamExt, stream, stream::BoxStream};
use object_store::aws::{AmazonS3, AwsCredentialProvider};
use object_store::azure::{AzureCredentialProvider, MicrosoftAzure};
use object_store::{
    Attribute, Attributes, GetOptions, GetRange, MultipartUpload, ObjectMeta, ObjectStore,
    ObjectStoreExt, PutMode, PutMultipartOptions, PutOptions,
    list::{PaginatedListOptions, PaginatedListStore},
    local::LocalFileSystem,
    memory::InMemory,
    path::Path,
};
use push_domain::{
    AttachmentId, BlobPage, BlobRead, BlobStore, ByteStream, DomainError, DomainResult,
};
use tokio::sync::Mutex;

pub const BLOB_PREFIX: &str = "attachments/v1";
pub const STAGING_PREFIX: &str = "attachment-staging/v1";
pub const PAGE_SIZE: usize = 256;
const PART_SIZE: usize = 5 * 1024 * 1024;

/// All providers use the same staged, bounded multipart implementation.
/// The backend must support atomic create-only copy; there is no overwrite fallback.
#[derive(Clone)]
pub struct ObjectBlobStore {
    backend: Arc<dyn ObjectStore>,
    attributes: bool,
    pager: Option<Arc<dyn PaginatedListStore>>,
    scope: String,
    scans: Arc<Mutex<HashMap<&'static str, Scan>>>,
    staging_cursor: Arc<Mutex<Option<String>>>,
    credentials: Option<CloudCredentials>,
}

/// The credentials of a cloud store, kept for the requests that `object_store` cannot send.
#[derive(Clone)]
enum CloudCredentials {
    S3(AwsCredentialProvider),
    Azure(AzureCredentialProvider),
}

struct Scan {
    token: String,
    objects: BoxStream<'static, object_store::Result<ObjectMeta>>,
}

impl std::fmt::Debug for ObjectBlobStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ObjectBlobStore([redacted])")
    }
}

impl Default for ObjectBlobStore {
    fn default() -> Self {
        Self::new(Arc::new(InMemory::new()))
    }
}

impl ObjectBlobStore {
    pub fn new(backend: Arc<dyn ObjectStore>) -> Self {
        Self {
            backend,
            attributes: true,
            pager: None,
            scope: String::new(),
            scans: Arc::default(),
            staging_cursor: Arc::default(),
            credentials: None,
        }
    }

    pub(crate) fn cloud<T: ObjectStore + PaginatedListStore>(backend: T) -> Self {
        let backend = Arc::new(backend);
        let mut store = Self::new(backend.clone());
        store.pager = Some(backend);
        store
    }

    /// An S3 store that keeps its credentials, for the requests that `object_store` cannot
    /// send, such as reading a bucket's Object Lock settings.
    pub(crate) fn s3(backend: AmazonS3) -> Self {
        let credentials = CloudCredentials::S3(Arc::clone(backend.credentials()));
        Self::cloud(backend).with_credentials(credentials)
    }

    /// An Azure store that keeps its credentials, such as for reading a blob's immutability
    /// policy.
    pub(crate) fn azure(backend: MicrosoftAzure) -> Self {
        let credentials = CloudCredentials::Azure(Arc::clone(backend.credentials()));
        Self::cloud(backend).with_credentials(credentials)
    }

    fn with_credentials(mut self, credentials: CloudCredentials) -> Self {
        self.credentials = Some(credentials);
        self
    }

    /// The credentials of an S3 store. `None` for any other store.
    pub fn s3_credentials(&self) -> Option<AwsCredentialProvider> {
        match &self.credentials {
            Some(CloudCredentials::S3(credentials)) => Some(credentials.clone()),
            _ => None,
        }
    }

    /// The credentials of an Azure store. `None` for any other store.
    pub fn azure_credentials(&self) -> Option<AzureCredentialProvider> {
        match &self.credentials {
            Some(CloudCredentials::Azure(credentials)) => Some(credentials.clone()),
            _ => None,
        }
    }

    pub(crate) fn prefixed(mut self, prefix: Path) -> Self {
        if !prefix.as_ref().is_empty() {
            self.scope = prefix.to_string();
            self.backend = Arc::new(object_store::prefix::PrefixStore::new(self.backend, prefix));
        }
        self
    }

    /// The directory must exist and be private to this service.
    pub fn local(root: impl AsRef<std::path::Path>) -> DomainResult<Self> {
        LocalFileSystem::new_with_prefix(root)
            .map(|store| {
                let mut store = Self::new(Arc::new(store));
                store.attributes = false;
                store
            })
            .map_err(|_| error("configuration"))
    }

    /// The objects under this store's prefix, for a service that names its own objects.
    pub fn object_store(&self) -> Arc<dyn ObjectStore> {
        Arc::clone(&self.backend)
    }

    /// Clean completed staging objects left by crashes or failed cleanup.
    /// Only call with a grace period longer than the longest upload.
    /// Incomplete multipart uploads require provider lifecycle rules.
    pub async fn cleanup_staging(&self, before: DateTime<Utc>, max: usize) -> DomainResult<usize> {
        if max == 0 || max > PAGE_SIZE {
            return Err(error("invalid cleanup limit"));
        }
        let mut cursor = self.staging_cursor.lock().await;
        let (objects, next) = self
            .page_objects(STAGING_PREFIX, cursor.clone(), max)
            .await?;
        let mut deleted = 0;
        for meta in objects {
            let owned = meta
                .location
                .as_ref()
                .strip_prefix(&format!("{STAGING_PREFIX}/"))
                .is_some_and(|name| name.parse::<uuid::Uuid>().is_ok());
            if owned && meta.last_modified < before {
                self.backend
                    .delete(&meta.location)
                    .await
                    .map_err(|_| error("delete"))?;
                deleted += 1;
            }
        }
        *cursor = next;
        Ok(deleted)
    }

    async fn page_objects(
        &self,
        prefix: &'static str,
        page: Option<String>,
        limit: usize,
    ) -> DomainResult<(Vec<ObjectMeta>, Option<String>)> {
        if let Some(pager) = &self.pager {
            let token = page
                .map(|page| {
                    page.strip_prefix("cloud:")
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned)
                        .ok_or_else(|| error("invalid cursor"))
                })
                .transpose()?;
            let prefix = if self.scope.is_empty() {
                format!("{prefix}/")
            } else {
                format!("{}/{prefix}/", self.scope)
            };
            let mut result = pager
                .list_paginated(
                    Some(&prefix),
                    PaginatedListOptions {
                        max_keys: Some(limit),
                        page_token: token,
                        ..Default::default()
                    },
                )
                .await
                .map_err(|_| error("list"))?;
            if result.result.objects.len() > limit {
                return Err(error("listing page limit"));
            }
            if !self.scope.is_empty() {
                let scope = format!("{}/", self.scope);
                for meta in &mut result.result.objects {
                    meta.location = Path::from(
                        meta.location
                            .as_ref()
                            .strip_prefix(&scope)
                            .ok_or_else(|| error("listing scope"))?,
                    );
                }
            }
            return Ok((
                result.result.objects,
                result.page_token.map(|token| format!("cloud:{token}")),
            ));
        }
        if let Some(page) = &page {
            page.strip_prefix("stream:")
                .and_then(|token| uuid::Uuid::parse_str(token).ok())
                .ok_or_else(|| error("invalid cursor"))?;
        }
        // Local listings are unordered. Retain at most one iterator per owned
        // namespace; a lost session restarts a safe, potentially duplicate sweep.
        let mut scans = self.scans.lock().await;
        if page.is_none()
            || scans
                .get(prefix)
                .is_none_or(|scan| Some(&scan.token) != page.as_ref())
        {
            scans.insert(
                prefix,
                Scan {
                    token: String::new(),
                    objects: self.backend.list(Some(&Path::from(prefix))),
                },
            );
        }
        let scan = scans.get_mut(prefix).expect("scan initialized");
        let mut objects = Vec::with_capacity(limit);
        for _ in 0..limit {
            match scan.objects.next().await {
                Some(Ok(meta)) => objects.push(meta),
                Some(Err(_)) => return Err(error("list")),
                None => {
                    scans.remove(prefix);
                    return Ok((objects, None));
                }
            }
        }
        scan.token = format!("stream:{}", uuid::Uuid::new_v4());
        Ok((objects, Some(scan.token.clone())))
    }
}

fn path(id: AttachmentId) -> Path {
    Path::from(format!("{BLOB_PREFIX}/{id}"))
}

fn error(class: &'static str) -> DomainError {
    DomainError::Store(format!("blob {class}"))
}

fn provider_error(err: object_store::Error, class: &'static str) -> DomainError {
    match err {
        object_store::Error::AlreadyExists { .. } | object_store::Error::Precondition { .. } => {
            DomainError::Conflict
        }
        _ => error(class),
    }
}

// Multipart abort needs async I/O even when the caller drops the put future.
// Runtime shutdown/crash still requires the documented provider lifecycle rules.
struct Staging {
    backend: Arc<dyn ObjectStore>,
    path: Path,
    upload: Option<Box<dyn MultipartUpload>>,
}

impl Staging {
    async fn cleanup(&mut self) {
        if let Some(upload) = self.upload.as_mut() {
            let _ = upload.abort().await;
        }
        self.upload = None;
        let _ = self.backend.delete(&self.path).await;
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let backend = self.backend.clone();
        let path = self.path.clone();
        let upload = self.upload.take();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Some(mut upload) = upload {
                    let _ = upload.abort().await;
                }
                let _ = backend.delete(&path).await;
            });
        }
    }
}

#[async_trait]
impl BlobStore for ObjectBlobStore {
    async fn cleanup_staging(&self, before: DateTime<Utc>, max: u32) -> DomainResult<u64> {
        ObjectBlobStore::cleanup_staging(self, before, max as usize)
            .await
            .map(|count| count as u64)
    }

    async fn put(
        &self,
        id: AttachmentId,
        mut body: ByteStream,
        max_bytes: u64,
    ) -> DomainResult<u64> {
        let destination = path(id);
        match self.backend.head(&destination).await {
            Ok(_) => return Err(DomainError::Conflict),
            Err(object_store::Error::NotFound { .. }) => {}
            Err(_) => return Err(error("head")),
        }
        let staging_path = Path::from(format!("{STAGING_PREFIX}/{}", uuid::Uuid::new_v4()));
        let mut attributes = Attributes::new();
        if self.attributes {
            attributes.insert(Attribute::ContentType, "application/octet-stream".into());
        }
        let mut staging = Staging {
            backend: self.backend.clone(),
            path: staging_path,
            upload: None,
        };
        staging.upload = Some(
            self.backend
                .put_multipart_opts(
                    &staging.path,
                    PutMultipartOptions {
                        attributes,
                        ..Default::default()
                    },
                )
                .await
                .map_err(|_| error("begin upload"))?,
        );
        let result = async {
            let upload = staging.upload.as_mut().expect("upload initialized");
            let mut size = 0_u64;
            let mut part = BytesMut::with_capacity(PART_SIZE);
            while let Some(chunk) = body.next().await {
                let mut chunk = chunk.map_err(|_| error("input stream"))?;
                size = size
                    .checked_add(chunk.len() as u64)
                    .ok_or_else(|| error("size limit"))?;
                if size > max_bytes {
                    return Err(error("size limit"));
                }
                while !chunk.is_empty() {
                    let count = (PART_SIZE - part.len()).min(chunk.len());
                    part.extend_from_slice(&chunk.split_to(count));
                    if part.len() == PART_SIZE {
                        upload
                            .put_part(part.split().freeze().into())
                            .await
                            .map_err(|_| error("upload part"))?;
                    }
                }
            }
            // Empty uploads also need a part for S3.
            if !part.is_empty() || size == 0 {
                upload
                    .put_part(part.freeze().into())
                    .await
                    .map_err(|_| error("upload part"))?;
            }
            upload
                .complete()
                .await
                .map_err(|_| error("complete upload"))?;
            staging.upload = None;
            if size == 0 {
                // S3 UploadPartCopy cannot copy an empty source.
                let mut attributes = Attributes::new();
                if self.attributes {
                    attributes.insert(Attribute::ContentType, "application/octet-stream".into());
                }
                self.backend
                    .put_opts(
                        &destination,
                        bytes::Bytes::new().into(),
                        PutOptions {
                            mode: PutMode::Create,
                            attributes,
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(|err| provider_error(err, "publish"))?;
            } else {
                self.backend
                    .copy_if_not_exists(&staging.path, &destination)
                    .await
                    .map_err(|err| provider_error(err, "publish"))?;
            }
            Ok(size)
        }
        .await;
        staging.cleanup().await;
        result
    }

    async fn get(
        &self,
        id: AttachmentId,
        range: Option<Range<u64>>,
    ) -> DomainResult<Option<BlobRead>> {
        if range.as_ref().is_some_and(|range| range.start > range.end) {
            return Err(error("invalid range"));
        }
        // Backends disagree on zero-length ranges. Handle these consistently.
        if let Some(range) = &range
            && range.is_empty()
        {
            return match self.backend.head(&path(id)).await {
                Ok(meta) if range.end <= meta.size => Ok(Some(BlobRead {
                    body: Box::pin(stream::empty()),
                    size: 0,
                    total_size: meta.size,
                })),
                Ok(_) => Err(error("invalid range")),
                Err(object_store::Error::NotFound { .. }) => Ok(None),
                Err(_) => Err(error("read")),
            };
        }
        let options = GetOptions {
            range: range.clone().map(GetRange::Bounded),
            ..Default::default()
        };
        let result = match self.backend.get_opts(&path(id), options).await {
            Ok(result) => result,
            Err(object_store::Error::NotFound { .. }) => return Ok(None),
            Err(_) => return Err(error("read")),
        };
        if range.is_some_and(|range| range != result.range) {
            return Err(error("invalid range"));
        }
        let total_size = result.meta.size;
        let size = result.range.end - result.range.start;
        Ok(Some(BlobRead {
            body: Box::pin(
                result
                    .into_stream()
                    .map(|chunk| chunk.map_err(|_| error("read stream"))),
            ),
            size,
            total_size,
        }))
    }

    async fn delete(&self, id: AttachmentId) -> DomainResult<()> {
        match self.backend.delete(&path(id)).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(_) => Err(error("delete")),
        }
    }

    async fn list(&self, before: DateTime<Utc>, page: Option<String>) -> DomainResult<BlobPage> {
        let (objects, next) = self.page_objects(BLOB_PREFIX, page, PAGE_SIZE).await?;
        let mut ids = Vec::new();
        for meta in objects {
            if meta.last_modified >= before {
                continue;
            }
            let Some(name) = meta
                .location
                .as_ref()
                .strip_prefix(&format!("{BLOB_PREFIX}/"))
            else {
                continue;
            };
            let Ok(id) = name.parse::<AttachmentId>() else {
                continue;
            };
            ids.push(id);
        }
        Ok(BlobPage { ids, next })
    }
}
