//! The client against a local server that answers as the Table service does. It checks the
//! requests and how each answer is read; Azurite proves the rest.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{
    HeaderMap, HeaderName, HeaderValue, Method as AxumMethod, StatusCode as Status, Uri,
};
use object_store::StaticCredentialProvider;
use object_store::azure::{AzureCredential, AzureCredentialProvider};

use super::*;

/// One answer: status, headers and body.
type Canned = (u16, Vec<(&'static str, &'static str)>, String);

#[derive(Default)]
struct Server {
    answers: Mutex<VecDeque<Canned>>,
    seen: Mutex<Vec<(String, HeaderMap, Bytes)>>,
}

async fn answer(
    State(server): State<Arc<Server>>,
    method: AxumMethod,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> (Status, HeaderMap, String) {
    if method == AxumMethod::POST && !headers.contains_key("content-length") {
        return (Status::LENGTH_REQUIRED, HeaderMap::new(), String::new());
    }
    let request = format!("{method} {uri}");
    server.seen.lock().unwrap().push((request, headers, body));
    let (status, canned, body) = server.answers.lock().unwrap().pop_front().unwrap();
    let mut headers = HeaderMap::new();
    for (name, value) in canned {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    (Status::from_u16(status).unwrap(), headers, body)
}

async fn tables(answers: Vec<Canned>, credential: TablesCredential) -> (AzureTables, Arc<Server>) {
    let server = Arc::new(Server::default());
    server.answers.lock().unwrap().extend(answers);
    let app = Router::new().fallback(answer).with_state(server.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let base = Url::parse(&format!("http://{address}/acct")).unwrap();
    (AzureTables::new(base, credential).unwrap(), server)
}

fn key() -> TablesCredential {
    TablesCredential::shared_key("acct", "c2VjcmV0LWtleS1mb3ItdGVzdHM=").unwrap()
}

async fn keyed(answers: Vec<Canned>) -> (AzureTables, Arc<Server>) {
    tables(answers, key()).await
}

fn seen(server: &Server) -> Vec<String> {
    server
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|(request, _, _)| request.clone())
        .collect()
}

fn page(rows: &[&str]) -> String {
    let rows: Vec<String> = rows
        .iter()
        .map(|row| format!("{{\"odata.etag\":\"W/\\\"{row}\\\"\",\"PartitionKey\":\"p\",\"RowKey\":\"{row}\",\"Timestamp\":\"t\",\"A\":\"x\",\"B@odata.type\":\"Edm.Int64\",\"B\":\"7\"}}"))
        .collect();
    format!("{{\"value\":[{}]}}", rows.join(","))
}

fn batch_answer(status: &str, body: &str) -> String {
    format!(
        "--b\r\n\r\n--c\r\n\r\nHTTP/1.1 {status}\r\nETag: W/\"v\"\r\n\r\n{body}\r\n--c--\r\n--b--\r\n"
    )
}

#[tokio::test]
async fn a_query_follows_both_continuation_headers_and_reads_the_entities() {
    let more = vec![
        ("x-ms-continuation-nextpartitionkey", "p"),
        ("x-ms-continuation-nextrowkey", "r 1"),
    ];
    let (tables, server) =
        keyed(vec![(200, more, page(&["1"])), (200, vec![], page(&["2"]))]).await;
    let filter = Filter::new().partition_eq("p").select(&["A"]);

    let found = tables.query("t", &filter).await.unwrap();

    let rows: Vec<&str> = found.iter().map(|entity| entity.row.as_str()).collect();
    assert_eq!(rows, ["1", "2"]);
    assert_eq!(found[0].etag.as_deref(), Some("W/\"1\""));
    assert_eq!(found[0].text("A"), Some("x"));
    assert_eq!(found[0].number("B"), Some(7));
    assert!(!found[0].properties.contains_key("Timestamp"));
    assert!(
        !found[0]
            .properties
            .keys()
            .any(|name| name.contains("odata"))
    );
    let requests = seen(&server);
    assert!(
        requests[0].starts_with(
            "GET /acct/t()?$filter=PartitionKey%20eq%20%27p%27&$select=PartitionKey%2CRowKey%2CA"
        ),
        "{requests:?}"
    );
    assert!(
        requests[1].contains("NextPartitionKey=p&NextRowKey=r%201"),
        "{requests:?}"
    );
    assert!(
        !requests[1].contains("NextRowKey=r%201&NextPartitionKey"),
        "{requests:?}"
    );
}

#[tokio::test]
async fn a_busy_service_is_asked_again_and_a_service_that_stays_busy_is_an_error() {
    let busy = || (503, vec![("x-ms-error-code", "ServerBusy")], String::new());
    let (tables, server) = keyed(vec![busy(), busy(), (200, vec![], page(&["1"]))]).await;
    let found = tables.query("t", &Filter::new()).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(seen(&server).len(), 3);

    let (tables, server) = keyed(vec![busy(), busy(), busy(), busy()]).await;
    let error = tables.query("t", &Filter::new()).await.unwrap_err();
    assert!(matches!(error, TableError::Status { status: 503, ref code } if code == "ServerBusy"));
    assert_eq!(seen(&server).len(), 4);
}

#[tokio::test]
async fn a_refusal_names_the_status_and_code_but_not_the_url_or_the_key() {
    let body = "{\"odata.error\":{\"code\":\"AuthenticationFailed\"}}".to_string();
    let (tables, _) = keyed(vec![(403, vec![], body)]).await;

    let error = tables.get("t", "p", "r").await.unwrap_err();

    let shown = format!("{error} {error:?} {tables:?}");
    assert!(
        shown.contains("403") && shown.contains("AuthenticationFailed"),
        "{shown}"
    );
    assert!(
        !shown.contains("127.0.0.1") && !shown.contains("c2VjcmV0"),
        "{shown}"
    );
}

#[tokio::test]
async fn a_malformed_answer_is_malformed() {
    let answers = vec![
        (200, vec![], "not json".to_string()),
        (200, vec![], "[1]".to_string()),
        (
            200,
            vec![],
            "{\"value\":[{\"PartitionKey\":\"p\"}]}".to_string(),
        ),
        (200, vec![], "{\"value\":[7]}".to_string()),
    ];
    let (tables, _) = keyed(answers).await;

    for _ in 0..4 {
        let error = tables.query("t", &Filter::new()).await.unwrap_err();
        assert!(matches!(error, TableError::Malformed(_)), "{error}");
    }
}

#[tokio::test]
async fn a_missing_table_or_entity_reads_as_nothing() {
    let missing = || {
        (
            404,
            vec![],
            "{\"odata.error\":{\"code\":\"TableNotFound\"}}".to_string(),
        )
    };
    let (tables, _) = keyed(vec![
        missing(),
        missing(),
        (
            200,
            vec![],
            "{\"PartitionKey\":\"p\",\"RowKey\":\"r\",\"A\":\"x\"}".into(),
        ),
    ])
    .await;

    assert!(tables.query("t", &Filter::new()).await.unwrap().is_empty());
    assert!(tables.get("t", "p", "r").await.unwrap().is_none());
    let found = tables.get("t", "p", "r").await.unwrap().unwrap();
    assert_eq!((found.partition.as_str(), found.etag), ("p", None));
}

#[tokio::test]
async fn tables_are_created_deleted_and_listed_idempotently() {
    let exists = "{\"odata.error\":{\"code\":\"TableAlreadyExists\"}}".to_string();
    let listing =
        "{\"value\":[{\"TableName\":\"pushauditc202612\"},{\"TableName\":\"other\"}]}".to_string();
    let (tables, server) = keyed(vec![
        (204, vec![], String::new()),
        (409, vec![], exists),
        (204, vec![], String::new()),
        (404, vec![], String::new()),
        (200, vec![], listing),
        (
            409,
            vec![("x-ms-error-code", "TableBeingDeleted")],
            String::new(),
        ),
    ])
    .await;

    tables.create_table("pushauditc202612").await.unwrap();
    tables.create_table("pushauditc202612").await.unwrap();
    tables.delete_table("pushauditc202612").await.unwrap();
    tables.delete_table("pushauditc202612").await.unwrap();
    let listed = tables.list_tables("pushauditc").await.unwrap();
    let deleting = tables.create_table("pushauditc202612").await.unwrap_err();

    assert_eq!(listed, ["pushauditc202612"]);
    assert!(matches!(deleting, TableError::Status { status: 409, .. }));
    let requests = seen(&server);
    assert_eq!(requests[2], "DELETE /acct/Tables('pushauditc202612')");
    assert!(
        requests[4].starts_with("GET /acct/Tables?$filter=TableName%20ge%20%27pushauditc%27"),
        "{requests:?}"
    );
}

#[tokio::test]
async fn a_transaction_is_one_batch_and_its_answer_is_read() {
    let done = batch_answer("204 No Content", "");
    let conflict = batch_answer(
        "409 Conflict",
        "{\"odata.error\":{\"code\":\"EntityAlreadyExists\"}}",
    );
    let stale = batch_answer(
        "412 Precondition Failed",
        "{\"odata.error\":{\"code\":\"UpdateConditionNotSatisfied\"}}",
    );
    let (tables, server) = keyed(vec![
        (202, vec![], done),
        (202, vec![], conflict),
        (202, vec![], stale),
    ])
    .await;
    let insert = || [Operation::Insert(Entity::new("p", "r").with("A", "x"))];

    let first = tables.transact("t", "p", &insert()).await.unwrap();
    let second = tables.transact("t", "p", &insert()).await.unwrap();
    let third = tables
        .transact(
            "t",
            "p",
            &[Operation::merge(Entity::new("p", "r"), "W/\"1\"")],
        )
        .await
        .unwrap();

    assert_eq!(first, Outcome::Done(vec![Some("W/\"v\"".into())]));
    assert_eq!(
        (second, third),
        (Outcome::Conflict, Outcome::PreconditionFailed)
    );
    let seen = server.seen.lock().unwrap();
    assert_eq!(seen[0].0, "POST /acct/$batch");
    let content_type = seen[0].1["content-type"].to_str().unwrap();
    assert!(
        content_type.starts_with("multipart/mixed; boundary=batch_"),
        "{content_type}"
    );
    assert!(String::from_utf8_lossy(&seen[0].2).contains("POST http://127.0.0.1:"));
    assert!(
        seen[0].1["authorization"]
            .to_str()
            .unwrap()
            .starts_with("SharedKey acct:")
    );
}

#[tokio::test]
async fn a_transaction_that_is_too_big_or_empty_never_leaves_the_client() {
    let (tables, server) = keyed(vec![]).await;
    let big = "x".repeat(MAX_BATCH_BYTES);
    let many: Vec<Operation> = (0..101)
        .map(|row| Operation::Insert(Entity::new("p", row.to_string())))
        .collect();

    let heavy = tables
        .transact(
            "t",
            "p",
            &[Operation::Insert(Entity::new("p", "r").with("A", big))],
        )
        .await;
    let long = tables.transact("t", "p", &many).await;
    let empty = tables.transact("t", "p", &[]).await.unwrap();

    assert!(matches!(heavy, Err(TableError::Refused(_))));
    assert!(matches!(long, Err(TableError::Refused(_))));
    assert_eq!(empty, Outcome::Done(vec![]));
    assert!(seen(&server).is_empty());
}

#[tokio::test]
async fn an_entra_token_goes_as_the_bearer_and_a_failed_batch_is_an_error() {
    let token = AzureCredential::BearerToken("entra-token".into());
    let provider: AzureCredentialProvider = Arc::new(StaticCredentialProvider::new(token));
    let (tables, server) = tables(
        vec![(
            400,
            vec![("x-ms-error-code", "InvalidInput")],
            String::new(),
        )],
        TablesCredential::Entra(provider),
    )
    .await;

    let error = tables
        .transact("t", "p", &[Operation::delete("r", "*")])
        .await
        .unwrap_err();

    assert!(
        matches!(error, TableError::Status { status: 400, ref code } if code == "InvalidInput")
    );
    let seen = server.seen.lock().unwrap();
    assert_eq!(seen[0].1["authorization"], "Bearer entra-token");
}

#[tokio::test]
async fn a_table_that_is_being_deleted_is_made_once_the_deletion_is_done() {
    let deleting = || {
        let body = "{\"odata.error\":{\"code\":\"TableBeingDeleted\"}}".to_string();
        (409, vec![], body)
    };
    let (tables, server) = keyed(vec![deleting(), deleting(), (204, vec![], String::new())]).await;
    tables.create_table("pushauditc202612").await.unwrap();
    assert_eq!(seen(&server).len(), 3);

    let (tables, server) = keyed(vec![deleting(), deleting(), deleting(), deleting()]).await;
    let error = tables.create_table("pushauditc202612").await.unwrap_err();
    assert!(
        matches!(error, TableError::Status { status: 409, ref code } if code == "TableBeingDeleted")
    );
    assert_eq!(seen(&server).len(), 4);
}
