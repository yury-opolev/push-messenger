//! The names of this computer and of the server's socket.

/// The socket of the server at `api_url`.
pub fn socket_url_of(api_url: &str) -> String {
    let base = api_url.trim_end_matches('/');
    let socket = match (base.strip_prefix("https://"), base.strip_prefix("http://")) {
        (Some(rest), _) => format!("wss://{rest}"),
        (None, Some(rest)) => format!("ws://{rest}"),
        (None, None) => base.to_owned(),
    };
    format!("{socket}/v1/socket")
}

/// The computer's name, or `push-agent-bridge`.
pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "push-agent-bridge".to_owned())
}
