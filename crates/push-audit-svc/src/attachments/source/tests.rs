use std::collections::BTreeMap;
use std::sync::Mutex;

use super::*;

type Values = Arc<Mutex<BTreeMap<String, String>>>;

/// The live environment of a test: values that can change after the settings were made, and the
/// names that were asked for.
fn live(values: &[(&str, String)]) -> (Values, Arc<Mutex<Vec<String>>>, Live) {
    let map: Values = Arc::new(Mutex::new(
        values
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
    ));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (reader, log) = (map.clone(), asked.clone());
    let lookup: Live = Arc::new(move |name| {
        log.lock().unwrap().push(name.to_string());
        reader.lock().unwrap().get(name).cloned()
    });
    (map, asked, lookup)
}

fn settings(values: &[(&str, String)]) -> (SourceSettings, Values, Arc<Mutex<Vec<String>>>) {
    let (map, asked, lookup) = live(values);
    let start = {
        let map = map.clone();
        move |name: &str| map.lock().unwrap().get(name).cloned()
    };
    (
        SourceSettings::with_live(&start, lookup).expect("a store"),
        map,
        asked,
    )
}

#[test]
fn without_an_attachment_store_there_is_no_source() {
    let (_, _, lookup) = live(&[]);

    assert!(SourceSettings::with_live(&|_: &str| None, lookup).is_none());
}

#[tokio::test]
async fn a_store_and_a_local_key_open_a_source_that_misses_unknown_objects() {
    let directory = tempfile::tempdir().unwrap();
    let key = directory.path().join("attachment-key");
    std::fs::write(&key, [4u8; 32]).unwrap();
    let store = url::Url::from_directory_path(directory.path().join("blobs")).unwrap();
    std::fs::create_dir(directory.path().join("blobs")).unwrap();
    let (settings, _, _) = settings(&[
        (STORE_URL, store.to_string()),
        (PROVIDER, "local".to_string()),
        (KEY_FILE, key.to_str().unwrap().to_string()),
    ]);

    let source = settings.open().await.unwrap();

    assert!(source.open(Uuid::from_u128(9)).await.unwrap().is_none());
}

#[tokio::test]
async fn a_store_without_its_key_settings_is_refused_by_name() {
    let directory = tempfile::tempdir().unwrap();
    let store = url::Url::from_directory_path(directory.path())
        .unwrap()
        .to_string();
    let no_file = [(STORE_URL, store.clone()), (PROVIDER, "local".to_string())];

    for values in [vec![(STORE_URL, store)], no_file.to_vec()] {
        let (settings, _, _) = settings(&values);
        let Err(CopyError::Invalid(message)) = settings.open().await else {
            panic!("a source opened without its key");
        };
        assert!(message.starts_with("PUSH_ATTACHMENT_KEY_"), "{message}");
    }
}

#[tokio::test]
async fn identity_settings_that_appear_after_the_start_reach_the_clients_when_it_opens() {
    let directory = tempfile::tempdir().unwrap();
    let store = url::Url::from_directory_path(directory.path()).unwrap();
    let (settings, map, asked) = settings(&[(STORE_URL, store.to_string())]);
    for name in ["AZURE_AUTHORITY_HOST", "IDENTITY_ENDPOINT", "AWS_PROFILE"] {
        map.lock()
            .unwrap()
            .insert(name.into(), "from-the-live-environment".into());
    }

    let opened = settings.open().await;

    assert!(
        opened.is_err(),
        "the key settings are missing, which ends the open"
    );
    let asked = asked.lock().unwrap();
    for name in ["AZURE_AUTHORITY_HOST", "IDENTITY_ENDPOINT", "AWS_PROFILE"] {
        assert!(
            asked.iter().any(|asked| asked == name),
            "{name} was never read"
        );
    }
    assert!(asked.iter().any(|name| name == PROVIDER));
}
#[tokio::test]
async fn the_attachment_key_never_wraps() {
    let wrapper = UnwrapOnly(Arc::new(LocalKeyWrapper::from_keys([1; 32], None)));

    let wrapped = wrapper.wrap(&Dek::default()).await;

    assert!(wrapped.is_err());
}
