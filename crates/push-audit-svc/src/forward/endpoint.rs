//! The address of a forwarding sink, checked again where it is used.
//!
//! push-audit refuses a plain endpoint at start; this check keeps a sink from ever sending to
//! one if the settings were built another way. An error names the sink's kind, never its URL.

use push_audit::{ExportSink, ExportSinkType};
use url::Url;

use super::ForwardError;

/// A sink's TLS endpoint: `https://` for webhook and OTLP, `tls://host:port` for syslog.
#[derive(Clone, Debug)]
pub struct Endpoint {
    pub url: Url,
    /// The host name or address, without port or path: all that logs and errors may show.
    pub host: String,
}

impl Endpoint {
    pub fn parse(sink: &ExportSink) -> Result<Endpoint, ForwardError> {
        let refused = || ForwardError::Endpoint(sink.kind.as_str());
        let text = sink.endpoint.as_deref().ok_or_else(refused)?;
        let url = Url::parse(text).map_err(|_| refused())?;
        let scheme = match sink.kind {
            ExportSinkType::Syslog => "tls",
            ExportSinkType::Otlp | ExportSinkType::Webhook => "https",
        };
        let plain = url.scheme() != scheme
            || url.query().is_some()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some();
        let host = url.host_str().filter(|host| !host.is_empty());
        let host = match host {
            Some(host) if !plain => host.trim_matches(['[', ']']).to_string(),
            _ => return Err(refused()),
        };
        let syslog_shape = url.port().is_some() && matches!(url.path(), "" | "/");
        if sink.kind == ExportSinkType::Syslog && !syslog_shape {
            return Err(refused());
        }
        Ok(Endpoint { url, host })
    }

    /// The `host:port` that syslog connects to.
    pub fn address(&self) -> String {
        let port = self.url.port_or_known_default().unwrap_or(443);
        format!("{}:{port}", self.url.host_str().unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sink(kind: ExportSinkType, endpoint: &str) -> ExportSink {
        ExportSink {
            kind,
            endpoint: Some(endpoint.to_string()),
            secret_key: None,
        }
    }

    #[test]
    fn only_tls_endpoints_of_the_right_shape_are_taken() {
        let accepted = [
            (ExportSinkType::Webhook, "https://siem.example:8443/ingest"),
            (ExportSinkType::Otlp, "https://collector.example/v1/logs"),
            (ExportSinkType::Syslog, "tls://syslog.example:6514"),
        ];
        for (kind, endpoint) in accepted {
            assert!(Endpoint::parse(&sink(kind, endpoint)).is_ok(), "{endpoint}");
        }
        let refused = [
            (ExportSinkType::Webhook, "http://siem.example/ingest"),
            (
                ExportSinkType::Webhook,
                "https://siem.example/ingest?token=x",
            ),
            (
                ExportSinkType::Otlp,
                "https://user:pass@collector.example/v1/logs",
            ),
            (ExportSinkType::Otlp, "not a url"),
            (ExportSinkType::Syslog, "tcp://syslog.example:514"),
            (ExportSinkType::Syslog, "udp://syslog.example:514"),
            (ExportSinkType::Syslog, "tls://syslog.example"),
            (ExportSinkType::Syslog, "tls://syslog.example:6514/path"),
            (ExportSinkType::Syslog, "syslog.example:6514"),
        ];
        for (kind, endpoint) in refused {
            assert!(
                Endpoint::parse(&sink(kind, endpoint)).is_err(),
                "{endpoint}"
            );
        }
    }

    #[test]
    fn an_error_names_the_kind_and_never_the_address() {
        let error = Endpoint::parse(&sink(
            ExportSinkType::Webhook,
            "http://siem.example/secret-path",
        ));

        let text = error.unwrap_err().to_string();

        assert!(text.contains("webhook"), "{text}");
        assert!(
            !text.contains("siem.example") && !text.contains("secret-path"),
            "{text}"
        );
    }

    #[test]
    fn syslog_connects_to_its_host_and_port() {
        let endpoint = Endpoint::parse(&sink(ExportSinkType::Syslog, "tls://syslog.example:6514"));

        let endpoint = endpoint.unwrap();

        assert_eq!(endpoint.address(), "syslog.example:6514");
        assert_eq!(endpoint.host, "syslog.example");
    }
}
