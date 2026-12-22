use push_store::{DatabaseTarget, EntraDatabase};

use super::*;
use crate::hot::keeper::Limits;
use crate::hot::schema::HotRoles;
use crate::hot::tables::TablesCredential;

fn stores() -> Stores {
    let store = || crate::sink::TrailStore::new(Arc::new(object_store::memory::InMemory::new()));
    Stores {
        locked: store(),
        staging: store(),
        keys: Arc::new(push_blob::keys::LocalKeyWrapper::from_keys([1; 32], None)),
    }
}

fn config(target: Option<HotTarget>) -> HotConfig {
    HotConfig {
        target,
        roles: HotRoles::default(),
        limits: Limits {
            days: 7,
            max_bytes: None,
        },
    }
}

async fn opened(config: &HotConfig) -> Option<Keeper> {
    let shutdown = CancellationToken::new();
    open_keeper(config, None, &stores(), Settings::default(), &shutdown).await
}

#[tokio::test]
async fn a_hot_store_that_is_off_has_no_keeper() {
    assert!(opened(&config(None)).await.is_none());
}

#[tokio::test]
async fn a_database_that_is_down_still_gets_a_keeper_that_opens_on_first_use() {
    let target = DatabaseTarget::Url("postgres://audit@127.0.0.1:1/push_audit".into());

    assert!(
        opened(&config(Some(HotTarget::Postgres(target))))
            .await
            .is_some()
    );
}

#[tokio::test]
async fn a_table_store_gets_a_keeper() {
    let target = TablesTarget {
        account: "pushaudit".into(),
        endpoint: "https://pushaudit.table.core.windows.net".parse().unwrap(),
        credential: TablesCredential::shared_key("pushaudit", "a2V5").unwrap(),
    };

    assert!(
        opened(&config(Some(HotTarget::Tables(target))))
            .await
            .is_some()
    );
}

#[tokio::test]
async fn an_entra_database_without_an_identity_leaves_the_hot_store_off() {
    let target = DatabaseTarget::Entra(EntraDatabase {
        host: "db.example.com".into(),
        port: 5432,
        name: "push_audit".into(),
        user: "push-audit".into(),
        ca_file: None,
    });

    assert!(
        opened(&config(Some(HotTarget::Postgres(target))))
            .await
            .is_none()
    );
}
