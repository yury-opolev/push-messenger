//! How a download is let in: with the access token, so no URL carries a credential. A server
//! that is older than that gets a signed link instead.

use std::future::Future;

use push_domain::{AttachmentId, MessageId};

use super::Client;
use crate::SdkError;
use crate::attachments::AttachmentApi;
use crate::download::{Fetch, Known, Source};

/// The outcome of a download that is not tried again.
fn settled<T>(outcome: Result<T, Fetch>) -> Result<T, SdkError> {
    outcome.map_err(|fetch| match fetch {
        Fetch::Refused(failure) => failure.into_error(),
        Fetch::Failed(error) => error,
    })
}

impl Client {
    /// Downloads an attachment with `fetch` and the access token, or through a link when the
    /// server does not take the token.
    pub(super) async fn download_with<T, Fut>(
        &self,
        message: MessageId,
        attachment: AttachmentId,
        fetch: impl Fn(AttachmentApi, Source, Known) -> Fut,
    ) -> Result<T, SdkError>
    where
        T: Send + 'static,
        Fut: Future<Output = Result<T, Fetch>> + Send + 'static,
    {
        let held = self.inner.shared.store().attachment(message, attachment)?;
        let known = Known {
            size: held.as_ref().map(|held| held.size),
            sha256: held.map(|held| held.sha256),
        };
        let fetch = |source| {
            let download = fetch(self.inner.attachments.clone(), source, known.clone());
            self.run(async move { Ok(download.await) })
        };
        match self.fetch_by_token(attachment, &fetch).await? {
            Err(Fetch::Refused(failure)) if failure.wants_link() => {
                self.fetch_by_link((message, attachment), &fetch).await
            }
            outcome => settled(outcome),
        }
    }

    /// With the access token; one that is refused as expired is refreshed once.
    async fn fetch_by_token<T, Fut>(
        &self,
        attachment: AttachmentId,
        fetch: impl Fn(Source) -> Fut,
    ) -> Result<Result<T, Fetch>, SdkError>
    where
        Fut: Future<Output = Result<Result<T, Fetch>, SdkError>>,
    {
        let url = self
            .inner
            .attachments
            .absolute(&format!("/v1/attachments/{attachment}"));
        let credentials = self.inner.credentials.clone();
        let session = self.run(async move { credentials.fresh().await }).await?;
        let source = |token: &str| Source {
            url: url.clone(),
            token: Some(token.to_owned()),
        };
        let outcome = fetch(source(&session.access_token)).await?;
        if !matches!(&outcome, Err(Fetch::Refused(failure)) if failure.token_expired()) {
            return Ok(outcome);
        }
        let credentials = self.inner.credentials.clone();
        let renewed = self
            .run(async move { credentials.refresh(&session.access_token).await })
            .await?;
        fetch(source(&renewed.access_token)).await
    }

    /// Through a new link, renewed once when it is refused with 403 (it expired, or the key
    /// that signed it was rotated; a blocked file is refused with 403 too, and not retried).
    async fn fetch_by_link<T, Fut>(
        &self,
        (message, attachment): (MessageId, AttachmentId),
        fetch: impl Fn(Source) -> Fut,
    ) -> Result<T, SdkError>
    where
        Fut: Future<Output = Result<Result<T, Fetch>, SdkError>>,
    {
        let mut renewed = false;
        loop {
            let link = self.attachment_link(message, attachment).await?;
            match fetch(Source::link(link.url)).await? {
                Err(Fetch::Refused(failure)) if failure.wants_link() && !renewed => {
                    renewed = true;
                }
                outcome => return settled(outcome),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use crate::client::attachments::tests::Auto;
    use crate::client::files::tests::{bytes_file, pattern, scratch_directory, sent_with_files};
    use crate::testing::downloads::Shown;

    use super::*;

    async fn with_a_file() -> (Auto, MessageId, AttachmentId) {
        let mut f = Auto::start().await;
        let conversation = f.conversation().await;
        let file = bytes_file("a.pdf", pattern(2_000));
        let (message, sent) = sent_with_files(&mut f, conversation, vec![file]).await;
        (f, message, sent[0].id)
    }

    fn shown(f: &Auto) -> Vec<Shown> {
        f.gateway.attachments.gets.shown.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn a_download_shows_the_token_and_puts_no_credential_in_the_url() {
        let (f, message, attachment) = with_a_file().await;

        let bytes = f.client.download_attachment(message, attachment).await;
        assert_eq!(bytes.unwrap(), pattern(2_000));
        let directory = scratch_directory();
        let saved = f.client.save_attachment(message, attachment, &directory);
        assert_eq!(std::fs::read(saved.await.unwrap()).unwrap(), pattern(2_000));
        std::fs::remove_dir_all(&directory).unwrap();

        let shown = shown(&f);
        assert_eq!(shown.len(), 2);
        for request in shown {
            assert_eq!(request.query, None);
            let authorization = request.authorization.unwrap();
            assert!(authorization.starts_with("Bearer "));
        }
        assert_eq!(f.gateway.attachments.links.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn an_expired_token_is_renewed_once() {
        let (f, message, attachment) = with_a_file().await;
        let refreshes = f.auth.refreshes.load(Ordering::SeqCst);
        let expire = &f.gateway.attachments.gets.expire_tokens_next;

        expire.store(1, Ordering::SeqCst);
        let bytes = f.client.download_attachment(message, attachment).await;
        assert_eq!(bytes.unwrap(), pattern(2_000));
        assert_eq!(f.auth.refreshes.load(Ordering::SeqCst), refreshes + 1);

        expire.store(2, Ordering::SeqCst);
        let refused = f.client.download_attachment(message, attachment).await;
        assert_eq!(refused.unwrap_err().code(), "token_expired");
        assert_eq!(f.gateway.attachments.links.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn an_older_server_gets_a_link_without_the_token() {
        let (f, message, attachment) = with_a_file().await;
        let gets = &f.gateway.attachments.gets;
        gets.links_only.store(true, Ordering::SeqCst);

        let bytes = f.client.download_attachment(message, attachment).await;

        assert_eq!(bytes.unwrap(), pattern(2_000));
        let shown = shown(&f);
        assert_eq!(shown.len(), 2);
        assert!(shown[0].authorization.is_some() && shown[0].query.is_none());
        assert!(shown[1].authorization.is_none() && shown[1].query.is_some());
    }

    #[tokio::test]
    async fn an_attachment_that_is_gone_is_not_asked_for_by_link() {
        let (f, message, _) = with_a_file().await;
        let gone = f.client.download_attachment(message, AttachmentId::new());
        assert_eq!(gone.await.unwrap_err().code(), "not_found");
        assert_eq!(f.gateway.attachments.links.load(Ordering::SeqCst), 0);
    }
}
