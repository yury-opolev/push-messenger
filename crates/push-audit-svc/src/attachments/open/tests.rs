use bytes::Bytes;
use futures_util::stream;

use super::*;

fn parts(parts: &[&'static [u8]]) -> ByteStream {
    let parts: Vec<_> = parts
        .iter()
        .map(|part| Ok(Bytes::from_static(part)))
        .collect();
    Box::pin(stream::iter(parts))
}

#[tokio::test]
async fn a_stream_that_hashes_as_recorded_ends_well_and_another_fails_at_its_end() {
    let recorded = Hash(Sha256::digest(b"onetwo").into());
    let good = verified(parts(&[b"one", b"two"]), recorded, "copy".into());
    let mut bad = verified(parts(&[b"one", b"tw"]), recorded, "copy".into());

    let collected: Vec<Bytes> = good.try_collect().await.unwrap();

    assert_eq!(collected.concat(), b"onetwo");
    assert_eq!(bad.try_next().await.unwrap().unwrap().as_ref(), b"one");
    assert_eq!(bad.try_next().await.unwrap().unwrap().as_ref(), b"tw");
    let failed = bad.try_next().await.unwrap_err();
    assert!(
        failed.to_string().contains("copy does not hash"),
        "{failed}"
    );
}
