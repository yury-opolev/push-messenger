use futures_util::{StreamExt, stream};
use sha2::{Digest, Sha256};

use super::*;

fn body(parts: Vec<DomainResult<Bytes>>) -> ByteStream {
    Box::pin(stream::iter(parts))
}

fn chunks(parts: &[&'static [u8]]) -> Vec<DomainResult<Bytes>> {
    parts.iter().map(|part| Ok(Bytes::from(*part))).collect()
}

async fn drain(mut stream: ByteStream) -> (Vec<u8>, Option<DomainError>) {
    let mut data = Vec::new();
    while let Some(part) = stream.next().await {
        match part {
            Ok(part) => data.extend_from_slice(&part),
            Err(error) => return (data, Some(error)),
        }
    }
    (data, None)
}

fn digest(data: &[u8]) -> Vec<u8> {
    Sha256::digest(data).to_vec()
}

#[tokio::test]
async fn bytes_that_match_their_digest_pass_unchanged() {
    let parts = chunks(&[b"hello ", b"wor", b"ld"]);
    let verified = verified(body(parts), &digest(b"hello world"));
    assert_eq!(drain(verified).await, (b"hello world".to_vec(), None));
}

#[tokio::test]
async fn a_mismatch_withholds_the_last_part_and_counts_a_failure() {
    let before = INTEGRITY_FAILURES.load(Ordering::Relaxed);
    let parts = chunks(&[b"hello ", b"wor", b"LD"]);
    let verified = verified(body(parts), &digest(b"hello world"));
    let (data, error) = drain(verified).await;
    assert_eq!(data, b"hello wor");
    assert_eq!(
        error,
        Some(DomainError::Store(
            "the stored bytes failed their digest".into()
        ))
    );
    assert!(INTEGRITY_FAILURES.load(Ordering::Relaxed) > before);
    assert!(render_metrics().contains("push_attachment_integrity_failures_total"));
}

#[tokio::test]
async fn a_single_tampered_part_reaches_nobody() {
    let verified = verified(body(chunks(&[b"tampered"])), &digest(b"original"));
    let (data, error) = drain(verified).await;
    assert!(data.is_empty() && error.is_some());
}

#[tokio::test]
async fn a_missing_digest_skips_the_check() {
    let verified = verified(body(chunks(&[b"anything"])), &[]);
    assert_eq!(drain(verified).await, (b"anything".to_vec(), None));
}

#[tokio::test]
async fn a_read_error_passes_through_without_a_verdict() {
    let mut parts = chunks(&[b"ab", b"cd"]);
    parts.push(Err(DomainError::Store("disk".into())));
    parts.extend(chunks(&[b"ef"]));
    let (data, error) = drain(verified(body(parts), &digest(b"abcdef"))).await;
    assert_eq!(data, b"ab");
    assert_eq!(error, Some(DomainError::Store("disk".into())));
}
