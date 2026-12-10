use super::*;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use push_credentials::TokenSource;
use std::collections::HashMap;
use tokio::sync::{Mutex, RwLock};

pub(super) struct Azure {
    id: String,
    base: String,
    pinned: bool,
    scope: &'static str,
    floor: usize,
    source: Arc<dyn TokenSource>,
    token: Mutex<Option<push_credentials::AccessToken>>,
    http: reqwest::Client,
    versions: RwLock<HashMap<String, usize>>,
}

fn resource(id: &str) -> DomainResult<(url::Url, String, bool, &'static str)> {
    let url = url::Url::parse(id).map_err(|_| key_error())?;
    let host = url.host_str().ok_or_else(key_error)?;
    let scope = [
        ("vault.azure.net", "https://vault.azure.net/.default"),
        (
            "managedhsm.azure.net",
            "https://managedhsm.azure.net/.default",
        ),
        (
            "vault.usgovcloudapi.net",
            "https://vault.usgovcloudapi.net/.default",
        ),
        (
            "managedhsm.usgovcloudapi.net",
            "https://managedhsm.usgovcloudapi.net/.default",
        ),
        ("vault.azure.cn", "https://vault.azure.cn/.default"),
        (
            "managedhsm.azure.cn",
            "https://managedhsm.azure.cn/.default",
        ),
    ]
    .into_iter()
    .find(|(suffix, _)| host.ends_with(&format!(".{suffix}")))
    .map(|(_, scope)| scope);
    let test_loopback = cfg!(test) && url.scheme() == "http" && host == "127.0.0.1";
    if !(url.scheme() == "https" && scope.is_some() && url.port().is_none() || test_loopback)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(config_error("invalid Azure attachment KEK identifier"));
    }
    let parts: Vec<_> = url.path().split('/').collect();
    if !(parts.len() == 3 || parts.len() == 4)
        || !parts[0].is_empty()
        || parts[1] != "keys"
        || parts[2..].iter().any(|part| {
            part.is_empty() || !part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
    {
        return Err(config_error("invalid Azure attachment KEK identifier"));
    }
    let base = format!("{}/keys/{}", url.origin().ascii_serialization(), parts[2]);
    let pinned = parts.len() == 4;
    Ok((
        url,
        base,
        pinned,
        scope.unwrap_or("https://vault.azure.net/.default"),
    ))
}

impl Azure {
    pub(super) async fn new(
        id: String,
        source: Arc<dyn TokenSource>,
        floor: usize,
        http: reqwest::Client,
    ) -> DomainResult<Self> {
        let (_, base, pinned, scope) = resource(&id)?;
        if floor < 4096 {
            return Err(key_error());
        }
        let this = Self {
            id,
            base,
            pinned,
            scope,
            floor,
            source,
            token: Mutex::new(None),
            http,
            versions: RwLock::new(HashMap::new()),
        };
        this.properties(&this.id).await?;
        Ok(this)
    }

    async fn request(
        &self,
        method: reqwest::Method,
        id: &str,
        body: Option<Value>,
        properties: bool,
    ) -> DomainResult<Value> {
        let mut token = self.token.lock().await;
        if token.as_ref().is_none_or(|t| {
            t.expires_at()
                .saturating_duration_since(tokio::time::Instant::now())
                <= Duration::from_secs(60)
        }) {
            *token = Some(
                self.source
                    .fetch(self.scope)
                    .await
                    .map_err(|_| key_error())?,
            );
        }
        let mut request = self
            .http
            .request(method, format!("{id}?api-version=7.4"))
            .bearer_auth(token.as_ref().ok_or_else(key_error)?.secret());
        drop(token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|_| if properties {
            config_error("attachment KEK properties unavailable; verify key read-properties permission and connectivity")
        } else { key_error() })?;
        json_response(response, properties).await
    }

    async fn properties(&self, id: &str) -> DomainResult<(String, usize)> {
        let properties = self.request(reqwest::Method::GET, id, None, true).await?;
        let key = &properties["key"];
        let kid = key["kid"].as_str().ok_or_else(key_error)?;
        if !self.allows(kid) || !resource(kid)?.2 || (resource(id)?.2 && id != kid) {
            return Err(key_error());
        }
        let mut versions = self.versions.write().await;
        if let Some(bits) = versions.get(kid) {
            return Ok((kid.into(), *bits));
        }
        if !matches!(key["kty"].as_str(), Some("RSA" | "RSA-HSM")) {
            return Err(config_error("Azure attachment KEK must be RSA or RSA-HSM"));
        }
        let modulus = URL_SAFE_NO_PAD
            .decode(key["n"].as_str().ok_or_else(key_error)?)
            .map_err(|_| key_error())?;
        let modulus = modulus
            .as_slice()
            .split_at(modulus.iter().take_while(|&&v| v == 0).count())
            .1;
        let bits = modulus.first().map_or(0, |first| {
            modulus.len() * 8 - first.leading_zeros() as usize
        });
        if bits < self.floor {
            return Err(config_error(
                "Azure attachment KEK RSA modulus is below PUSH_ATTACHMENT_KEK_MIN_RSA_BITS",
            ));
        }
        let ops = key["key_ops"].as_array().ok_or_else(key_error)?;
        if !["wrapKey", "unwrapKey"]
            .iter()
            .all(|op| ops.iter().any(|v| v.as_str() == Some(op)))
        {
            return Err(config_error(
                "Azure attachment KEK requires wrapKey and unwrapKey key_ops",
            ));
        }
        if properties["attributes"]["enabled"].as_bool() == Some(false) {
            return Err(config_error("Azure attachment KEK is disabled"));
        }
        versions.insert(kid.into(), bits);
        Ok((kid.into(), bits))
    }

    async fn operation(&self, id: &str, operation: &str, value: &[u8]) -> DomainResult<Vec<u8>> {
        let response = self
            .request(
                reqwest::Method::POST,
                &format!("{id}/{operation}"),
                Some(
                    serde_json::json!({"alg":"RSA-OAEP-256","value":URL_SAFE_NO_PAD.encode(value)}),
                ),
                false,
            )
            .await?;
        if response["kid"].as_str() != Some(id) {
            return Err(key_error());
        }
        URL_SAFE_NO_PAD
            .decode(response["value"].as_str().ok_or_else(key_error)?)
            .map_err(|_| key_error())
    }
}

impl CloudKey for Azure {
    fn allows(&self, id: &str) -> bool {
        if self.pinned {
            return id == self.id;
        }
        id.strip_prefix(&format!("{}/", self.base))
            .is_some_and(|version| {
                !version.is_empty()
                    && version
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
    }
}

#[async_trait]
impl KeyWrapper for Azure {
    async fn wrap(&self, dek: &Dek) -> DomainResult<WrappedKey> {
        let (key_id, bits) = self.properties(&self.id).await?;
        let ciphertext = self.operation(&key_id, "wrapkey", dek.as_slice()).await?;
        if ciphertext.len() != bits.div_ceil(8) {
            return Err(key_error());
        }
        Ok(WrappedKey {
            key_id,
            algorithm: "RSA-OAEP-256".into(),
            ciphertext,
        })
    }

    async fn unwrap(&self, key: &WrappedKey) -> DomainResult<Dek> {
        if key.algorithm != "RSA-OAEP-256" || !self.allows(&key.key_id) {
            return Err(key_error());
        }
        let cached = self.versions.read().await.get(&key.key_id).copied();
        let bits = match cached {
            Some(bits) => bits,
            None => self.properties(&key.key_id).await?.1,
        };
        if key.ciphertext.len() != bits.div_ceil(8) {
            return Err(key_error());
        }
        dek(self
            .operation(&key.key_id, "unwrapkey", &key.ciphertext)
            .await?)
    }
}
