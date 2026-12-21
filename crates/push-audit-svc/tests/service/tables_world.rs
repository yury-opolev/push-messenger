//! Azurite's table service, in a container that this test starts. The image is pinned by
//! digest, and each world has an account key of its own, made at random, so no key is in the
//! repository.

use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use push_audit_svc::archive::Stores;
use push_audit_svc::hot::Hot;
use push_audit_svc::hot::tables::{AzureTables, TableStore, TablesCredential};
use testcontainers_modules::testcontainers::core::{ContainerPort, WaitFor};
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, GenericImage, ImageExt};
use url::Url;

/// The Azurite image: its tag, and the digest of its multi-platform index. CI scans this
/// reference, so keep the two on one line.
pub const IMAGE: &str = "mcr.microsoft.com/azure-storage/azurite";
pub const TAG: &str =
    "3.38.0@sha256:c26024d62bf4a5b88a40968afd217234c00e1fc9a4790dc6105d1ca7979f6eec";

const ACCOUNT: &str = "pushaudit";

pub struct TablesWorld {
    _container: ContainerAsync<GenericImage>,
    store: Arc<AzureTables>,
}

impl TablesWorld {
    pub async fn new() -> TablesWorld {
        let key = STANDARD.encode(rand::random::<[u8; 64]>());
        let image = GenericImage::new(IMAGE, TAG)
            .with_exposed_port(ContainerPort::Tcp(10002))
            .with_wait_for(WaitFor::message_on_stdout("successfully listens"));
        let container = image
            .with_cmd([
                "azurite-table",
                "--tableHost",
                "0.0.0.0",
                "--inMemoryPersistence",
                "--loose",
                "--skipApiVersionCheck",
            ])
            .with_env_var("AZURITE_ACCOUNTS", format!("{ACCOUNT}:{key}"))
            .start()
            .await
            .expect("start an Azurite container (is Docker running?)");
        let port = container.get_host_port_ipv4(10002).await.unwrap();
        let endpoint = Url::parse(&format!("http://127.0.0.1:{port}/{ACCOUNT}")).unwrap();
        let credential = TablesCredential::shared_key(ACCOUNT, &key).unwrap();
        TablesWorld {
            _container: container,
            store: Arc::new(AzureTables::new(endpoint, credential).unwrap()),
        }
    }

    pub fn store(&self) -> Arc<dyn TableStore> {
        self.store.clone()
    }

    /// The hot store over this account, with `stores` for the lines that are kept by reference.
    pub fn hot(&self, stores: &Stores) -> Hot {
        Hot::tables(self.store(), stores.clone())
    }

    /// Deletes every table, as a lost account does.
    pub async fn wipe(&self) {
        for name in self.store.list_tables("pushaudit").await.unwrap() {
            self.store.delete_table(&name).await.unwrap();
        }
    }
}
