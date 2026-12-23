use super::{Invoke, Wry};

pub(super) fn handler() -> impl Fn(Invoke<Wry>) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        super::window_view,
        super::agent_view,
        super::act,
        super::open_folder,
        super::open_config,
        super::open_log,
        super::log_tail,
        super::peek,
        super::open_messenger,
        super::set_agent_setting,
        super::set_global_setting,
        super::remove_agent,
        super::add_folder,
        super::agent_mode::set_agent_mode,
        super::agent_mode::restart_agent,
        super::agent_setup::agent_setup_info,
        super::agent_setup::pick_work_folder,
        super::agent_setup::set_up_agent,
        super::set_start_at_logon,
        super::switch_over,
        super::quit,
        super::report_motion,
        super::connections_view,
        super::connection_action,
        super::diagnostics::diagnostics_view,
        super::diagnostics::set_diagnostics,
        super::diagnostics::connection_diagnostics,
    ]
}
