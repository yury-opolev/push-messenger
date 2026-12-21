use super::{Path, TrayConfig, TrayState};
use std::collections::HashMap;

pub(super) fn load_diagnostics_config(
    path: &Path,
    default_dir: &Path,
) -> Result<(TrayState, push_tray_core::diagnostics::Handle), String> {
    load_diagnostics_config_with(path, default_dir, push_tray_core::diagnostics::init)
}

fn load_diagnostics_config_with<H>(
    path: &Path,
    default_dir: &Path,
    mut initialize: impl FnMut(&Path, Option<push_tray_core::diagnostics::Config>) -> Result<H, String>,
) -> Result<(TrayState, H), String> {
    let mut state = load_config(path, default_dir);
    let config = state.config.diagnostics.clone();
    let log = default_dir.with_file_name("tray.log");
    let diagnostics = match initialize(&log, config.clone()) {
        Ok(diagnostics) => diagnostics,
        Err(error)
            if config.is_some() && error == "Diagnostics deadline must be within seven days." =>
        {
            state.config_error = Some(match state.config_error.take() {
                Some(previous) => format!("{previous}; {error}"),
                None => error,
            });
            initialize(&log, None)?
        }
        Err(error) => return Err(error),
    };
    Ok((state, diagnostics))
}

/// Unreadable config stays untouched while the default bridge remains supervised.
fn load_config(path: &Path, default_dir: &Path) -> TrayState {
    let (config, config_error, config_writable) = match TrayConfig::load(path) {
        Ok(mut config) => {
            let error = if config.ensure_default(default_dir) {
                config.save(path).err().map(|error| error.to_string())
            } else {
                None
            };
            (config, error, true)
        }
        Err(error) => {
            let mut config = TrayConfig::default();
            config.ensure_default(default_dir);
            (config, Some(error.to_string()), false)
        }
    };
    TrayState {
        config,
        config_error,
        config_writable,
        found: Vec::new(),
        tray_autostart: false,
        switching: false,
        selected: None,
        page_reduce_motion: false,
        menu_lines: HashMap::new(),
    }
}

#[cfg(test)]
mod tests;
