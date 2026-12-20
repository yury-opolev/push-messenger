use super::*;
use diagnostics::{Details, Outcome, Stage};

impl Manager {
    pub(super) async fn initialize(self: Arc<Self>, c: Arc<Connection>, epoch: Epoch) {
        let future = async {
            let credential = self.restore_credential(&c).await?;
            let tokens = Tokens {
                access_token: String::new(),
                refresh_token: Some(credential.refresh_token.clone()),
                expires_at: 0,
                account: credential.account.clone(),
                scopes: credential.scopes.clone(),
                metadata: credential.metadata.clone(),
                client_id: credential.client_id.clone(),
                resource: credential.resource.clone(),
                id_token: None,
            };
            {
                let mut session = lock(&c.session);
                check(&session, &epoch)?;
                session.tokens = Some(tokens);
            }
            self.access(&c, &epoch, true).await.map(|_| ())
        };
        let result: Result<(), String> = tokio::select! {
            _=epoch.cancel.cancelled()=>return, result=future=>result
        };
        if let Err(error) = result {
            self.fail(
                &c,
                &epoch,
                store::public_error(&error)
                    .unwrap_or("silent acquisition failed; sign in from the tray"),
            );
        }
    }

    async fn restore_credential(&self, c: &Connection) -> Result<Credential, String> {
        let index = store::store_result(Stage::IndexRead, self.store.get(&c.key).await)?;
        let Some(account_key) = index else {
            diagnostics::emit(Stage::IndexRead, Outcome::Refused, Details::default());
            return Err("sign in from the tray".into());
        };
        if !account_key.starts_with(&format!("{}/", c.key)) {
            diagnostics::emit(Stage::IndexRead, Outcome::Failed, Details::default());
            return Err("invalid stored account".into());
        }
        let record = store::store_result(Stage::RecordRead, self.store.get(&account_key).await)?;
        let Some(record) = record else {
            diagnostics::emit(Stage::RecordRead, Outcome::Failed, Details::default());
            return Err("missing stored credential".into());
        };
        let value = zeroize::Zeroizing::new(record);
        let credential: Credential = store::store_result(
            Stage::RecordRead,
            serde_json::from_str(&value).map_err(|_| "invalid stored credential".into()),
        )?;
        store::store_result(Stage::BindingCheck, credential.metadata.validate())?;
        let valid = credential.binding == c.binding
            && credential.client_id == c.config.client_id
            && credential.resource.as_deref() == c.config.resource_indicator();
        diagnostics::emit(
            Stage::BindingCheck,
            if valid { Outcome::Ok } else { Outcome::Failed },
            Details {
                error: (!valid).then_some(diagnostics::ErrorKind::BindingMismatch),
                rejected_field: (!valid).then_some(diagnostics::RejectedField::Binding),
                ..Details::default()
            },
        );
        if !valid {
            return Err("stored credential does not match configuration".into());
        }
        Ok(credential)
    }
}
