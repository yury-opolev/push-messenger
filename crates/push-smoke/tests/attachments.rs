//! The smoke test's images scenario against a whole stack in this process (Docker must be
//! running) without attachments: it fails, saying why. With attachments it passes as part
//! of the whole smoke test (`local.rs`).

mod common;

use std::time::Duration;

use common::Stack;

/// A fresh directory for the SDK apps' databases.
fn data_dir() -> std::path::PathBuf {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("push-smoke-images-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn the_images_scenario_fails_clearly_when_the_target_offers_no_attachments() {
    let (datastores, _containers) = common::password_datastores().await;
    let stack = Stack::start(datastores).await;
    let dir = data_dir();
    let target = stack.smoke_target(dir.to_string_lossy().into_owned());
    let error = tokio::time::timeout(Duration::from_secs(120), push_smoke::images(&target))
        .await
        .expect("the images scenario finishes within 120 s")
        .expect_err("no attachments on the target");
    let message = format!("{error:#}");
    assert!(
        message.contains("attachments are not available") && message.contains("not_available"),
        "{message}"
    );
    assert!(
        message.contains("PUSH_SMOKE_ATTACHMENTS=false"),
        "{message}"
    );
    stack.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}
