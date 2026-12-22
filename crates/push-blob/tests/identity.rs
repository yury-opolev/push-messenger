use axum::{Json, routing::post};
use object_store::azure::AzureCredential;
use push_blob::identity::azure_identity_credentials;

fn lookup_of(values: Vec<(&'static str, String)>) -> impl Fn(&str) -> Option<String> {
    move |key| {
        values
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.clone())
    }
}

#[tokio::test]
async fn workload_variables_give_a_bearer_token_from_the_configured_authority() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().route(
        "/tenant/oauth2/v2.0/token",
        post(|| async {
            Json(serde_json::json!({"access_token":"synthetic-token","expires_in":3600}))
        }),
    );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let assertion = std::env::current_dir()
        .unwrap()
        .join(format!(".identity-{}", uuid::Uuid::new_v4()));
    std::fs::write(&assertion, "synthetic-federated-assertion").unwrap();
    let lookup = lookup_of(vec![
        ("AZURE_AUTHORITY_HOST", format!("{endpoint}/")),
        ("AZURE_CLIENT_ID", "client".into()),
        ("AZURE_TENANT_ID", "tenant".into()),
        (
            "AZURE_FEDERATED_TOKEN_FILE",
            assertion.to_str().unwrap().into(),
        ),
    ]);
    let provider = azure_identity_credentials("account", &lookup).unwrap();
    let credential = provider.get_credential().await.unwrap();
    task.abort();
    std::fs::remove_file(&assertion).unwrap();
    assert!(
        matches!(credential.as_ref(), AzureCredential::BearerToken(token) if token == "synthetic-token")
    );
}

#[test]
fn a_federated_token_file_without_a_tenant_is_refused() {
    let lookup = lookup_of(vec![
        ("AZURE_CLIENT_ID", "client".into()),
        ("AZURE_FEDERATED_TOKEN_FILE", "token".into()),
    ]);
    assert!(azure_identity_credentials("account", &lookup).is_err());
}
