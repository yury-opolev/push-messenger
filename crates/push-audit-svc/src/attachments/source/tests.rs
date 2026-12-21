use std::collections::BTreeMap;

use super::*;

fn lookup(values: BTreeMap<&'static str, String>) -> impl Fn(&str) -> Option<String> + Sync {
    move |name| values.get(name).cloned()
}

#[tokio::test]
async fn without_an_attachment_store_there_is_no_source() {
    let source = AttachmentSource::from_lookup(&lookup(BTreeMap::new())).await;

    assert!(matches!(source, Ok(None)));
}

#[tokio::test]
async fn a_store_and_a_local_key_open_a_source_that_misses_unknown_objects() {
    let directory = tempfile::tempdir().unwrap();
    let key = directory.path().join("attachment-key");
    std::fs::write(&key, [4u8; 32]).unwrap();
    let store = url::Url::from_directory_path(directory.path().join("blobs")).unwrap();
    std::fs::create_dir(directory.path().join("blobs")).unwrap();
    let values = BTreeMap::from([
        (STORE_URL, store.to_string()),
        (PROVIDER, "local".to_string()),
        (KEY_FILE, key.to_str().unwrap().to_string()),
    ]);

    let source = AttachmentSource::from_lookup(&lookup(values))
        .await
        .unwrap();

    let source = source.expect("a source");
    assert_eq!(source.read(Uuid::from_u128(9)).await.unwrap(), None);
}

#[tokio::test]
async fn a_store_without_its_key_settings_is_refused_by_name() {
    let directory = tempfile::tempdir().unwrap();
    let store = url::Url::from_directory_path(directory.path()).unwrap();
    let no_provider = BTreeMap::from([(STORE_URL, store.to_string())]);
    let no_file = BTreeMap::from([
        (STORE_URL, store.to_string()),
        (PROVIDER, "local".to_string()),
    ]);

    for values in [no_provider, no_file] {
        let refused = AttachmentSource::from_lookup(&lookup(values)).await;
        let Err(CopyError::Invalid(message)) = refused else {
            panic!("a source opened without its key");
        };
        assert!(message.starts_with("PUSH_ATTACHMENT_KEY_"), "{message}");
    }
}

#[tokio::test]
async fn the_attachment_key_never_wraps() {
    let wrapper = UnwrapOnly(Arc::new(LocalKeyWrapper::from_keys([1; 32], None)));

    let wrapped = wrapper.wrap(&Dek::default()).await;

    assert!(wrapped.is_err());
}
