//! Bringing archived objects of a day back for an export. An object in the archive tier cannot
//! be read. The export asks every such object of the day back, once, and reports the day as a
//! gap, `rehydrating`, until they are online. Asking back takes hours.

use push_audit::Manifest;

use crate::archive::ArchiveError;
use crate::sink::{Availability, TrailStore};

/// Asks back every archived object of the manifest's day, and fails with
/// [`ArchiveError::Rehydrating`] while any is offline. An object that was asked back already
/// is not asked again.
pub async fn ensure_online(locked: &TrailStore, manifest: &Manifest) -> Result<(), ArchiveError> {
    let mut offline = None;
    for object in &manifest.objects {
        if locked.availability(&object.name).await? != Availability::Readable {
            offline.get_or_insert_with(|| object.name.clone());
        }
    }
    match offline {
        Some(name) => Err(ArchiveError::Rehydrating(name)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use push_audit::record::RecordVersion;
    use push_audit::{Hash, ManifestObject};

    use super::*;
    use crate::sink::bucket::Tier;
    use crate::sink::fake_bucket::{FakeVersionedBucket, Settings};

    fn manifest(names: &[&str]) -> Manifest {
        Manifest {
            v: RecordVersion,
            day: "2026-12-01".parse().unwrap(),
            shard: 0,
            previous: Hash::ZERO,
            objects: names
                .iter()
                .map(|name| ManifestObject::describe(name, "{}\n"))
                .collect(),
            records: names.len() as u64,
            first_hash: None,
            last_hash: None,
        }
    }

    #[tokio::test]
    async fn every_archived_object_is_asked_back_once_and_the_day_waits() {
        let (store, fake) = FakeVersionedBucket::store(Settings::azure());
        for name in ["days/0/a", "days/0/b", "days/0/c"] {
            store.create(name, b"x".to_vec()).await.unwrap();
        }
        fake.set_tier("days/0/a", Tier::Archive);
        fake.set_tier("days/0/b", Tier::Archive);
        let day = manifest(&["days/0/a", "days/0/b", "days/0/c"]);

        let first = ensure_online(&store, &day).await.unwrap_err();
        let second = ensure_online(&store, &day).await.unwrap_err();

        assert!(matches!(&first, ArchiveError::Rehydrating(name) if name == "days/0/a"));
        assert!(matches!(second, ArchiveError::Rehydrating(_)));
        assert_eq!(
            fake.rehydrations().len(),
            2,
            "one request for each archived object"
        );
    }

    #[tokio::test]
    async fn an_archived_manifest_is_asked_back_and_the_day_waits() {
        use crate::archive::Stores;
        use crate::archive::finalize::{manifest_name, recorded_manifest};
        use crate::archive::ledger::FinalizedDay;
        use crate::archive::objects::write_manifest;

        let (locked, fake) = FakeVersionedBucket::store(Settings::azure());
        let stores = Stores {
            locked: locked.clone(),
            staging: locked.clone(),
            keys: std::sync::Arc::new(push_blob::keys::LocalKeyWrapper::from_keys([1; 32], None)),
        };
        let day = manifest(&[]);
        let segment = push_audit::Segment {
            day: day.day,
            shard: 0,
        };
        let name = manifest_name(segment, 1);
        write_manifest(&locked, &name, &day).await.unwrap();
        let recorded = FinalizedDay {
            shard: 0,
            day: day.day,
            manifest: day.hash(),
            generation: 1,
            parts: Vec::new(),
        };
        fake.set_tier(&name, Tier::Archive);

        let waiting = recorded_manifest(&stores, &recorded).await;

        assert!(
            matches!(waiting, Err(ArchiveError::Rehydrating(_))),
            "{waiting:?}"
        );
        assert_eq!(fake.rehydrations().len(), 1);
    }

    #[tokio::test]
    async fn a_day_whose_objects_are_online_reads() {
        let (store, fake) = FakeVersionedBucket::store(Settings::azure());
        store.create("days/0/a", b"x".to_vec()).await.unwrap();
        fake.set_tier("days/0/a", Tier::Cool);

        let online = ensure_online(&store, &manifest(&["days/0/a"])).await;

        assert!(online.is_ok());
        assert!(fake.rehydrations().is_empty());
    }
}
