use chrono::{TimeDelta, Utc};
use futures_util::{StreamExt, stream};
use push_domain::{AttachmentId, BlobStore, ByteStream, DomainError};
use push_store::{PgBlobStore, PgStore};
use sqlx::postgres::PgPoolOptions;
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::{ImageExt, runners::AsyncRunner};

fn body(bytes: &[u8]) -> ByteStream {
    let bytes = bytes.to_vec();
    Box::pin(stream::once(async move { Ok(bytes.into()) }))
}

async fn bytes(
    store: &PgBlobStore,
    id: AttachmentId,
    range: Option<std::ops::Range<u64>>,
) -> Vec<u8> {
    let mut read = store.get(id, range).await.unwrap().unwrap();
    let mut output = Vec::new();
    while let Some(part) = read.body.next().await {
        let part = part.unwrap();
        assert!(part.len() <= 65536);
        output.extend_from_slice(&part);
    }
    assert_eq!(output.len() as u64, read.size);
    output
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_listing_bounds_examined_rows_and_includes_legacy_bytes() {
    let container = Postgres::default()
        .with_tag("17-alpine")
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&format!(
            "postgres://postgres:postgres@127.0.0.1:{port}/postgres"
        ))
        .await
        .unwrap();
    let metadata = PgStore::new(pool.clone());
    metadata.migrate().await.unwrap();
    let raw = PgBlobStore::new(metadata);
    let now = Utc::now();
    let uploader = uuid::Uuid::new_v4();
    let ids: Vec<_> = (1..=257).map(uuid::Uuid::from_u128).collect();
    let legacy: Vec<_> = ids.iter().step_by(2).copied().collect();
    let chunked: Vec<_> = ids.iter().skip(1).step_by(2).copied().collect();
    sqlx::query("INSERT INTO messaging.known_user(user_id) VALUES($1)")
        .bind(uploader)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO messaging.attachments(id,uploader_id,media_type,size,width,height,sha256,thumbnail,created_at) SELECT id,$1,'image/png',0,1,1,''::bytea,''::bytea,$3 FROM unnest($2::uuid[]) AS id")
        .bind(uploader).bind(&legacy).bind(now).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO messaging.attachment_data(id,data) SELECT id,''::bytea FROM unnest($1::uuid[]) AS id")
        .bind(&legacy).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO messaging.attachment_blob_objects(id,size,created_at) SELECT id,0,$2 FROM unnest($1::uuid[]) AS id")
        .bind(&chunked).bind(now).execute(&pool).await.unwrap();

    let cutoff = now - TimeDelta::hours(1);
    let first = raw.list(cutoff, None).await.unwrap();
    assert!(first.ids.is_empty());
    assert!(
        first.next.is_some(),
        "young rows still consume the scan budget"
    );
    let second = raw.list(cutoff, first.next).await.unwrap();
    assert!(second.ids.is_empty());
    assert!(second.next.is_none());

    let cutoff = now + TimeDelta::hours(1);
    let first = raw.list(cutoff, None).await.unwrap();
    assert_eq!(first.ids.len(), 256);
    let second = raw.list(cutoff, first.next).await.unwrap();
    assert_eq!(second.ids.len(), 1);
    assert!(second.next.is_none());
    let found: Vec<_> = first
        .ids
        .into_iter()
        .chain(second.ids)
        .map(|id| id.0)
        .collect();
    assert_eq!(found, ids);
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_streaming_creation_ranges_failures_cancellation_and_repair_listing() {
    let container = Postgres::default()
        .with_tag("17-alpine")
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&format!(
            "postgres://postgres:postgres@127.0.0.1:{port}/postgres"
        ))
        .await
        .unwrap();
    let metadata = PgStore::new(pool.clone());
    metadata.migrate().await.unwrap();
    let raw = PgBlobStore::new(metadata.clone());
    let id = AttachmentId::new();
    let data: Vec<u8> = (0..200_000).map(|i| (i % 251) as u8).collect();
    assert_eq!(
        raw.put(id, body(&data), data.len() as u64).await.unwrap(),
        data.len() as u64
    );
    assert!(raw.put(id, body(b"replacement"), 100).await.is_err());
    for selected in [0..1, 65_530..65_550, 199_999..200_000, 200_000..200_000] {
        assert_eq!(
            bytes(&raw, id, Some(selected.clone())).await,
            data[selected.start as usize..selected.end as usize]
        );
    }
    assert!(raw.get(id, Some(199_999..200_001)).await.is_err());
    assert_eq!(bytes(&raw, id, None).await, data);
    for over_limit in [false, true] {
        let failed = AttachmentId::new();
        let input: ByteStream = if over_limit {
            body(&[1; 100])
        } else {
            Box::pin(stream::iter([
                Ok(vec![1; 10].into()),
                Err(DomainError::Store("injected".into())),
            ]))
        };
        assert!(raw.put(failed, input, 99).await.is_err());
        assert!(raw.get(failed, None).await.unwrap().is_none());
    }
    let aborted_id = AttachmentId::new();
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    let task = tokio::spawn({
        let raw = raw.clone();
        async move {
            raw.put(
                aborted_id,
                Box::pin(tokio_stream::wrappers::ReceiverStream::new(receiver)),
                32 * 1024 * 1024,
            )
            .await
        }
    });
    // Completing sends through a capacity-one channel proves the put consumes while arriving.
    for _ in 0..10 {
        sender.send(Ok(vec![8; 65536].into())).await.unwrap();
    }
    task.abort();
    let _ = task.await;
    drop(sender);
    assert!(raw.get(aborted_id, None).await.unwrap().is_none());
    let listed = raw
        .list(Utc::now() + TimeDelta::seconds(1), None)
        .await
        .unwrap();
    assert_eq!(listed.ids, vec![id]);
    let mut snapshot = raw.get(id, None).await.unwrap().unwrap();
    raw.delete(id).await.unwrap();
    let mut old = Vec::new();
    while let Some(part) = snapshot.body.next().await {
        old.extend_from_slice(&part.unwrap());
    }
    assert_eq!(
        old, data,
        "a verified migration/delete does not truncate an already-open PostgreSQL stream"
    );
    raw.delete(id).await.unwrap();
    assert!(raw.get(id, None).await.unwrap().is_none());
    pool.close().await;
}
