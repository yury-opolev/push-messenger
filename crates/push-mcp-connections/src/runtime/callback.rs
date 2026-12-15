use super::*;
use subtle::ConstantTimeEq;

pub(super) struct Pending {
    pub redirect: url::Url,
    pub state: oauth2::CsrfToken,
    pub generation: u64,
    pub deadline: tokio::time::Instant,
    pub sender: oneshot::Sender<Result<String, String>>,
}

fn callback_code(uri: &url::Url, expected: &url::Url, state: &str) -> Result<String, String> {
    let mut base = uri.clone();
    base.set_query(None);
    if &base != expected || uri.fragment().is_some() || uri.as_str().len() > 16 * 1024 {
        return Err("OAuth callback redirect mismatch".into());
    }
    let query = uri.query().unwrap_or("").as_bytes();
    for (offset, byte) in query.iter().enumerate() {
        if *byte == b'%'
            && (query.get(offset + 1).is_none_or(|b| !b.is_ascii_hexdigit())
                || query.get(offset + 2).is_none_or(|b| !b.is_ascii_hexdigit()))
        {
            return Err("Invalid callback percent encoding".into());
        }
    }
    let pairs: Vec<_> = uri.query_pairs().collect();
    let mut params = BTreeMap::new();
    for (key, value) in pairs {
        if value.contains('\u{fffd}')
            || !["state", "code", "error", "error_description"].contains(&key.as_ref())
            || params
                .insert(key.into_owned(), value.into_owned())
                .is_some()
        {
            return Err("Unexpected or duplicate OAuth callback parameters".into());
        }
    }
    let received = params.get("state").ok_or("Missing OAuth callback state")?;
    if !bool::from(received.as_bytes().ct_eq(state.as_bytes())) {
        return Err("OAuth callback state mismatch".into());
    }
    if let Some(error) = params.get("error") {
        if params.contains_key("code") || error.is_empty() || error.len() > 256 {
            return Err("Invalid OAuth error response".into());
        }
        let description = params
            .get("error_description")
            .map(String::as_str)
            .unwrap_or("");
        let display: String = format!("{error}: {description}")
            .chars()
            .filter(|c| !c.is_control())
            .take(512)
            .collect();
        return Err(format!("Authorization refused: {display}"));
    }
    if params.contains_key("error_description") {
        return Err("Invalid OAuth callback parameters".into());
    }
    params
        .remove("code")
        .filter(|c| {
            !c.is_empty() && c.len() <= 4096 && c.is_ascii() && !c.chars().any(char::is_control)
        })
        .ok_or_else(|| "Missing or invalid authorization code".into())
}

impl Manager {
    pub(super) fn accept_callback(&self, value: &str) -> bool {
        let accepted = self.route_callback(value);
        if !accepted {
            eprintln!(
                "push-agent-tray: rejected OAuth callback (invalid, expired, duplicate or no pending sign-in)"
            );
        }
        accepted
    }

    fn route_callback(&self, value: &str) -> bool {
        if value.len() > 16 * 1024 || value.chars().any(char::is_control) {
            return false;
        }
        let Ok(uri) = url::Url::parse(value) else {
            return false;
        };
        if crate::private_redirect(value.split('?').next().unwrap_or("")).is_err() {
            return false;
        }
        let states: Vec<_> = uri.query_pairs().filter(|(k, _)| k == "state").collect();
        if states.len() != 1 {
            return false;
        }
        for connection in self.connections.values() {
            let mut session = lock(&connection.session);
            let Some(pending) = session.pending.as_ref() else {
                continue;
            };
            if pending.deadline <= tokio::time::Instant::now()
                || pending.generation != session.epoch.number
                || session.epoch.cancel.is_cancelled()
                || !bool::from(
                    states[0]
                        .1
                        .as_bytes()
                        .ct_eq(pending.state.secret().as_bytes()),
                )
            {
                continue;
            }
            let mut base = uri.clone();
            base.set_query(None);
            if base != pending.redirect
                || crate::redirect::raw_uri_path(value) != Some(pending.redirect.path())
            {
                return false;
            }
            let pending = session.pending.take().expect("checked pending");
            let result = callback_code(&uri, &pending.redirect, pending.state.secret());
            if result.is_err() {
                eprintln!(
                    "push-agent-tray: OAuth callback returned an authorization error or invalid parameters"
                );
            }
            return pending.sender.send(result).is_ok();
        }
        false
    }
}

pub(super) async fn loopback(
    listener: tokio::net::TcpListener,
    redirect: &str,
    state: &str,
) -> Result<String, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut stream, _) = listener.accept().await.map_err(|_| "callback failed")?;
    drop(listener);
    let mut request = Vec::new();
    loop {
        let byte = tokio::time::timeout(Duration::from_secs(5), stream.read_u8())
            .await
            .map_err(|_| "callback timed out")?
            .map_err(|_| "callback failed")?;
        request.push(byte);
        if request.ends_with(b"\r\n\r\n") {
            break;
        }
        if request.len() > 16 * 1024 {
            return Err("callback too large".into());
        }
    }
    let result = (|| {
        let expected = url::Url::parse(redirect).map_err(|_| "invalid redirect")?;
        let request = std::str::from_utf8(&request).map_err(|_| "invalid callback")?;
        let mut lines = request.split("\r\n");
        let target = lines
            .next()
            .unwrap_or("")
            .strip_prefix("GET ")
            .and_then(|s| s.strip_suffix(" HTTP/1.1"))
            .ok_or("invalid callback")?;
        if !target.starts_with('/') || target.starts_with("//") {
            return Err("invalid callback target".into());
        }
        if target.split(['?', '#']).next() != Some(expected.path()) {
            return Err("OAuth callback path mismatch".into());
        }
        let origin = &expected[..url::Position::BeforePath];
        let uri = url::Url::parse(&format!("{origin}{target}")).map_err(|_| "invalid callback")?;
        let headers: Vec<_> = lines
            .filter(|l| !l.is_empty())
            .map(|l| l.split_once(':').ok_or("invalid callback header"))
            .collect::<Result<_, _>>()?;
        let hosts: Vec<_> = headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("host"))
            .collect();
        if hosts.len() != 1
            || hosts[0].1.trim() != &expected[url::Position::BeforeHost..url::Position::AfterPort]
            || headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("origin"))
        {
            return Err("invalid callback host or origin".into());
        }
        callback_code(&uri, &expected, state)
    })();
    let status = if result.is_ok() {
        "200 OK"
    } else {
        "403 Forbidden"
    };
    let _ = stream
        .write_all(
            format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
                .as_bytes(),
        )
        .await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callback_parameters_are_strict_and_do_not_reflect_codes() {
        let expected = url::Url::parse("com.push-messenger.test://auth/callback").unwrap();
        for suffix in [
            "state=correct&code=secret&extra=value",
            "state=correct&code=secret&code=another",
            "state=correct&state=correct&code=secret",
            "state=wrong&code=secret",
            "state=correct&code=secret&error=denied",
            "state=correct&code=%GG",
            "state=correct&code=%FF",
            "state=correct&error_description=not-an-error&code=secret",
        ] {
            let uri = url::Url::parse(&format!("{expected}?{suffix}")).unwrap();
            let error = callback_code(&uri, &expected, "correct").unwrap_err();
            assert!(!error.contains("secret"));
        }
    }
}
