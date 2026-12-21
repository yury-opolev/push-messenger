use super::*;
use crate::CallbackOutcome;
use subtle::ConstantTimeEq;

pub(super) struct Pending {
    pub redirect: url::Url,
    pub issuer: String,
    pub state: oauth2::CsrfToken,
    pub generation: u64,
    pub deadline: tokio::time::Instant,
    pub span: tracing::Span,
    pub sender: oneshot::Sender<Result<String, String>>,
}

fn equivalent_path(path: &str, expected: &url::Url) -> bool {
    path == expected.path()
        || (expected.has_host()
            && !["http", "https"].contains(&expected.scheme())
            && ["", "/"].contains(&path)
            && ["", "/"].contains(&expected.path()))
}

fn matching_redirect(uri: &url::Url, expected: &url::Url) -> bool {
    let mut base = uri.clone();
    base.set_query(None);
    if equivalent_path(base.path(), expected) {
        base.set_path(expected.path());
    }
    &base == expected && uri.fragment().is_none()
}

enum CallbackValue {
    Code(String),
    ProviderError {
        display: String,
        detail: Box<diagnostics::Details>,
    },
}

fn provider_error(error: &str, description: &str, uri: &url::Url) -> CallbackValue {
    let display: String = format!("{error}: {description}")
        .chars()
        .filter(|character| !character.is_control())
        .take(512)
        .collect();
    let display = format!("Authorization refused: {display}");
    let ids: BTreeMap<_, _> = uri
        .query_pairs()
        .filter(|(key, _)| ["trace_id", "correlation_id"].contains(&key.as_ref()))
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    let mut detail = diagnostics::Details::provider(
        &json!({
            "error": error, "error_description": description,
            "trace_id": ids.get("trace_id"), "correlation_id": ids.get("correlation_id"),
        }),
        400,
    );
    detail.http_status = None;
    detail.callback_outcome = Some(CallbackOutcome::ProviderError);
    CallbackValue::ProviderError {
        display,
        detail: Box::new(detail),
    }
}

fn callback_result(value: CallbackValue) -> (CallbackOutcome, Result<String, String>) {
    match value {
        CallbackValue::Code(code) => (CallbackOutcome::Accepted, Ok(code)),
        CallbackValue::ProviderError { display, detail } => {
            diagnostics::emit(
                diagnostics::Stage::Callback,
                diagnostics::Outcome::Refused,
                *detail,
            );
            (CallbackOutcome::ProviderError, Err(display))
        }
    }
}

fn parse_callback(
    uri: &url::Url,
    expected: &url::Url,
    state: &str,
    issuer: &str,
) -> Result<CallbackValue, CallbackOutcome> {
    if !matching_redirect(uri, expected) {
        return Err(CallbackOutcome::RedirectMismatch);
    }
    if uri.as_str().len() > 16 * 1024 {
        return Err(CallbackOutcome::InvalidParameters);
    }
    if !crate::redirect::valid_percent_encoding(uri.query().unwrap_or("")) {
        return Err(CallbackOutcome::InvalidParameters);
    }
    let mut params = BTreeMap::new();
    for (index, (key, value)) in uri.query_pairs().enumerate() {
        if index >= 32 {
            return Err(CallbackOutcome::InvalidParameters);
        }
        if ![
            "state",
            "code",
            "error",
            "error_description",
            "error_uri",
            "iss",
        ]
        .contains(&key.as_ref())
        {
            continue;
        }
        if value.contains('\u{fffd}')
            || params
                .insert(key.into_owned(), value.into_owned())
                .is_some()
        {
            return Err(CallbackOutcome::InvalidParameters);
        }
    }
    let received = params
        .get("state")
        .ok_or(CallbackOutcome::InvalidParameters)?;
    if !bool::from(received.as_bytes().ct_eq(state.as_bytes())) {
        return Err(CallbackOutcome::StateMismatch);
    }
    if params.get("iss").is_some_and(|received| received != issuer) {
        return Err(CallbackOutcome::InvalidParameters);
    }
    if let Some(error) = params.get("error") {
        if params.contains_key("code") || error.is_empty() || error.len() > 256 {
            return Err(CallbackOutcome::InvalidParameters);
        }
        let description = params
            .get("error_description")
            .map(String::as_str)
            .unwrap_or("");
        return Ok(provider_error(error, description, uri));
    }
    if params.contains_key("error_description") {
        return Err(CallbackOutcome::InvalidParameters);
    }
    params
        .remove("code")
        .filter(|c| {
            !c.is_empty() && c.len() <= 4096 && c.is_ascii() && !c.chars().any(char::is_control)
        })
        .map(CallbackValue::Code)
        .ok_or(CallbackOutcome::InvalidParameters)
}

fn callback_code(
    uri: &url::Url,
    expected: &url::Url,
    state: &str,
    issuer: &str,
) -> Result<String, String> {
    let parsed = parse_callback(uri, expected, state, issuer);
    let outcome = match &parsed {
        Ok(CallbackValue::Code(_)) => CallbackOutcome::Accepted,
        Ok(CallbackValue::ProviderError { .. }) => CallbackOutcome::ProviderError,
        Err(reason) => *reason,
    };
    report_callback(outcome);
    callback_result(parsed.map_err(|reason| reason.message().to_owned())?).1
}

fn report_callback(outcome: CallbackOutcome) {
    let rejected_field = match outcome {
        CallbackOutcome::StateMismatch => Some(diagnostics::RejectedField::State),
        CallbackOutcome::RedirectMismatch => Some(diagnostics::RejectedField::Redirect),
        CallbackOutcome::InvalidParameters => Some(diagnostics::RejectedField::Parameters),
        _ => None,
    };
    diagnostics::emit(
        diagnostics::Stage::Callback,
        if outcome.accepted() {
            diagnostics::Outcome::Ok
        } else {
            diagnostics::Outcome::Refused
        },
        diagnostics::Details {
            callback_outcome: Some(outcome),
            rejected_field,
            ..diagnostics::Details::default()
        },
    );
}

impl Manager {
    #[cfg(test)]
    pub(super) fn accept_callback(&self, value: &str) -> bool {
        self.callback_outcome(value).accepted()
    }

    pub(super) fn callback_outcome(&self, value: &str) -> CallbackOutcome {
        self.callback_span(value).in_scope(|| {
            let outcome = self.route_callback(value);
            tracing::info!(event = "oauth_callback", outcome = ?outcome);
            report_callback(outcome);
            outcome
        })
    }

    fn callback_span(&self, value: &str) -> tracing::Span {
        if value.len() > 16 * 1024 || value.chars().any(char::is_control) {
            return diagnostics::span("", 0);
        }
        let Ok(uri) = url::Url::parse(value) else {
            return diagnostics::span("", 0);
        };
        let states: Vec<_> = uri
            .query_pairs()
            .filter(|(key, _)| key == "state")
            .collect();
        if states.len() != 1 {
            return diagnostics::span("", 0);
        }
        for connection in self.connections.values() {
            let session = lock(&connection.session);
            let Some(pending) = session.pending.as_ref() else {
                continue;
            };
            if bool::from(
                states[0]
                    .1
                    .as_bytes()
                    .ct_eq(pending.state.secret().as_bytes()),
            ) {
                return pending.span.clone();
            }
        }
        diagnostics::span("", 0)
    }

    fn route_callback(&self, value: &str) -> CallbackOutcome {
        if value.len() > 16 * 1024 || value.chars().any(char::is_control) {
            return CallbackOutcome::InvalidParameters;
        }
        let Ok(uri) = url::Url::parse(value) else {
            return CallbackOutcome::InvalidParameters;
        };
        if crate::private_redirect(value.split('?').next().unwrap_or("")).is_err() {
            return CallbackOutcome::RedirectMismatch;
        }
        let states: Vec<_> = uri.query_pairs().filter(|(k, _)| k == "state").collect();
        if states.len() != 1 {
            return CallbackOutcome::InvalidParameters;
        }
        let mut has_pending = false;
        for connection in self.connections.values() {
            let mut session = lock(&connection.session);
            let Some(pending) = session.pending.as_ref() else {
                continue;
            };
            has_pending = true;
            if !bool::from(
                states[0]
                    .1
                    .as_bytes()
                    .ct_eq(pending.state.secret().as_bytes()),
            ) {
                continue;
            }
            if pending.deadline <= tokio::time::Instant::now()
                || pending.generation != session.epoch.number
                || session.epoch.cancel.is_cancelled()
            {
                return CallbackOutcome::Expired;
            }
            if !matching_redirect(&uri, &pending.redirect)
                || !crate::redirect::raw_uri_path(value)
                    .is_some_and(|path| equivalent_path(path, &pending.redirect))
            {
                return CallbackOutcome::RedirectMismatch;
            }
            let result = match parse_callback(
                &uri,
                &pending.redirect,
                pending.state.secret(),
                &pending.issuer,
            ) {
                Ok(result) => result,
                Err(reason) => return reason,
            };
            let (outcome, result) = callback_result(result);
            let pending = session.pending.take().expect("checked pending");
            return if pending.sender.send(result).is_ok() {
                outcome
            } else {
                CallbackOutcome::Expired
            };
        }
        if has_pending {
            CallbackOutcome::StateMismatch
        } else {
            CallbackOutcome::NoPending
        }
    }
}

pub(super) async fn loopback(
    listener: tokio::net::TcpListener,
    redirect: &str,
    state: &str,
    issuer: &str,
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
        callback_code(&uri, &expected, state, issuer)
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
    fn callback_provider_error_logs_known_codes_but_not_description_values() {
        let subscriber = super::super::tests::diagnostic_events::Events::default();
        let records = subscriber.records.clone();
        tracing::subscriber::with_default(subscriber, || {
            let expected = url::Url::parse("com.example.app://auth").unwrap();
            let uri = url::Url::parse(
                "com.example.app://auth?state=correct&error=invalid_target&error_description=AADSTS90009%3A%20TOKEN_SECRET",
            ).unwrap();
            assert!(callback_code(&uri, &expected, "correct", "https://issuer.example").is_err());
        });
        let records = lock(&records);
        assert!(
            records.iter().any(|(stage, detail)| {
                let detail: Value = serde_json::from_str(detail).unwrap();
                stage == "callback"
                    && detail["oauth_error"] == "invalid_target"
                    && detail["oauth_code"] == 90009
            }),
            "callback provider refusal must retain only known error and numeric code: {records:?}"
        );
        assert!(!format!("{records:?}").contains("TOKEN_SECRET"));
    }
    #[test]
    fn callback_code_accepts_only_private_authority_empty_root_equivalence() {
        for configured in ["com.example.app://auth", "com.example.app://auth/"] {
            let expected = url::Url::parse(configured).unwrap();
            for base in ["com.example.app://auth", "com.example.app://auth/"] {
                let uri = url::Url::parse(&format!("{base}?state=correct&code=test")).unwrap();
                assert_eq!(
                    callback_code(&uri, &expected, "correct", "https://issuer.example").unwrap(),
                    "test"
                );
            }
            for base in [
                "com.example.app://auth//",
                "com.example.app://auth/x",
                "com.example.app://other/",
            ] {
                let uri = url::Url::parse(&format!("{base}?state=correct&code=test")).unwrap();
                assert!(
                    callback_code(&uri, &expected, "correct", "https://issuer.example").is_err()
                );
            }
        }
    }
    #[test]
    fn callback_parameters_are_strict_and_do_not_reflect_codes() {
        let expected = url::Url::parse("com.push-messenger.test://auth/callback").unwrap();
        for suffix in [
            "state=correct&code=secret&code=another",
            "state=correct&state=correct&code=secret",
            "state=correct&error=denied&error=denied",
            "state=correct&error=denied&error_description=a&error_description=b",
            "state=correct&error=denied&error_uri=a&error_uri=b",
            "state=correct&code=secret&iss=a&iss=b",
            "state=wrong&code=secret",
            "state=correct&code=secret&error=denied",
            "state=correct&code=%GG",
            "state=correct&code=%FF",
            "state=correct&error_description=not-an-error&code=secret",
        ] {
            let uri = url::Url::parse(&format!("{expected}?{suffix}")).unwrap();
            let error =
                callback_code(&uri, &expected, "correct", "https://issuer.example").unwrap_err();
            assert!(!error.contains("secret"));
        }
    }

    #[test]
    fn callback_extensions_are_ignored_with_total_length_and_parameter_bounds() {
        let expected = url::Url::parse("com.example.app://auth").unwrap();
        let parse = |query: &str| {
            callback_code(
                &url::Url::parse(&format!("{expected}?{query}")).unwrap(),
                &expected,
                "correct",
                "https://issuer.example",
            )
        };
        assert_eq!(
            parse("state=correct&code=test&session_state=UNKNOWN&client_info=UNKNOWN&client_info=OTHER").unwrap(),
            "test"
        );
        let error = parse("state=correct&error=denied&error_description=Refused&error_uri=javascript:UNKNOWN&trace_id=UNKNOWN&session_state=UNKNOWN").unwrap_err();
        assert!(error.contains("Refused") && !error.contains("UNKNOWN"));
        let query = format!("state=correct&code=test{}", "&extension=ignored".repeat(30));
        assert_eq!(parse(&query).unwrap(), "test");
        assert!(parse(&format!("{query}&extension=ignored")).is_err());
        assert!(
            parse(&format!(
                "state=correct&code=test&extension={}",
                "x".repeat(16 * 1024)
            ))
            .is_err()
        );
    }

    #[test]
    fn callback_issuer_is_optional_but_exact_when_present() {
        let expected = url::Url::parse("com.example.app://auth").unwrap();
        for (iss, valid) in [
            (None, true),
            (Some("https://issuer.example"), true),
            (Some("https://issuer.example/"), false),
            (Some("https://other.example"), false),
            (Some(""), false),
        ] {
            for response in ["code=test", "error=denied&error_uri=ignored"] {
                let mut uri =
                    url::Url::parse(&format!("{expected}?state=correct&{response}")).unwrap();
                if let Some(iss) = iss {
                    uri.query_pairs_mut().append_pair("iss", iss);
                }
                assert_eq!(
                    parse_callback(&uri, &expected, "correct", "https://issuer.example").is_ok(),
                    valid
                );
            }
        }
    }

    #[tokio::test]
    async fn loopback_validates_issuer_and_ignores_response_extensions() {
        for (response, valid) in [
            ("code=test&session_state=UNKNOWN_EXTENSION", true),
            ("code=test&iss=https%3A%2F%2Fissuer.example", true),
            ("code=test&iss=https%3A%2F%2Fother.example", false),
            (
                "error=denied&error_description=Refused&error_uri=UNKNOWN_EXTENSION&trace_id=UNKNOWN_EXTENSION",
                false,
            ),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let redirect = format!("http://{}/callback", listener.local_addr().unwrap());
            let request = reqwest::get(format!("{redirect}?state=correct&{response}"));
            let (result, http) = tokio::join!(
                loopback(listener, &redirect, "correct", "https://issuer.example"),
                request
            );
            assert_eq!(result.is_ok(), valid);
            assert_eq!(http.unwrap().status().is_success(), valid);
            if response.starts_with("error=") {
                let error = result.unwrap_err();
                assert!(error.contains("Refused") && !error.contains("UNKNOWN_EXTENSION"));
            }
        }
    }
}
