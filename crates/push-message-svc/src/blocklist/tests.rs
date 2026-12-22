use super::*;

const FIRST: &str = "aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11";
const SECOND: &str = "bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22";

fn digest(hex: &str) -> Vec<u8> {
    parse(hex).unwrap().to_vec()
}

fn write(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
}

#[test]
fn a_loaded_file_blocks_its_digests_and_ignores_comments() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("blocked");
    write(
        &path,
        &format!(
            "# known bad\n\n{FIRST}  # a worm\n{}\n",
            SECOND.to_uppercase()
        ),
    );
    let list = HashBlocklist::load(&path).unwrap();
    assert!(list.contains(&digest(FIRST)) && list.contains(&digest(SECOND)));
    assert!(!list.contains(&[0; 32]));
    assert!(!list.contains(&digest(FIRST)[..31]));
}

#[test]
fn a_reload_adds_and_removes_digests() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("blocked");
    write(&path, FIRST);
    let list = HashBlocklist::load(&path).unwrap();
    write(&path, SECOND);
    assert_eq!(list.reload().unwrap(), 1);
    assert!(!list.contains(&digest(FIRST)) && list.contains(&digest(SECOND)));
}

#[test]
fn a_bad_edit_or_a_missing_file_keeps_the_previous_list() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("blocked");
    write(&path, FIRST);
    let list = HashBlocklist::load(&path).unwrap();
    write(&path, &format!("{SECOND}\nnot a digest\n"));
    assert!(matches!(
        list.reload(),
        Err(BlocklistError::Digest { line: 2 })
    ));
    std::fs::remove_file(&path).unwrap();
    assert!(matches!(list.reload(), Err(BlocklistError::Read(_))));
    assert!(list.contains(&digest(FIRST)) && !list.contains(&digest(SECOND)));
    assert!(HashBlocklist::load(&path).is_err());
}

#[test]
fn a_sign_in_a_digest_is_not_hex() {
    let signed = format!("+f{}", "+f".repeat(31));
    assert_eq!(signed.len(), 64);
    assert_eq!(parse(&signed), None);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("blocked");
    write(&path, &format!("{FIRST}\n{signed}\n"));
    assert!(matches!(
        HashBlocklist::load(&path),
        Err(BlocklistError::Digest { line: 2 })
    ));
}

#[test]
fn only_exact_hex_digests_parse() {
    assert!(parse(FIRST).is_some());
    for bad in [
        &FIRST[1..],
        &format!("{FIRST}0"),
        &FIRST.replace('a', "g"),
        &"é".repeat(32),
    ] {
        assert_eq!(parse(bad), None, "{bad}");
    }
}

#[test]
fn an_empty_blocklist_blocks_nothing_and_has_nothing_to_reload() {
    let list = Arc::new(HashBlocklist::empty());
    assert!(!list.contains(&digest(FIRST)));
    assert_eq!(list.reload().unwrap(), 0);
    assert!(
        list.spawn(Duration::from_secs(1), CancellationToken::new())
            .is_none()
    );
}

#[tokio::test]
async fn the_watcher_follows_the_file_until_shutdown() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("blocked");
    write(&path, "");
    let list = Arc::new(HashBlocklist::load(&path).unwrap());
    let shutdown = CancellationToken::new();
    let task = list
        .spawn(Duration::from_millis(20), shutdown.clone())
        .unwrap();
    write(&path, FIRST);
    let mut waited = 0;
    while !list.contains(&digest(FIRST)) {
        assert!(waited < 500, "the blocklist was not reloaded");
        tokio::time::sleep(Duration::from_millis(20)).await;
        waited += 1;
    }
    write(&path, "bad line");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(list.contains(&digest(FIRST)));
    shutdown.cancel();
    task.await.unwrap();
}
