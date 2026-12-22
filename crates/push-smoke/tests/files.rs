//! The smoke test's files scenario against a whole stack in this process (Docker must be
//! running): with files it passes, and without them it fails, saying why.

mod common;

use std::time::Duration;

use common::Stack;

/// A fresh directory for the SDK apps' databases and the file they send.
fn data_dir() -> std::path::PathBuf {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("push-smoke-files-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn the_files_scenario_passes_where_files_are_on() {
    let (datastores, _containers) = common::attachments_datastores().await;
    let stack = Stack::start(datastores).await;
    let dir = data_dir();
    let mut target = stack.smoke_target(dir.to_string_lossy().into_owned());
    target.attachments = true;
    target.files = true;
    tokio::time::timeout(Duration::from_secs(240), push_smoke::files(&target))
        .await
        .expect("the files scenario finishes within 240 s")
        .expect("the files scenario passes");
    stack.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_files_scenario_skips_where_the_largest_file_or_the_policy_cannot_take_its_pdf() {
    for (name, value) in [
        ("PUSH_ATTACHMENT_MAX_FILE_BYTES", "1000000"),
        ("PUSH_ATTACHMENT_FILES_POLICY", "denylist"),
    ] {
        let (mut datastores, _containers) = common::attachments_datastores().await;
        datastores
            .message_svc
            .push((name.to_owned(), value.to_owned()));
        if name.ends_with("POLICY") {
            datastores
                .message_svc
                .push(("PUSH_ATTACHMENT_FILES_DENY".to_owned(), "pdf".to_owned()));
        }
        let stack = Stack::start(datastores).await;
        let dir = data_dir();
        let mut target = stack.smoke_target(dir.to_string_lossy().into_owned());
        target.attachments = true;
        target.files = true;
        tokio::time::timeout(Duration::from_secs(120), push_smoke::files(&target))
            .await
            .expect("the files scenario finishes within 120 s")
            .unwrap_or_else(|error| panic!("{name}: the scenario must skip: {error:#}"));
        stack.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[tokio::test]
async fn the_files_scenario_fails_clearly_when_the_target_takes_no_files() {
    let (mut datastores, _containers) = common::attachments_datastores().await;
    datastores.message_svc.push((
        "PUSH_ATTACHMENT_FILES_ENABLED".to_owned(),
        "false".to_owned(),
    ));
    let stack = Stack::start(datastores).await;
    let dir = data_dir();
    let mut target = stack.smoke_target(dir.to_string_lossy().into_owned());
    target.attachments = true;
    target.files = true;
    let error = tokio::time::timeout(Duration::from_secs(120), push_smoke::files(&target))
        .await
        .expect("the files scenario finishes within 120 s")
        .expect_err("no files on the target");
    let message = format!("{error:#}");
    assert!(
        message.contains("files are not available") && message.contains("PUSH_SMOKE_FILES=false"),
        "{message}"
    );
    stack.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}
