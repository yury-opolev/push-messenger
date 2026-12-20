use super::{AppHandle, Manager, Shell, WebviewWindow, main_only};
use push_tray_core::diagnostics::{Config, Level, Status};

#[tauri::command]
pub(super) async fn diagnostics_view(
    window: WebviewWindow,
    app: AppHandle,
) -> Result<Status, String> {
    main_only(&window)?;
    app.state::<Shell>().diagnostics.status()
}

#[tauri::command]
pub(super) async fn set_diagnostics(
    window: WebviewWindow,
    app: AppHandle,
    enabled: bool,
) -> Result<(), String> {
    main_only(&window)?;
    let shell = app.state::<Shell>();
    let _action = shell.diagnostics_actions.lock().await;
    let config = enabled.then(|| Config {
        level: Level::Verbose,
        until: push_tray_core::connections::push_mcp_connections::runtime::now()
            .saturating_add(24 * 3600),
    });
    persist_diagnostics(&shell.diagnostics, config, |config| {
        shell.edit_config(|stored| {
            stored.diagnostics = config;
            Ok(true)
        })
    })
}

fn persist_diagnostics(
    diagnostics: &push_tray_core::diagnostics::Handle,
    config: Option<Config>,
    persist: impl FnOnce(Option<Config>) -> Result<bool, String>,
) -> Result<(), String> {
    if !persist(config.clone())? {
        return Err("Diagnostics configuration was not saved.".into());
    }
    diagnostics.configure(config)?;
    Ok(())
}

#[tauri::command]
pub(super) async fn connection_diagnostics(
    window: WebviewWindow,
    app: AppHandle,
    name: String,
    limit: usize,
) -> Result<String, String> {
    main_only(&window)?;
    if !(1..=200).contains(&limit) {
        return Err("Copy between 1 and 200 diagnostic records.".into());
    }
    let shell = app.state::<Shell>();
    let known = shell
        .connections
        .get()
        .is_some_and(|manager| manager.statuses().iter().any(|status| status.name == name));
    if !known {
        return Err("Unknown connection.".into());
    }
    let handle = shell.diagnostics.clone();
    tauri::async_runtime::spawn_blocking(move || handle.copy(&name, limit))
        .await
        .map_err(|_| "Cannot read diagnostic records.".to_owned())?
}

#[cfg(test)]
mod tests;
