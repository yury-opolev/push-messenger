//! A rotated messaging token, and the metrics that count its reloads.

use super::*;

#[tokio::test]
async fn a_reloaded_messaging_token_is_sent_without_a_restart() {
    let directory = std::path::PathBuf::from("target")
        .join(format!("gateway-token-reload-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let file = directory.join("messaging-token");
    std::fs::write(&file, format!("{MESSAGING_TOKEN}\n")).unwrap();
    let stack = stack_from(0, Duration::from_secs(30), Some(file.clone())).await;
    let (user, device) = person(&stack).await;
    let presented = || stack.presented.lock().unwrap().clone();
    drop(ready(&stack, user, device).await);
    let before = presented();

    let staged = directory.join("staged");
    std::fs::write(&staged, ROTATED_TOKEN).unwrap();
    std::fs::rename(&staged, &file).unwrap();
    let rotated = Some(format!("Bearer {ROTATED_TOKEN}"));
    let mut after = None;
    for _ in 0..50 {
        let (user, device) = person(&stack).await;
        drop(ready(&stack, user, device).await);
        after = presented();
        if after == rotated {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let metrics = reqwest::get(format!("http://{}/metrics", stack.health))
        .await
        .unwrap();
    let content_type = metrics.headers()[reqwest::header::CONTENT_TYPE].clone();
    let metrics = metrics.text().await.unwrap();

    stack.shutdown.cancel();
    stack.server.await.unwrap().unwrap();
    std::fs::remove_dir_all(&directory).unwrap();
    assert_eq!(before, Some(format!("Bearer {MESSAGING_TOKEN}")));
    assert_eq!(after, rotated, "the gateway never sent the reloaded token");
    assert_eq!(content_type, "text/plain; version=0.0.4; charset=utf-8");
    assert!(
        metrics.contains(
            "push_secret_reload_total{secret=\"PUSH_MESSAGING_TOKEN\",result=\"changed\"} 1\n"
        ),
        "{metrics}"
    );
    assert!(!metrics.contains(MESSAGING_TOKEN) && !metrics.contains(ROTATED_TOKEN));
}

#[tokio::test]
async fn without_reload_the_health_listener_serves_no_metrics() {
    let stack = stack().await;
    let status = reqwest::get(format!("http://{}/metrics", stack.health))
        .await
        .unwrap()
        .status();
    stack.shutdown.cancel();
    stack.server.await.unwrap().unwrap();
    assert_eq!(status, reqwest::StatusCode::NOT_FOUND);
}
