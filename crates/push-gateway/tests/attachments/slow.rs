//! Uploads that come too slowly, through the gateway.

use super::*;

#[tokio::test]
async fn an_upload_that_stops_is_answered_408_while_it_still_waits() {
    let stack = stack_with(true, 60, |settings| {
        settings.files.receiving.stall = Duration::from_secs(1);
    })
    .await;
    let (user, device) = person(&stack).await;
    let head = format!(
        "POST /v1/attachments HTTP/1.1\r\nhost: push.test\r\nauthorization: Bearer {}\r\n\
         content-length: 4000\r\nconnection: close\r\n\r\n",
        stack.token(user, device)
    );

    let (status, _) = raw(&stack, head, &[0; 100]).await;

    assert_eq!(status, 408);
    stack.stop().await;
}

#[tokio::test]
async fn the_end_of_an_upload_session_is_a_change_and_a_question_is_a_read() {
    let stack = stack(true, 60).await;
    let (user, device) = person(&stack).await;
    let token = stack.token(user, device);
    let client = reqwest::Client::new();
    let url = stack.url(&format!("/v1/attachments/uploads/{}", Uuid::now_v7()));
    let ask = |method, url: &str| client.request(method, url).bearer_auth(&token).send();
    let status = async |method, url: &str| ask(method, url).await.unwrap().status();
    for _ in 0..300 {
        assert_eq!(status(reqwest::Method::HEAD, &url).await, 404);
    }
    // Asking where an upload is leaves the changes alone.
    for _ in 0..300 {
        assert_eq!(status(reqwest::Method::DELETE, &url).await, 404);
    }

    let complete = format!("{url}/complete");
    for (method, url) in [
        (reqwest::Method::DELETE, &url),
        (reqwest::Method::POST, &complete),
    ] {
        let answer = ask(method, url).await.unwrap();
        assert_eq!(answer.status(), 429);
        assert!(answer.headers().contains_key("retry-after"));
    }
    assert_eq!(status(reqwest::Method::HEAD, &url).await, 404);
    stack.stop().await;
}
