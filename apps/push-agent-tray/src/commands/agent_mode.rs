//! The commands behind "Default mode" on the Settings tab. The bridge changes its own
//! `config.json` (`push_tray_core::agent_mode`) and reads it when it starts.

use std::time::Duration;

use push_tray_core::agent_mode::{self, ModeSetting};
use push_tray_core::menu::{AgentAction, enabled};
use push_tray_core::supervisor::{self, Command, InstanceView};
use tauri::async_runtime::spawn_blocking;

use super::{AppHandle, Manager, Shell, WebviewWindow, agent, main_only};

/// How long the bridge may take to write the file.
const SET_LIMIT: Duration = Duration::from_secs(10);
/// How often a bridge that stops is looked at, and how often at most. The supervisor kills
/// it before that time is over.
const STOP_POLL: Duration = Duration::from_millis(200);
const STOP_POLLS: usize = 300;

const GENERAL: &str = "The mode could not be changed. Try again.";
const NOT_STOPPED: &str = "The agent did not stop in time. Start it again from Overview.";

fn is_running(view: &InstanceView) -> bool {
    enabled(view, AgentAction::Stop)
}

/// Saves the setting; whether the agent runs, and so still works in the earlier mode.
#[tauri::command]
pub(super) async fn set_agent_mode(
    window: WebviewWindow,
    app: AppHandle,
    id: String,
    setting: ModeSetting,
) -> Result<bool, String> {
    main_only(&window)?;
    let view = agent(&app, &id)?;
    let is_running = is_running(&view);
    let tray = std::env::current_exe().map_err(|_| GENERAL.to_owned())?;
    let bridge = supervisor::bridge_exe_next_to(&tray);
    spawn_blocking(move || agent_mode::set(&bridge, &view.dir, setting, SET_LIMIT))
        .await
        .map_err(|_| GENERAL.to_owned())??;
    Ok(is_running)
}

/// Stops the agent's bridge and starts it again. It goes on when the window closes, so the
/// agent is not left stopped.
#[tauri::command]
pub(super) async fn restart_agent(
    window: WebviewWindow,
    app: AppHandle,
    id: String,
) -> Result<(), String> {
    main_only(&window)?;
    let view = agent(&app, &id)?;
    if is_running(&view) {
        app.state::<Shell>().send(Command::Stop(view.dir.clone()))?;
        wait_until_stopped(&app, &id).await?;
    }
    app.state::<Shell>().send(Command::Start(view.dir))
}

async fn wait_until_stopped(app: &AppHandle, id: &str) -> Result<(), String> {
    for _ in 0..STOP_POLLS {
        tokio::time::sleep(STOP_POLL).await;
        if enabled(&agent(app, id)?, AgentAction::Start) {
            return Ok(());
        }
    }
    Err(NOT_STOPPED.to_owned())
}
