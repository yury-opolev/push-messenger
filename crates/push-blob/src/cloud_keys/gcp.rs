use super::*;
use tokio::sync::RwLock;

pub(super) struct Gcp {
    id: String,
    parent: String,
    pinned: bool,
    source: Arc<dyn google_cloud_token::TokenSource>,
    http: reqwest::Client,
    endpoint: String,
    versions: RwLock<HashSet<String>>,
}

fn resource(id: &str) -> DomainResult<(String, bool)> {
    let parts: Vec<_> = id.split('/').collect();
    if !(parts.len() == 8 || parts.len() == 10)
        || parts[0] != "projects"
        || parts[2] != "locations"
        || parts[4] != "keyRings"
        || parts[6] != "cryptoKeys"
        || [1, 3, 5, 7].iter().any(|&i| {
            parts[i].is_empty()
                || !parts[i]
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        })
        || (parts.len() == 10
            && (parts[8] != "cryptoKeyVersions"
                || parts[9].parse::<u64>().ok().filter(|v| *v > 0).is_none()))
    {
        return Err(config_error("invalid Google attachment KEK resource"));
    }
    Ok((parts[..8].join("/"), parts.len() == 10))
}

impl Gcp {
    pub(super) async fn new(
        id: String,
        source: Arc<dyn google_cloud_token::TokenSource>,
        http: reqwest::Client,
    ) -> DomainResult<Self> {
        Self::new_inner(id, source, http, "https://cloudkms.googleapis.com".into()).await
    }

    #[cfg(test)]
    pub(super) async fn new_at(
        id: String,
        source: Arc<dyn google_cloud_token::TokenSource>,
        http: reqwest::Client,
        endpoint: String,
    ) -> DomainResult<Self> {
        Self::new_inner(id, source, http, endpoint).await
    }

    async fn new_inner(
        id: String,
        source: Arc<dyn google_cloud_token::TokenSource>,
        http: reqwest::Client,
        endpoint: String,
    ) -> DomainResult<Self> {
        let (parent, pinned) = resource(&id)?;
        let this = Self {
            id,
            parent,
            pinned,
            source,
            http,
            endpoint,
            versions: RwLock::new(HashSet::new()),
        };
        this.current().await?;
        Ok(this)
    }

    async fn request(&self, name: &str, body: Option<Value>) -> DomainResult<Value> {
        let properties = body.is_none();
        let token = self.source.token().await.map_err(|_| key_error())?;
        let url = format!("{}/v1/{name}", self.endpoint);
        let request = match body {
            None => self.http.get(url),
            Some(body) => self.http.post(url).json(&body),
        };
        let response = request
            .header(reqwest::header::AUTHORIZATION, token)
            .send()
            .await
            .map_err(|_| key_error())?;
        json_response(response, properties).await
    }

    async fn validate_version(&self, id: &str) -> DomainResult<()> {
        if !self.allows(id) || !resource(id)?.1 {
            return Err(key_error());
        }
        if self.versions.read().await.contains(id) {
            return Ok(());
        }
        let version = self.request(id, None).await?;
        if version["name"].as_str() != Some(id)
            || version["algorithm"] != "GOOGLE_SYMMETRIC_ENCRYPTION"
            || version["state"] != "ENABLED"
        {
            return Err(config_error(
                "Google attachment KEK version must be enabled GOOGLE_SYMMETRIC_ENCRYPTION (AES-256)",
            ));
        }
        self.versions.write().await.insert(id.into());
        Ok(())
    }

    async fn current(&self) -> DomainResult<String> {
        let key = self.request(&self.parent, None).await?;
        if key["name"].as_str() != Some(self.parent.as_str()) || key["purpose"] != "ENCRYPT_DECRYPT"
        {
            return Err(config_error(
                "Google attachment KEK purpose must be ENCRYPT_DECRYPT",
            ));
        }
        let id = if self.pinned {
            self.id.as_str()
        } else {
            key["primary"]["name"].as_str().ok_or_else(key_error)?
        };
        self.validate_version(id).await?;
        Ok(id.into())
    }
}
impl CloudKey for Gcp {
    fn allows(&self, id: &str) -> bool {
        if self.pinned {
            return id == self.id;
        }
        resource(id).is_ok_and(|(parent, version)| version && parent == self.parent)
    }
}
#[async_trait]
impl KeyWrapper for Gcp {
    async fn wrap(&self, dek: &Dek) -> DomainResult<WrappedKey> {
        let key_id = self.current().await?;
        let response = self.request(&format!("{key_id}:encrypt"),Some(serde_json::json!({
            "plaintext":STANDARD.encode(dek.as_slice()), "additionalAuthenticatedData":STANDARD.encode(&key_id)
        }))).await?;
        if response["name"].as_str() != Some(key_id.as_str()) {
            return Err(key_error());
        }
        let ciphertext = decoded(&response, "ciphertext")?;
        if ciphertext.is_empty() || ciphertext.len() > 6144 {
            return Err(key_error());
        }
        Ok(WrappedKey {
            key_id,
            algorithm: "GOOGLE_SYMMETRIC_ENCRYPTION".into(),
            ciphertext,
        })
    }

    async fn unwrap(&self, key: &WrappedKey) -> DomainResult<Dek> {
        if key.algorithm != "GOOGLE_SYMMETRIC_ENCRYPTION"
            || !self.allows(&key.key_id)
            || key.ciphertext.is_empty()
            || key.ciphertext.len() > 6144
        {
            return Err(key_error());
        }
        self.validate_version(&key.key_id).await?;
        let response = self.request(&format!("{}:decrypt",self.parent),Some(serde_json::json!({
            "ciphertext":STANDARD.encode(&key.ciphertext), "additionalAuthenticatedData":STANDARD.encode(&key.key_id)
        }))).await?;
        dek(decoded(&response, "plaintext")?)
    }
}
