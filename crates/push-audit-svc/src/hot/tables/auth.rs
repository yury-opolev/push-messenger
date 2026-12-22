//! How a request to the table service proves who sent it: the account's Shared Key, or an
//! Entra ID token. The key never shows in a debug output or an error.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use object_store::azure::{AzureCredential, AzureCredentialProvider};
use reqwest::RequestBuilder;
use reqwest::header::AUTHORIZATION;
use sha2::Sha256;
use url::Url;
use zeroize::Zeroizing;

use super::store::TableError;
use crate::sink::http_date;
use crate::sink::rest;

#[derive(Clone)]
pub enum TablesCredential {
    SharedKey {
        account: String,
        key: Zeroizing<Vec<u8>>,
    },
    /// A bearer token for `https://storage.azure.com/`.
    Entra(AzureCredentialProvider),
}

impl std::fmt::Debug for TablesCredential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TablesCredential::SharedKey { account, .. } => {
                write!(formatter, "TablesCredential::SharedKey({account})")
            }
            TablesCredential::Entra(_) => formatter.write_str("TablesCredential::Entra"),
        }
    }
}

/// What a signature covers besides the credential.
pub struct Signing<'request> {
    pub method: &'request str,
    pub content_type: &'request str,
    pub url: &'request Url,
    pub now: DateTime<Utc>,
}

impl TablesCredential {
    /// A Shared Key credential from the account's key as Azure shows it, in base64.
    pub fn shared_key(account: &str, key: &str) -> Result<TablesCredential, TableError> {
        let key = STANDARD
            .decode(key.trim())
            .map_err(|_| TableError::Refused("the account key is not base64"))?;
        Ok(TablesCredential::SharedKey {
            account: account.to_string(),
            key: Zeroizing::new(key),
        })
    }

    /// Adds the date and the proof to `builder`.
    pub async fn authorize(
        &self,
        builder: RequestBuilder,
        signing: &Signing<'_>,
    ) -> Result<RequestBuilder, TableError> {
        let date = http_date(signing.now);
        let builder = builder.header("x-ms-date", &date);
        match self {
            TablesCredential::SharedKey { account, key } => {
                let text = string_to_sign(signing, &date, account);
                let proof = format!("SharedKey {account}:{}", sign(key, &text));
                Ok(builder.header(AUTHORIZATION, proof))
            }
            TablesCredential::Entra(provider) => {
                let token = provider
                    .get_credential()
                    .await
                    .map_err(|error| TableError::Request(format!("credential: {error}")))?;
                let AzureCredential::BearerToken(token) = token.as_ref() else {
                    return Err(TableError::Refused("the credential is not an Entra token"));
                };
                let bearer =
                    rest::bearer(token).map_err(|error| TableError::Request(error.to_string()))?;
                Ok(builder.header(AUTHORIZATION, bearer))
            }
        }
    }
}

/// The text a Shared Key signature covers: the verb, no body hash, the content type, the
/// date, and the account with the path. Only the `comp` query parameter counts.
pub fn string_to_sign(signing: &Signing<'_>, date: &str, account: &str) -> String {
    let comp = signing
        .url
        .query_pairs()
        .find(|(name, _)| name == "comp")
        .map(|(_, value)| format!("?comp={value}"))
        .unwrap_or_default();
    format!(
        "{}\n\n{}\n{date}\n/{account}{}{comp}",
        signing.method,
        signing.content_type,
        signing.url.path()
    )
}

fn sign(key: &[u8], text: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(text.as_bytes());
    STANDARD.encode(mac.finalize().into_bytes())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use object_store::StaticCredentialProvider;

    use super::*;

    const DATE: &str = "Fri, 26 Jun 2015 23:39:12 GMT";

    fn signing<'url>(url: &'url Url, method: &'static str) -> Signing<'url> {
        Signing {
            method,
            content_type: "application/json",
            url,
            now: Utc::now(),
        }
    }

    #[test]
    fn the_string_to_sign_names_the_account_and_the_path_in_either_style() {
        let host =
            Url::parse("https://myaccount.table.core.windows.net/mytable()?$filter=x").unwrap();
        let path = Url::parse("http://127.0.0.1:10002/devaccount/Tables").unwrap();

        assert_eq!(
            string_to_sign(&signing(&host, "GET"), DATE, "myaccount"),
            format!("GET\n\napplication/json\n{DATE}\n/myaccount/mytable()")
        );
        assert_eq!(
            string_to_sign(&signing(&path, "POST"), DATE, "devaccount"),
            format!("POST\n\napplication/json\n{DATE}\n/devaccount/devaccount/Tables")
        );
    }

    #[test]
    fn only_the_comp_parameter_stays_in_the_string_to_sign() {
        let url = Url::parse("https://a.table.core.windows.net/?comp=list&timeout=5").unwrap();

        let text = string_to_sign(&signing(&url, "GET"), DATE, "a");

        assert!(text.ends_with("/a/?comp=list"), "{text}");
    }

    #[test]
    fn the_signature_is_the_hmac_of_the_text_under_the_decoded_key() {
        let key = STANDARD.encode(b"a test key, not a real one");

        let credential = TablesCredential::shared_key("acct", &key).unwrap();

        let TablesCredential::SharedKey { key, .. } = credential else {
            panic!()
        };
        assert_eq!(
            sign(&key, "GET\n\n\n\n/acct/Tables"),
            "fTtbetUYAjKFcSmwk/zmDa/VPPFwOK/bNo9XA+YY1dA="
        );
    }

    #[tokio::test]
    async fn a_request_carries_the_proof_and_the_key_never_shows() {
        let key = STANDARD.encode(b"another test key");
        let credential = TablesCredential::shared_key("acct", &key).unwrap();
        let url = Url::parse("http://127.0.0.1:1/acct/Tables").unwrap();
        let client = reqwest::Client::new();

        let builder = client.get(url.clone());
        let request = credential
            .authorize(builder, &signing(&url, "GET"))
            .await
            .unwrap()
            .build()
            .unwrap();

        let proof = request.headers()[AUTHORIZATION].to_str().unwrap();
        assert!(proof.starts_with("SharedKey acct:"), "{proof}");
        assert!(request.headers().contains_key("x-ms-date"));
        let shown = format!("{credential:?}");
        assert!(
            !shown.contains(&key) && !shown.contains("another"),
            "{shown}"
        );
        assert!(TablesCredential::shared_key("acct", "not base64!").is_err());
    }

    #[tokio::test]
    async fn an_entra_token_goes_as_a_sensitive_bearer_and_another_credential_is_refused() {
        let url = Url::parse("http://127.0.0.1:1/acct/Tables").unwrap();
        let client = reqwest::Client::new();
        let token = AzureCredential::BearerToken("entra-token".into());
        let provider: AzureCredentialProvider = Arc::new(StaticCredentialProvider::new(token));

        let sent = TablesCredential::Entra(provider)
            .authorize(client.get(url.clone()), &signing(&url, "GET"))
            .await
            .unwrap()
            .build()
            .unwrap();

        let header = &sent.headers()[AUTHORIZATION];
        assert_eq!(header, "Bearer entra-token");
        assert!(header.is_sensitive());
        let sas = AzureCredential::SASToken(vec![("sig".into(), "x".into())]);
        let provider: AzureCredentialProvider = Arc::new(StaticCredentialProvider::new(sas));
        let refused = TablesCredential::Entra(provider)
            .authorize(client.get(url.clone()), &signing(&url, "GET"))
            .await;
        assert!(matches!(refused, Err(TableError::Refused(_))));
    }
}
