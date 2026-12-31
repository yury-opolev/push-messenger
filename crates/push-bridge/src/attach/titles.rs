//! The session has another name: the server hears it once, as soon as there is a connection.

use std::future::Future;
use std::time::Duration;

use push_sdk::SdkError;
use tokio::sync::watch;

/// Two names go out at least this far apart, and a try after a failure waits as long. The owner's
/// clients read their lists again after each name.
const GAP: Duration = Duration::from_secs(5);

/// Gives each new name of `titles` to `rename` while `is_online`, for ever. Of the names that
/// come meanwhile only the last one counts. A name that the server refuses is not tried again.
pub(super) async fn keep_name<F>(
    mut titles: watch::Receiver<Option<String>>,
    mut is_online: watch::Receiver<bool>,
    rename: impl Fn(String) -> F,
) where
    F: Future<Output = Result<(), SdkError>>,
{
    while titles.changed().await.is_ok() {
        titles.mark_changed();
        while titles.has_changed().unwrap_or(false) {
            let _ = is_online.wait_for(|is_online| *is_online).await;
            let Some(title) = titles.borrow_and_update().clone() else {
                break;
            };
            if !is_decided(rename(title).await) {
                titles.mark_changed();
            }
            tokio::time::sleep(GAP).await;
        }
    }
    // The program is gone. The bridge ends by itself.
    std::future::pending::<()>().await;
}

/// Whether the server has the name or does not want it. Anything else may work later.
fn is_decided(answer: Result<(), SdkError>) -> bool {
    match answer {
        Ok(()) => {
            tracing::info!(event = "title_changed");
            true
        }
        Err(error) => {
            let is_refusal = matches!(error, SdkError::Server { .. }) && !error.is_retryable();
            let event = if is_refusal {
                "title_refused"
            } else {
                "title_waits"
            };
            tracing::info!(event, code = error.code());
            is_refusal
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::messenger::server_error;
    use crate::test_logs::CapturedLogs;

    struct Scene {
        titles: watch::Sender<Option<String>>,
        online: watch::Sender<bool>,
        asked: Arc<Mutex<Vec<String>>>,
    }

    /// A bridge without a connection. The server answers with `answers`, then with yes.
    fn scene(answers: Vec<Result<(), SdkError>>) -> Scene {
        let (titles, new_titles) = watch::channel(None);
        let (online, is_online) = watch::channel(false);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let answers = Arc::new(Mutex::new(VecDeque::from(answers)));
        let names = Arc::clone(&asked);
        tokio::spawn(keep_name(new_titles, is_online, move |name| {
            names.lock().unwrap().push(name);
            let answer = answers.lock().unwrap().pop_front();
            async move { answer.unwrap_or(Ok(())) }
        }));
        Scene {
            titles,
            online,
            asked,
        }
    }

    impl Scene {
        async fn named(&self, name: &str) {
            self.titles.send_replace(Some(name.to_owned()));
            self.later(1).await;
        }

        async fn later(&self, seconds: u64) {
            tokio::time::sleep(Duration::from_secs(seconds)).await;
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_name_goes_out_once() {
        let scene = scene(Vec::new());
        scene.online.send_replace(true);
        scene.named("Cart").await;
        assert_eq!(scene.asked(), ["Cart"]);
        scene.online.send_replace(false);
        scene.online.send_replace(true);
        scene.later(60).await;
        assert_eq!(scene.asked(), ["Cart"], "not again after a new connection");
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_connection_the_last_name_waits() {
        let scene = scene(Vec::new());
        for name in ["one", "two", "three"] {
            scene.named(name).await;
        }
        assert_eq!(scene.asked(), [""; 0]);
        scene.online.send_replace(true);
        scene.later(60).await;
        assert_eq!(scene.asked(), ["three"]);
    }

    #[tokio::test(start_paused = true)]
    async fn many_names_at_once_are_two_changes() {
        let scene = scene(Vec::new());
        scene.online.send_replace(true);
        for name in ["one", "two", "three"] {
            scene.named(name).await;
        }
        scene.later(60).await;
        assert_eq!(scene.asked(), ["one", "three"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_is_away_gets_it_later_and_a_refusal_is_final() {
        let logs = CapturedLogs::start("info");
        let answers = vec![
            Err(SdkError::Timeout),
            Err(SdkError::Offline),
            Ok(()),
            Err(server_error("invalid")),
        ];
        let scene = scene(answers);
        scene.online.send_replace(true);
        scene.named("Cart").await;
        scene.later(60).await;
        assert_eq!(scene.asked(), ["Cart"; 3]);
        scene.named("A private name").await;
        scene.later(60).await;
        assert_eq!(scene.asked().len(), 4);
        let logs = logs.text();
        assert!(
            logs.contains("title_refused") && logs.contains("invalid"),
            "{logs}"
        );
        assert!(
            !logs.contains("private") && !logs.contains("Cart"),
            "{logs}"
        );
    }
}
