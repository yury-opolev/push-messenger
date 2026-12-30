//! `FakeVersionedBucket`: a store in memory that keeps object versions and delete markers as
//! S3 does, with settings for the lock answers. Its settings can also answer as an Azure
//! container does. Tests use it to check what push-audit does with each
//! answer. It proves nothing about any provider's WORM storage.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    ObjectStoreExt, PutMode, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result,
};

use super::LegalHold;
use super::Rehydrate;
use super::bucket::{
    Change, Extension, LockConfiguration, LockSettings, ObjectVersion, Provider, Retention, Tier,
    VersionDelete, VersionedBucket,
};
use super::fake_upload::FakeUpload;
use super::{SinkError, TrailStore};

/// What the fake does with a request to change or delete a version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteAnswer {
    Refuse,
    Allow,
    Fail,
}

/// The bucket's versioning, as S3 names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Versioning {
    #[default]
    Enabled,
    /// Each write replaces the version `null`.
    Suspended,
    /// Each write replaces the object, and no version id is given.
    Off,
}

/// How the fake answers.
#[derive(Clone, Debug)]
pub struct Settings {
    pub provider: Provider,
    pub versioning: Versioning,
    pub lock: LockSettings,
    /// The retention of every version.
    pub retention: Option<Retention>,
    pub delete_version: DeleteAnswer,
    /// What the fake does with a plain delete: `Allow` adds a delete marker.
    pub delete_current: DeleteAnswer,
    /// What the fake does with a plain write: `Allow` adds a version.
    pub replace: DeleteAnswer,
    /// What the fake does with a request to extend a retention.
    pub extend: DeleteAnswer,
    /// Leaves delete markers out of the list of versions, as a broken bucket might.
    pub hide_markers: bool,
    /// The write time that the list of versions reports for every version.
    pub written: Option<DateTime<Utc>>,
    /// Answers a request to hold a version without holding it, as a store that ignores holds.
    pub ignore_holds: bool,
}

/// The versions of each name, oldest first, each with its id and whether it is a delete marker.
type Versions = BTreeMap<String, Vec<(String, bool)>>;

#[derive(Debug, Default)]
pub(super) struct State {
    versions: Mutex<Versions>,
    next: Mutex<u64>,
    versioning: Versioning,
    /// The retain-until date of each name and version whose retention was extended.
    extended: Mutex<BTreeMap<(String, String), DateTime<Utc>>>,
    /// The name and version of each held version.
    holds: Mutex<BTreeSet<(String, String)>>,
    /// The tier of each version that is not hot, and the requests to bring one back.
    tiers: Mutex<BTreeMap<(String, String), Tier>>,
    rehydrations: Mutex<Vec<(String, String)>>,
    /// How often the versions were listed.
    lists: Mutex<u64>,
    /// How often a hold was set or cleared.
    hold_changes: Mutex<u64>,
    /// The names whose holds are not cleared.
    refused: Mutex<BTreeSet<String>>,
    /// The names whose holds are not cleared because the server is busy.
    failing: Mutex<BTreeSet<String>>,
}

impl State {
    pub(super) fn versioning(&self) -> Versioning {
        self.versioning
    }

    /// Adds a version of `name`, or a delete marker, and returns its id.
    pub(super) fn add(&self, name: &str, delete_marker: bool) -> String {
        let mut next = self.next.lock().unwrap();
        *next += 1;
        let id = match self.versioning {
            Versioning::Enabled => next.to_string(),
            _ => "null".into(),
        };
        let mut versions = self.versions.lock().unwrap();
        let own = versions.entry(name.into()).or_default();
        if self.versioning != Versioning::Enabled {
            own.clear();
        }
        own.push((id.clone(), delete_marker));
        id
    }
}

#[derive(Debug)]
pub struct FakeVersionedBucket {
    inner: Arc<InMemory>,
    state: Arc<State>,
    settings: Settings,
}

impl FakeVersionedBucket {
    /// Refuses to clear the holds of `names` from now on, and of no others.
    pub fn refuse_to_clear(&self, names: &[&str]) {
        let names = names.iter().map(ToString::to_string).collect();
        *self.state.refused.lock().unwrap() = names;
    }

    /// Fails to clear the holds of `names` from now on, and of no others.
    pub fn fail_to_clear(&self, names: &[&str]) {
        let names = names.iter().map(ToString::to_string).collect();
        *self.state.failing.lock().unwrap() = names;
    }

    /// A store over a new fake bucket, and the bucket.
    pub fn store(settings: Settings) -> (TrailStore, Arc<FakeVersionedBucket>) {
        let fake = Arc::new(FakeVersionedBucket {
            inner: Arc::new(InMemory::new()),
            state: Arc::new(State {
                versioning: settings.versioning,
                ..State::default()
            }),
            settings,
        });
        let store = TrailStore::versioned(fake.clone(), fake.clone());
        let store = match fake.settings.provider {
            Provider::Azure => store
                .with_holder(fake.clone())
                .with_rehydrator(fake.clone()),
            Provider::S3 => store,
        };
        (store, fake)
    }

    /// The versions that are held now, as name and version.
    pub fn held_versions(&self) -> Vec<(String, String)> {
        self.state.holds.lock().unwrap().iter().cloned().collect()
    }

    /// Puts every version of `name` in `tier`, as a lifecycle rule would.
    pub fn set_tier(&self, name: &str, tier: Tier) {
        let versions = self.state.versions.lock().unwrap();
        let mut tiers = self.state.tiers.lock().unwrap();
        for (id, _) in versions.get(name).into_iter().flatten() {
            tiers.insert((name.to_string(), id.clone()), tier);
        }
    }

    /// The requests to bring a version back, as name and version, in order.
    pub fn rehydrations(&self) -> Vec<(String, String)> {
        self.state.rehydrations.lock().unwrap().clone()
    }

    /// How often the versions were listed.
    pub fn lists(&self) -> u64 {
        *self.state.lists.lock().unwrap()
    }

    /// How often a hold was set or cleared, on a version that was held or not.
    pub fn hold_changes(&self) -> u64 {
        *self.state.hold_changes.lock().unwrap()
    }

    fn tier_of(&self, name: &str, version: &str) -> Option<Tier> {
        let tiers = self.state.tiers.lock().unwrap();
        let known = tiers.get(&(name.to_string(), version.to_string())).copied();
        match self.settings.provider {
            Provider::Azure => known.or(Some(Tier::Hot)),
            Provider::S3 => None,
        }
    }

    fn live(&self, name: &str) -> Option<String> {
        let versions = self.state.versions.lock().unwrap();
        match versions.get(name)?.last()? {
            (id, false) => Some(id.clone()),
            (_, true) => None,
        }
    }

    fn has(&self, name: &str, version: &str) -> bool {
        let versions = self.state.versions.lock().unwrap();
        let own = versions.get(name).map(Vec::as_slice).unwrap_or_default();
        own.iter().any(|(id, marker)| id == version && !marker)
    }
}

impl Settings {
    /// An Azure container with version-level immutability and a locked default policy: it
    /// adds a version on a write and refuses a delete.
    pub fn azure() -> Settings {
        Settings {
            provider: Provider::Azure,
            lock: LockSettings::VersionLevel(Some(true)),
            delete_current: DeleteAnswer::Refuse,
            ..Settings::locked()
        }
    }

    /// The default settings with each version retained in the mode `Locked`.
    fn locked() -> Settings {
        let retention = Settings::default().retention.map(|kept| Retention {
            mode: "Locked".into(),
            ..kept
        });
        Settings {
            retention,
            ..Settings::default()
        }
    }
}

impl Default for Settings {
    /// A bucket with Object Lock in compliance mode for 365 days, which refuses deleting a
    /// version.
    fn default() -> Self {
        Settings {
            provider: Provider::S3,
            versioning: Versioning::Enabled,
            lock: LockSettings::ObjectLock(Some(LockConfiguration {
                enabled: true,
                mode: Some("COMPLIANCE".into()),
                days: Some(365),
                years: None,
            })),
            retention: Some(Retention {
                mode: "COMPLIANCE".into(),
                retain_until: "2027-12-21T06:00:00Z".parse().unwrap(),
            }),
            delete_version: DeleteAnswer::Refuse,
            delete_current: DeleteAnswer::Allow,
            replace: DeleteAnswer::Allow,
            extend: DeleteAnswer::Allow,
            hide_markers: false,
            written: Some("2026-12-21T05:00:00Z".parse().unwrap()),
            ignore_holds: false,
        }
    }
}

pub(super) fn stored(name: &str, version: &str) -> Path {
    Path::from(format!("{name}@{version}"))
}

fn failure(reason: &'static str) -> object_store::Error {
    object_store::Error::Generic {
        store: "FakeVersionedBucket",
        source: reason.into(),
    }
}

impl fmt::Display for FakeVersionedBucket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("FakeVersionedBucket")
    }
}

#[async_trait::async_trait]
impl ObjectStore for FakeVersionedBucket {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> Result<PutResult> {
        let name = location.to_string();
        let create = matches!(options.mode, PutMode::Create);
        if create && self.live(&name).is_some() {
            return Err(object_store::Error::AlreadyExists {
                path: name,
                source: "exists".into(),
            });
        }
        let id = self.state.add(&name, false);
        let mut result = self.inner.put(&stored(&name, &id), payload).await?;
        result.version = (self.settings.versioning != Versioning::Off).then_some(id);
        Ok(result)
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        _: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        let name = location.to_string();
        Ok(Box::new(FakeUpload::new(
            name,
            self.inner.clone(),
            self.state.clone(),
        )))
    }

    async fn get_opts(&self, location: &Path, mut options: GetOptions) -> Result<GetResult> {
        let name = location.to_string();
        let version = match options.version.take() {
            Some(version) if self.has(&name, &version) => Some(version),
            Some(_) => None,
            None => self.live(&name),
        };
        let Some(version) = version else {
            return Err(object_store::Error::NotFound {
                path: name,
                source: "no such version".into(),
            });
        };
        self.inner.get_opts(&stored(&name, &version), options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
        let state = self.state.clone();
        locations
            .map(move |path| {
                let path = path?;
                state.add(path.as_ref(), true);
                Ok(path)
            })
            .boxed()
    }

    fn list(&self, _: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        stream::once(async { Err(failure("list the versions instead")) }).boxed()
    }

    async fn list_with_delimiter(&self, _: Option<&Path>) -> Result<ListResult> {
        Err(failure("list the versions instead"))
    }

    async fn copy_opts(&self, _: &Path, _: &Path, _: CopyOptions) -> Result<()> {
        Err(failure("no copies"))
    }
}

#[async_trait::async_trait]
impl VersionedBucket for FakeVersionedBucket {
    async fn versions(&self, prefix: &str) -> Result<Vec<ObjectVersion>, SinkError> {
        *self.state.lists.lock().unwrap() += 1;
        let versions = self.state.versions.lock().unwrap();
        let own = versions.iter().filter(|(name, _)| name.starts_with(prefix));
        let all = own.flat_map(|(name, own)| {
            own.iter().map(|(id, delete_marker)| ObjectVersion {
                name: name.clone(),
                version: id.clone(),
                delete_marker: *delete_marker,
                written: self.settings.written,
                tier: self.tier_of(name, id),
                size: None,
            })
        });
        let hide = self.settings.hide_markers;
        Ok(all
            .filter(|version| !(hide && version.delete_marker))
            .collect())
    }

    fn provider(&self) -> Provider {
        self.settings.provider
    }

    async fn lock_settings(&self) -> Result<LockSettings, SinkError> {
        Ok(self.settings.lock.clone())
    }

    async fn delete_current(&self, name: &str) -> Result<Change, SinkError> {
        match self.settings.delete_current {
            DeleteAnswer::Refuse => Ok(Change::Refused),
            DeleteAnswer::Fail => Err(SinkError::Request("HTTP 503: SlowDown".into())),
            DeleteAnswer::Allow => {
                self.state.add(name, true);
                Ok(Change::Done(None))
            }
        }
    }

    async fn replace(&self, name: &str, bytes: Vec<u8>) -> Result<Change, SinkError> {
        match self.settings.replace {
            DeleteAnswer::Refuse => Ok(Change::Refused),
            DeleteAnswer::Fail => Err(SinkError::Request("connection reset".into())),
            DeleteAnswer::Allow => {
                let options = PutOptions::from(PutMode::Overwrite);
                let path = Path::from(name);
                let written = self.put_opts(&path, PutPayload::from(bytes), options).await;
                Ok(Change::Done(written?.version))
            }
        }
    }

    async fn retention(&self, name: &str, version: &str) -> Result<Option<Retention>, SinkError> {
        let extended = self.state.extended.lock().unwrap();
        let until = extended
            .get(&(name.to_string(), version.to_string()))
            .copied();
        let retention = self.settings.retention.clone();
        Ok(retention.map(|kept| Retention {
            retain_until: until.unwrap_or(kept.retain_until),
            ..kept
        }))
    }

    async fn extend_retention(
        &self,
        name: &str,
        version: &str,
        until: DateTime<Utc>,
    ) -> Result<Extension, SinkError> {
        match self.settings.extend {
            DeleteAnswer::Refuse => Ok(Extension::Refused),
            DeleteAnswer::Fail => Err(SinkError::Request("HTTP 503: SlowDown".into())),
            DeleteAnswer::Allow => {
                let mut extended = self.state.extended.lock().unwrap();
                extended.insert((name.into(), version.into()), until);
                Ok(Extension::Extended)
            }
        }
    }

    async fn delete_version(&self, name: &str, version: &str) -> Result<VersionDelete, SinkError> {
        match self.settings.delete_version {
            DeleteAnswer::Refuse => Ok(VersionDelete::Refused),
            DeleteAnswer::Fail => Err(SinkError::Request("HTTP 503: SlowDown".into())),
            DeleteAnswer::Allow => {
                let mut versions = self.state.versions.lock().unwrap();
                if let Some(own) = versions.get_mut(name) {
                    own.retain(|(id, _)| id != version);
                }
                Ok(VersionDelete::Deleted)
            }
        }
    }
}

#[async_trait::async_trait]
impl LegalHold for FakeVersionedBucket {
    async fn set_hold(&self, name: &str, version: &str, held: bool) -> Result<(), SinkError> {
        *self.state.hold_changes.lock().unwrap() += 1;
        if self.settings.ignore_holds {
            return Ok(());
        }
        if !held && self.state.failing.lock().unwrap().contains(name) {
            return Err(SinkError::Request("HTTP 503: ServerBusy".into()));
        }
        if !held && self.state.refused.lock().unwrap().contains(name) {
            return Err(SinkError::HoldRefused {
                name: name.into(),
                answer: "HTTP 403: AuthorizationPermissionMismatch".into(),
                right: self.settings.provider.hold_right(),
            });
        }
        let key = (name.to_string(), version.to_string());
        let mut holds = self.state.holds.lock().unwrap();
        match held {
            true => holds.insert(key),
            false => holds.remove(&key),
        };
        Ok(())
    }

    async fn held(&self, name: &str, version: &str) -> Result<bool, SinkError> {
        let key = (name.to_string(), version.to_string());
        Ok(self.state.holds.lock().unwrap().contains(&key))
    }

    async fn list(&self, prefix: &str) -> Result<Vec<(ObjectVersion, bool)>, SinkError> {
        let versions = self.versions(prefix).await?;
        let holds = self.state.holds.lock().unwrap();
        let held = |one: &ObjectVersion| holds.contains(&(one.name.clone(), one.version.clone()));
        Ok(versions
            .into_iter()
            .map(|one| {
                let is_held = held(&one);
                (one, is_held)
            })
            .collect())
    }
}

#[async_trait::async_trait]
impl Rehydrate for FakeVersionedBucket {
    async fn rehydrate(&self, name: &str, version: &str) -> Result<(), SinkError> {
        let key = (name.to_string(), version.to_string());
        self.state
            .tiers
            .lock()
            .unwrap()
            .insert(key.clone(), Tier::Rehydrating);
        self.state.rehydrations.lock().unwrap().push(key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use futures_util::TryStreamExt;
    use object_store::ObjectStoreExt;

    use super::*;

    #[tokio::test]
    async fn the_fake_refuses_what_it_does_not_model() {
        let (store, fake) = FakeVersionedBucket::store(Settings::default());
        store.create("a", b"one".to_vec()).await.unwrap();
        let path = Path::from("a");

        assert!(fake.list(None).try_collect::<Vec<_>>().await.is_err());
        assert!(fake.list_with_delimiter(None).await.is_err());
        assert!(fake.copy(&path, &Path::from("b")).await.is_err());
        assert!(store.read_version("a", "unknown").await.unwrap().is_none());
        assert_eq!(fake.to_string(), "FakeVersionedBucket");
    }
}
