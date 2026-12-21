//! Entra credentials for an Azure storage account, from the pod's workload identity.

use object_store::ClientOptions;
use object_store::azure::{AzureCredentialProvider, MicrosoftAzureBuilder};
use push_domain::DomainResult;

use crate::config::{AzureIdentity, config_error, validate_endpoint};

/// A token provider for `account`, signed in by the variables that Azure sets on a pod
/// (`AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_FEDERATED_TOKEN_FILE`, `AZURE_AUTHORITY_HOST`),
/// or by the managed identity without them. The token is for storage in general, so a service
/// that talks to the account by itself can send it. Nothing is contacted until the first token.
pub fn azure_identity_credentials(
    account: &str,
    lookup: &impl Fn(&str) -> Option<String>,
) -> DomainResult<AzureCredentialProvider> {
    let mut builder = MicrosoftAzureBuilder::new()
        .with_account(account)
        .with_container_name("unused");
    if let Some(authority) = lookup("AZURE_AUTHORITY_HOST") {
        let url = validate_endpoint(&authority, false)?;
        builder = builder
            .with_authority_host(authority.trim_end_matches('/'))
            .with_client_options(ClientOptions::new().with_allow_http(url.scheme() == "http"));
    }
    builder = match azure_identity(lookup)? {
        AzureIdentity::Managed { client_id } => {
            builder = builder.with_credential_type("managed_identity");
            match client_id {
                Some(client_id) => builder.with_client_id(client_id),
                None => builder,
            }
        }
        AzureIdentity::Workload {
            client_id,
            tenant_id,
            token_file,
        } => builder
            .with_credential_type("workload_identity")
            .with_client_id(client_id)
            .with_tenant_id(tenant_id)
            .with_federated_token_file(token_file.to_str().ok_or_else(config_error)?),
    };
    let store = builder.build().map_err(|_| config_error())?;
    Ok(store.credentials().clone())
}

/// The identity the variables name: a workload identity with a federated token file, or else
/// the managed identity.
pub(crate) fn azure_identity(
    lookup: &impl Fn(&str) -> Option<String>,
) -> DomainResult<AzureIdentity> {
    let client_id = lookup("AZURE_CLIENT_ID");
    match lookup("AZURE_FEDERATED_TOKEN_FILE") {
        Some(token_file) => Ok(AzureIdentity::Workload {
            client_id: client_id.ok_or_else(config_error)?,
            tenant_id: lookup("AZURE_TENANT_ID").ok_or_else(config_error)?,
            token_file: token_file.into(),
        }),
        None => Ok(AzureIdentity::Managed { client_id }),
    }
}
