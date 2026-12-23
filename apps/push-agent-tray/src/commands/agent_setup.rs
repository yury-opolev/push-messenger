//! The commands of the "Add agent…" form. The tray never touches a key or a token: it asks
//! the bridge to set the agent up (`push_tray_core::agent_setup`) and then adds the folder
//! the way "Add agent folder…" does.

use std::path::{Path, PathBuf};
use std::time::Duration;

use push_bridge_control::instance_id;
use push_tray_core::agent_mode::ModeSetting;
use push_tray_core::agent_setup::{self, SetupForm};
use push_tray_core::supervisor::Command;
use push_tray_core::{paths, supervisor};
use serde::{Deserialize, Serialize};
use tauri_plugin_dialog::DialogExt;

use super::{AppHandle, Manager, Shell, WebviewWindow, main_only};
use crate::app;

/// How long the bridge may take to set an agent up. The core may wait two seconds more after
/// it kills the program, so the whole stays within the 60 seconds the form promises.
const SETUP_LIMIT: Duration = Duration::from_secs(58);

const GENERAL: &str = "The agent could not be connected. Try again.";

/// What the form shows before it is filled in.
#[derive(Serialize)]
pub(super) struct SetupInfo {
    plain_key: bool,
}

/// The new agent, as the page learns of it.
#[derive(Serialize)]
pub(super) struct Added {
    id: String,
    thumbprint: String,
}

/// The form as the page sends it. It holds the one-time code, so it has no `Debug`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct SetupFormJson {
    code: String,
    server: String,
    name: String,
    work_folder: String,
    coda: String,
    mode: ModeSetting,
}

impl SetupFormJson {
    /// The core's form. A space around the name or the folder is not part of it.
    fn into_form(self) -> SetupForm {
        SetupForm {
            code: self.code,
            server: self.server,
            name: self.name.trim().to_owned(),
            work_folder: PathBuf::from(self.work_folder.trim()),
            coda: self.coda,
            mode: self.mode,
        }
    }
}

/// Why the form cannot be used now, if it cannot: the tray's own file may not be changed.
fn check_allowed(app: &AppHandle) -> Result<(), String> {
    app.state::<Shell>().refusal().map_or(Ok(()), Err)
}

/// Whether the agent's key will be a plain file: only Windows has a key store.
fn has_plain_key() -> bool {
    !cfg!(windows)
}

/// What the person is told when the agent is connected but the tray could not add it.
fn not_added_sentence(folder: &Path) -> String {
    format!(
        "The agent is connected, but the tray could not add it. Use Add agent folder… and pick {}.",
        folder.display()
    )
}

/// The folder could not be added. When it is in the tray already (added by hand after an
/// earlier try), the agent is there and the setup is done. Otherwise the person is told what
/// to do.
fn after_refused_add(is_listed: bool, folder: &Path, thumbprint: String) -> Result<Added, String> {
    if is_listed {
        Ok(Added {
            id: instance_id(folder),
            thumbprint,
        })
    } else {
        Err(not_added_sentence(folder))
    }
}

/// [`after_refused_add`] for the tray's own list. A listed agent that was added before it was
/// enrolled has stopped, so it is started now.
fn already_listed(app: &AppHandle, folder: &Path, thumbprint: String) -> Result<Added, String> {
    let shell = app.state::<Shell>();
    let listed = shell.view(&instance_id(folder));
    if let Some(view) = &listed {
        shell.send(Command::Start(view.dir.clone())).ok();
    }
    after_refused_add(listed.is_some(), folder, thumbprint)
}

#[tauri::command]
pub(super) async fn agent_setup_info(
    window: WebviewWindow,
    app: AppHandle,
) -> Result<SetupInfo, String> {
    main_only(&window)?;
    check_allowed(&app)?;
    Ok(SetupInfo {
        plain_key: has_plain_key(),
    })
}

/// The folder the agent works in, as the person picks it (none when cancelled).
#[tauri::command]
pub(super) async fn pick_work_folder(
    window: WebviewWindow,
    app: AppHandle,
) -> Result<Option<String>, String> {
    main_only(&window)?;
    check_allowed(&app)?;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("Folder the agent works in")
        .pick_folder(move |folder| {
            let _ = sender.send(folder.and_then(|folder| folder.into_path().ok()));
        });
    let Some(folder) = receiver.await.ok().flatten() else {
        return Ok(None);
    };
    folder
        .to_str()
        .map(|text| Some(text.to_owned()))
        .ok_or_else(|| "That folder's name cannot be used.".to_owned())
}

/// Asks the bridge to set the agent up, then adds its folder as "Add agent folder…" does.
/// When the agent is connected but the folder cannot be added, the answer says so and
/// names the folder.
#[tauri::command]
pub(super) async fn set_up_agent(
    window: WebviewWindow,
    app: AppHandle,
    form: SetupFormJson,
) -> Result<Added, String> {
    main_only(&window)?;
    check_allowed(&app)?;
    let bridge = std::env::current_exe()
        .map(|tray| supervisor::bridge_exe_next_to(&tray))
        .map_err(|_| GENERAL.to_owned())?;
    let form = form.into_form();
    let (folder, thumbprint) = tauri::async_runtime::spawn_blocking(move || {
        agent_setup::set_up(&bridge, &paths::agents_dir(), &form, SETUP_LIMIT)
    })
    .await
    .map_err(|_| GENERAL.to_owned())??;
    match app::add_dir(&app, &folder).await {
        Ok(id) => Ok(Added { id, thumbprint }),
        Err(_) => already_listed(&app, &folder, thumbprint),
    }
}

#[cfg(test)]
mod tests;
