#[cfg(windows)]
pub(super) fn list(service: &str, group: Option<&str>) -> Result<Vec<String>, String> {
    super::windows::list(service, group)
}

#[cfg(target_os = "macos")]
pub(super) fn list(service: &str, _group: Option<&str>) -> Result<Vec<String>, String> {
    use security_framework::item::{ItemClass, ItemSearchOptions, Limit};
    let items = ItemSearchOptions::new()
        .class(ItemClass::generic_password())
        .service(service)
        .load_attributes(true)
        .load_data(false)
        .limit(Limit::All)
        .search();
    let items = match items {
        Ok(items) => items,
        Err(error) if error.code() == -25300 => return Ok(Vec::new()),
        Err(_) => return Err("OS secure store unavailable".into()),
    };
    items
        .into_iter()
        .map(|item| {
            item.simplify_dict()
                .and_then(|mut attributes| attributes.remove("acct"))
                .ok_or_else(|| "OS secure store unavailable".into())
        })
        .collect()
}

#[cfg(target_os = "linux")]
pub(super) fn list(service: &str, _group: Option<&str>) -> Result<Vec<String>, String> {
    use dbus_secret_service::{EncryptionType, SecretService};
    use std::collections::HashMap;
    let service_client =
        SecretService::connect(EncryptionType::Dh).map_err(|_| "OS secure store unavailable")?;
    let items = service_client
        .search_items(HashMap::from([("service", service)]))
        .map_err(|_| "OS secure store unavailable")?;
    items
        .unlocked
        .into_iter()
        .chain(items.locked)
        .map(|item| {
            item.get_attributes()
                .map_err(|_| "OS secure store unavailable")?
                .remove("username")
                .ok_or_else(|| "OS secure store unavailable".into())
        })
        .collect()
}
