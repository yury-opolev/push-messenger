use std::sync::{Arc, Mutex};

use object_store::memory::InMemory;
use push_audit::record::trail::AccessFilter;

use super::*;

fn exports() -> Exports {
    Exports {
        allowed_targets: vec!["/var/push-audit-exports".into()],
        expiry_days: 30,
        label: "Confidential".into(),
    }
}

fn admin() -> AdminActor {
    AdminActor {
        id: Uuid::from_u128(7),
        session: "operator-token".into(),
        client_ip: None,
    }
}

fn filter() -> AccessFilter {
    AccessFilter {
        conversation_id: None,
        actor: None,
        from_day: "2026-12-01".parse().unwrap(),
        to_day: "2026-12-02".parse().unwrap(),
    }
}

fn memory_package() -> (TrailStore, StorePackage) {
    let store = TrailStore::new(Arc::new(InMemory::new()));
    let package = StorePackage::new(store.clone(), Uuid::from_u128(1));
    (store, package)
}

#[test]
fn a_package_carries_its_label_and_expires_after_the_configured_days() {
    let created: DateTime<Utc> = "2026-12-20T09:00:00Z".parse().unwrap();
    let who = admin();
    let selected = filter();
    let describe = Describe {
        export_id: Uuid::from_u128(1),
        created_at: created,
        requested_by: &who,
        filter: &selected,
        records: 5,
    };

    let meta = PackageMeta::new(describe, &exports(), BTreeMap::new());

    assert_eq!(meta.label, "Confidential");
    assert_eq!(meta.created_at.to_string(), "2026-12-20T09:00:00.000000Z");
    assert_eq!(meta.expires_at.to_string(), "2027-01-19T09:00:00.000000Z");
    let json: serde_json::Value = serde_json::from_slice(&meta.encode().unwrap()).unwrap();
    assert_eq!(json["requested_by"]["kind"], "admin");
    assert_eq!(json["records"], 5);
}

#[tokio::test]
async fn files_are_listed_with_their_sha256() {
    let (store, package) = memory_package();
    let mut writer = PackageWriter::new(&package);

    writer.put("report.json", b"{}".to_vec()).await.unwrap();
    let records = writer.open_lines("records.jsonl").await.unwrap();
    writer.line(records, "one").await.unwrap();
    writer.line(records, "two").await.unwrap();
    writer.close_lines(records).await.unwrap();

    let files = writer.files();
    assert_eq!(files["report.json"], hex(&Sha256::digest(b"{}")));
    assert_eq!(files["records.jsonl"], hex(&Sha256::digest(b"one\ntwo\n")));
    let name = format!("{}/records.jsonl", Uuid::from_u128(1));
    let read = store.read(&name).await.unwrap().unwrap();
    assert_eq!(read.as_ref(), b"one\ntwo\n");
}

#[tokio::test]
async fn a_discarded_package_deletes_what_it_wrote_and_aborts_open_files() {
    let (store, package) = memory_package();
    let mut writer = PackageWriter::new(&package);
    writer.put("report.json", b"{}".to_vec()).await.unwrap();
    let open = writer.open_lines("records.jsonl").await.unwrap();
    writer.line(open, "partial").await.unwrap();

    writer.discard().await;

    let folder = Uuid::from_u128(1).to_string();
    assert!(store.list(&folder).await.unwrap().is_empty());
}

/// A target that refuses to delete one file, and records what it was asked to delete.
struct StubbornTarget {
    inner: StorePackage,
    deleted: Mutex<Vec<String>>,
}

#[async_trait]
impl PackageTarget for StubbornTarget {
    async fn create(&self, name: &str, bytes: Vec<u8>) -> Result<(), SinkError> {
        self.inner.create(name, bytes).await
    }

    async fn create_streamed(&self, name: &str) -> Result<StreamedObject, SinkError> {
        self.inner.create_streamed(name).await
    }

    async fn delete(&self, name: &str) -> Result<(), SinkError> {
        self.deleted.lock().unwrap().push(name.to_string());
        Err(SinkError::Open("a delete that fails".into()))
    }
}

#[tokio::test]
async fn a_file_that_cannot_be_deleted_does_not_stop_the_others_from_being_tried() {
    let (_, inner) = memory_package();
    let target = StubbornTarget {
        inner,
        deleted: Mutex::default(),
    };
    let mut writer = PackageWriter::new(&target);
    writer.put("a.json", b"a".to_vec()).await.unwrap();
    writer.put("b.json", b"b".to_vec()).await.unwrap();

    writer.discard().await;

    assert_eq!(*target.deleted.lock().unwrap(), ["a.json", "b.json"]);
}

#[tokio::test]
async fn a_local_directory_target_holds_the_files() {
    let directory = tempfile::tempdir().unwrap();
    let url = url::Url::from_directory_path(directory.path()).unwrap();
    let store = crate::sink::open(url.as_str(), &crate::sink::S3Options::default())
        .await
        .unwrap();
    let package = StorePackage::new(store, Uuid::from_u128(2));
    let mut writer = PackageWriter::new(&package);

    writer.put(PACKAGE_FILE, b"{}".to_vec()).await.unwrap();

    let path = directory
        .path()
        .join(Uuid::from_u128(2).to_string())
        .join(PACKAGE_FILE);
    assert_eq!(std::fs::read(path).unwrap(), b"{}");
}
