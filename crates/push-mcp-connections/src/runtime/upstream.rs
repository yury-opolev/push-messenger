use super::*;
use diagnostics::{Details, Outcome, Stage};

struct UpstreamRequest<'a> {
    connection: &'a Connection,
    epoch: &'a Epoch,
    session: &'a AdapterSession,
    message: &'a Value,
}

impl Manager {
    pub(super) async fn serve_request(self: &Arc<Self>, request: AdapterRequest) {
        let c = &request.connection;
        let epoch = lock(&c.session).epoch.clone();
        let span = diagnostics::span(&c.config.name, epoch.number);
        async {
            let started = audit::Started::now();
            let result = tokio::select! {
                _=epoch.cancel.cancelled()=>Err("signed out".into()),
                result=self.forward(c, &epoch, request.session.clone(), &request.message, &request.reply)=>result
            };
            let ended = audit::Ended {
                connection: c,
                session: &request.session,
                message: &request.message,
                started: &started,
            };
            audit::report(&self.observer, &ended, &result);
            let result = result.map(drop);
            if result.is_ok() && request.start_events {
                tokio::select! {
                    _=epoch.cancel.cancelled()=>{},
                    _=self.stream_events(c, &epoch, request.session, &request.reply)=>{}
                }
            }
            if let Err(error) = result
                && let Some(id) = request.message.get("id") {
                {
                    let mut session = lock(&c.session);
                    if check(&session, &epoch).is_ok() {
                        session.status.error = Some(error.clone());
                    }
                }
                let _ = request.reply.send(adapter::error(id.clone(), &error)).await;
            }
        }.instrument(span).await;
    }

    pub(super) async fn forward(
        &self,
        c: &Connection,
        epoch: &Epoch,
        session: Arc<AdapterSession>,
        message: &Value,
        sender: &mpsc::Sender<Value>,
    ) -> Result<audit::Observed, String> {
        {
            let mut session_epoch = lock(&session.epoch);
            if session_epoch.is_some_and(|number| number != epoch.number) {
                return Err("signed out; restart this backend adapter".into());
            }
            *session_epoch = Some(epoch.number);
        }
        let _permit = self
            .permits
            .clone()
            .try_acquire_owned()
            .map_err(|_| "too many MCP requests")?;
        let token = self.access(c, epoch, false).await?;
        let request = UpstreamRequest {
            connection: c,
            epoch,
            session: &session,
            message,
        };
        let response = self.authorized_post(&request, token).await?;
        self.consume_post(&request, response, sender).await
    }

    async fn consume_post(
        &self,
        request: &UpstreamRequest<'_>,
        response: reqwest::Response,
        sender: &mpsc::Sender<Value>,
    ) -> Result<audit::Observed, String> {
        let epoch = request.epoch;
        let session = request.session;
        let message = request.message;
        if !response.status().is_success() {
            return Err("MCP server refused request".into());
        }
        if let Some(id) = response.headers().get("mcp-session-id") {
            let id = id.to_str().map_err(|_| "invalid MCP session id")?;
            if id.len() > 1024 {
                return Err("invalid MCP session id".into());
            }
            *session.id.lock().await = Some(id.to_owned());
        }
        let sse = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"));
        let negotiated = (message["method"] == "initialize").then_some(&session.version);
        let result_size = response.content_length();
        let (tap, tapped) = audit::tap(sender.clone(), message.get("id").cloned());
        let body = consume(
            response,
            sse,
            &tap,
            message.get("id").cloned(),
            None,
            negotiated,
        );
        let started = tokio::time::Instant::now();
        let result = tokio::select! {
            _=epoch.cancel.cancelled()=>Err("signed out".into()),
            result=tokio::time::timeout(STREAM_LIFETIME, body)=>result
                .map_err(|_| "MCP stream expired".to_owned()).and_then(|result| result)
        };
        drop(tap);
        let remaining = result
            .is_ok()
            .then(|| STREAM_LIFETIME.saturating_sub(started.elapsed()));
        let error_code = audit::finish_tap(tapped, remaining).await;
        http::stream_done(started, &result);
        result.map(|()| audit::Observed {
            result_size,
            error_code,
        })
    }

    async fn authorized_post(
        &self,
        request: &UpstreamRequest<'_>,
        mut token: zeroize::Zeroizing<String>,
    ) -> Result<reqwest::Response, String> {
        for attempt in 0..=1 {
            let response = self.post_once(request, &token).await?;
            {
                let mut session = lock(&request.connection.session);
                check(&session, request.epoch)?;
                session.status.last_use = Some(now());
                session.status.last_status = Some(response.status().as_u16());
                if response.status().is_success() {
                    session.status.error = None;
                }
            }
            diagnostics::emit(
                Stage::UpstreamRequest,
                if response.status().is_success() {
                    Outcome::Started
                } else {
                    Outcome::Refused
                },
                Details::http(&response),
            );
            if response.status() != reqwest::StatusCode::UNAUTHORIZED {
                return Ok(response);
            }
            if attempt == 1 {
                self.fail(
                    request.connection,
                    request.epoch,
                    "server refused authorization; sign in from the tray",
                );
                return Err(format!(
                    "{} needs sign-in in the tray",
                    request.connection.config.name
                ));
            }
            token = self.access(request.connection, request.epoch, true).await?;
        }
        unreachable!("the second unauthorized response returns an error");
    }

    async fn post_once(
        &self,
        upstream: &UpstreamRequest<'_>,
        token: &str,
    ) -> Result<reqwest::Response, String> {
        let id = upstream.session.id.lock().await.clone();
        let mut request = self
            .client
            .post(&upstream.connection.config.url)
            .bearer_auth(token)
            .header("accept", "application/json, text/event-stream")
            .json(upstream.message);
        if let Some(id) = id {
            request = request.header("mcp-session-id", id);
        }
        if let Some(version) = upstream
            .message
            .pointer("/params/protocolVersion")
            .and_then(Value::as_str)
        {
            if version.len() > 128 {
                return Err("invalid protocol version".into());
            }
            *upstream.session.version.lock().await = Some(version.to_owned());
        }
        if let Some(version) = upstream.session.version.lock().await.clone() {
            request = request.header("mcp-protocol-version", version);
        }
        http::send(
            Stage::UpstreamRequest,
            request,
            HEADER_TIMEOUT,
            "MCP request failed",
            "MCP request timed out",
        )
        .await
    }

    pub(super) async fn event_request(
        &self,
        c: &Connection,
        session: &AdapterSession,
        id: &str,
        token: &str,
    ) -> Result<reqwest::Response, String> {
        let mut request = self
            .client
            .get(&c.config.url)
            .bearer_auth(token)
            .header("accept", "text/event-stream")
            .header("mcp-session-id", id);
        if let Some(version) = session.version.lock().await.clone() {
            request = request.header("mcp-protocol-version", version);
        }
        if let Some(last) = session.last_event.lock().await.as_deref()
            && !last.is_empty()
        {
            request = request.header("last-event-id", last);
        }
        let response = http::send(
            Stage::UpstreamRequest,
            request,
            HEADER_TIMEOUT,
            "MCP event request failed",
            "MCP event request timed out",
        )
        .await?;
        diagnostics::emit(
            Stage::UpstreamRequest,
            if response.status().is_success() {
                Outcome::Started
            } else {
                Outcome::Refused
            },
            Details::http(&response),
        );
        Ok(response)
    }
}
