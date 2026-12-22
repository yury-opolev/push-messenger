//! Building one connection from its configuration.

use std::sync::{Arc, Mutex};

use sha2::Digest;
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tokio_util::sync::CancellationToken;

use super::{Connection, Epoch, Session, Write};
use crate::{ConnectionConfig, State, Status, secure_url};

impl Connection {
    /// A connection for config, starting, and the receiver of its credential writes.
    pub(super) fn from_config(
        config: ConnectionConfig,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<Write>), String> {
        config.validate()?;
        let binding = format!(
            "{:x}",
            sha2::Sha256::digest(serde_json::to_vec(&config).unwrap())
        );
        let status = Status {
            name: config.name.clone(),
            mode: "oauth".into(),
            resource: secure_url(&config.url)?
                .host_str()
                .unwrap_or_default()
                .into(),
            state: State::Starting,
            account: None,
            scopes: config.scopes.clone(),
            expires_at: None,
            last_use: None,
            last_status: None,
            error: None,
        };
        let (writes, receiver) = mpsc::unbounded_channel();
        let connection = Arc::new(Self {
            enabled: std::sync::atomic::AtomicBool::new(true),
            key: format!("v2/{}", config.name),
            config,
            binding,
            session: Mutex::new(Session {
                epoch: Epoch {
                    number: 0,
                    cancel: CancellationToken::new(),
                },
                tokens: None,
                status,
                revoking: false,
                pending: None,
            }),
            action: AsyncMutex::new(()),
            refresh: AsyncMutex::new(()),
            writes,
        });
        Ok((connection, receiver))
    }
}
