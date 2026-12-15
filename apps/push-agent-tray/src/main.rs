//! push-agent-tray: a tray icon that supervises the push-agent-bridge instances on this
//! machine, with a management window. The logic lives in `push-tray-core`; this is the
//! Tauri shell around it.
//!
//! `--autostart` (how the Run key or the XDG entry starts it) changes nothing: the tray
//! always starts the instances marked autostart.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod commands;
mod theme;
mod window;

fn main() {
    let args: Vec<_> = std::env::args_os()
        .skip(1)
        .map(|arg| {
            arg.into_string()
                .map_err(|_| "Invalid tray command arguments.".to_owned())
        })
        .collect::<Result<_, _>>()
        .unwrap_or_else(|message| callback_exit(Err(message)));
    if args.first().is_some_and(|a| a == "--oauth-callback") {
        let result = if args.len() == 2 {
            relay_callback(&args[1])
        } else {
            Err("Invalid OAuth callback invocation.".into())
        };
        callback_exit(result);
    }
    if args == ["--unregister-oauth-handlers"] {
        let result = std::env::current_exe()
            .map_err(|_| "Cannot locate tray executable.".to_owned())
            .and_then(|exe| {
                push_tray_core::connections::push_mcp_connections::protocol::Registrations::new(
                    app::protocol_directory(),
                    exe,
                )
                .retain(&[])
            });
        callback_exit(result);
    }
    #[cfg(target_os = "macos")]
    if std::env::var_os("PUSH_TRAY_OAUTH_RELAY").is_some() {
        push_tray_core::connections::push_mcp_connections::protocol::run_callback_receiver(|uri| {
            callback_exit(uri.and_then(|uri| relay_callback(&uri)))
        });
    }
    app::run();
}

fn relay_callback(uri: &str) -> Result<(), String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "Cannot connect to the tray.".to_owned())
        .and_then(|runtime| {
            runtime.block_on(push_tray_core::connections::push_mcp_connections::relay_callback(uri))
        })
}

fn callback_exit(result: Result<(), String>) -> ! {
    if let Err(message) = result {
        eprintln!("push-agent-tray: {message}");
        rfd::MessageDialog::new()
            .set_title("push-agent-tray")
            .set_description(&message)
            .set_level(rfd::MessageLevel::Warning)
            .show();
        std::process::exit(1);
    }
    std::process::exit(0);
}
