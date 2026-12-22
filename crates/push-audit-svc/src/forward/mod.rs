//! Forwarding sinks (`audit.sink.export`): copies of the archived record lines for another
//! system, over TLS only.
//!
//! Each line goes out byte for byte as the archive holds it, with its day, shard, sequence
//! and hash, so the copy can be checked against the archive. Content and redaction were
//! decided when the record was made, and a sealed payload stays sealed. The archive offers
//! the lines of a staged batch right after the hot store; an offer never waits. A sink that
//! is slow or down loses lines at its bound of 10 000, and that shows in the metrics and
//! the log. The copy is not the system of record: nothing about it is recorded in the trail.
//!
//! | Variable | Meaning |
//! |---|---|
//! | `PUSH_AUDIT_FORWARD_CA_FILE` | A PEM bundle of authorities to trust besides the system roots. |
//! | `PUSH_AUDIT_FORWARD_SECRET_<i>` | The credential of sink *i*, from the key named by its `secretKey`. |

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use push_audit::{ExportSink, ExportSinkType};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use endpoint::Endpoint;
use otlp::Otlp;
use syslog::Syslog;
use webhook::Webhook;

mod endpoint;
mod metrics;
mod otlp;
mod post;
mod queue;
mod status;
mod syslog;
#[cfg(test)]
mod testing;
mod tls;
mod webhook;

pub use queue::{Delivery, FLUSH_LIMIT, Lane, QUEUE_LINES, Transport};

pub const CA_FILE_VARIABLE: &str = "PUSH_AUDIT_FORWARD_CA_FILE";
const SECRET_PREFIX: &str = "PUSH_AUDIT_FORWARD_SECRET_";

/// Why the forwarding sinks cannot start. No message repeats an address or a credential.
#[derive(Debug, thiserror::Error)]
pub enum ForwardError {
    #[error("a {0} forwarding sink has no TLS endpoint of the right shape")]
    Endpoint(&'static str),
    #[error("{CA_FILE_VARIABLE} does not hold a PEM bundle of certificates")]
    CaFile,
    #[error("the TLS settings of the forwarding sinks cannot be built: {0}")]
    Tls(String),
    #[error("forwarding sink {index} names a secret key, but {SECRET_PREFIX}{index} is not set")]
    MissingSecret { index: usize },
    #[error("the credential of a forwarding sink is not a valid HTTP header value")]
    BadSecret,
}

/// What the sinks read from the environment.
pub struct ForwardEnv {
    ca_file: Option<PathBuf>,
    hostname: String,
    secrets: Vec<Option<Zeroizing<String>>>,
}

impl ForwardEnv {
    /// Reads the extra authorities, this host's name and the credentials of `sinks` sinks.
    pub fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>, sinks: usize) -> ForwardEnv {
        let set = |name: String| lookup(&name).filter(|value| !value.is_empty());
        ForwardEnv {
            ca_file: set(CA_FILE_VARIABLE.to_string()).map(PathBuf::from),
            hostname: set("HOSTNAME".to_string()).unwrap_or_default(),
            secrets: (0..sinks)
                .map(|index| set(format!("{SECRET_PREFIX}{index}")).map(Zeroizing::new))
                .collect(),
        }
    }
}

impl std::fmt::Debug for ForwardEnv {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ForwardEnv")
            .field("ca_file", &self.ca_file)
            .field("secrets_set", &self.secrets.iter().flatten().count())
            .finish_non_exhaustive()
    }
}

/// The entries of all forwarding sinks. It is cheap to clone: the clones share the queues.
#[derive(Clone, Default)]
pub struct Forwarders {
    lanes: Vec<Lane>,
    stop: Arc<Stop>,
}

/// What ends the sinks: the token, and the tasks to wait for.
#[derive(Default)]
struct Stop {
    token: CancellationToken,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Forwarders {
    /// No sink: every offer does nothing.
    pub fn none() -> Forwarders {
        Forwarders::default()
    }

    /// Sinks that send through the given transports, named as `name-index` in the metrics.
    pub fn of(transports: Vec<(String, Arc<dyn Transport>)>) -> Forwarders {
        let stop = Arc::new(Stop::default());
        let mut lanes = Vec::with_capacity(transports.len());
        for (name, transport) in transports {
            let (lane, task) = Lane::start(&name, transport, stop.token.clone());
            stop.tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(task);
            lanes.push(lane);
        }
        Forwarders { lanes, stop }
    }

    /// Ends the sinks once the drain has stopped: each sends what is queued, for at most
    /// [FLUSH_LIMIT], and gives up on the rest. Call it after the last offer.
    pub async fn finish(&self) {
        self.stop.token.cancel();
        let tasks = std::mem::take(&mut *self.stop.tasks.lock().unwrap_or_else(|e| e.into_inner()));
        let ended = futures_util::future::join_all(tasks);
        let _ = tokio::time::timeout(FLUSH_LIMIT + Duration::from_secs(1), ended).await;
    }

    pub fn is_empty(&self) -> bool {
        self.lanes.is_empty()
    }

    pub fn lanes(&self) -> &[Lane] {
        &self.lanes
    }

    /// Offers the lines of a staged batch to every sink, without waiting.
    pub fn offer(&self, lines: &[push_audit::ChainedLine]) {
        if self.lanes.is_empty() || lines.is_empty() {
            return;
        }
        let shared: Vec<Arc<str>> = lines
            .iter()
            .map(|line| Arc::from(line.text.as_str()))
            .collect();
        for lane in &self.lanes {
            lane.offer(&shared);
        }
    }

    /// The counters and queue depths of the sinks, for the metrics page.
    pub fn render(&self) -> String {
        metrics::render(&self.lanes)
    }
}

/// Starts a task for each sink of `sinks`, which sends until [`Forwarders::finish`]. Without sinks it
/// starts nothing and loads no certificates.
pub fn start(sinks: &[ExportSink], env: &ForwardEnv) -> Result<Forwarders, ForwardError> {
    if sinks.is_empty() {
        return Ok(Forwarders::none());
    }
    let config = tls::client_config(env.ca_file.as_deref())?;
    let client = tls::http_client(&config)?;
    let mut transports = Vec::with_capacity(sinks.len());
    for (index, sink) in sinks.iter().enumerate() {
        let endpoint = Endpoint::parse(sink)?;
        let transport: Arc<dyn Transport> = match sink.kind {
            ExportSinkType::Syslog => {
                Arc::new(Syslog::new(config.clone(), &endpoint, &env.hostname)?)
            }
            ExportSinkType::Otlp => Arc::new(Otlp::new(
                client.clone(),
                &endpoint,
                secret(sink, index, env)?,
            )?),
            ExportSinkType::Webhook => {
                let secret =
                    secret(sink, index, env)?.ok_or(ForwardError::MissingSecret { index })?;
                Arc::new(Webhook::new(client.clone(), &endpoint, secret))
            }
        };
        transports.push((format!("{}-{index}", sink.kind.as_str()), transport));
    }
    Ok(Forwarders::of(transports))
}

/// Reads the settings and starts the sinks of `sinks`.
pub fn open(
    sinks: &[ExportSink],
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Forwarders, ForwardError> {
    start(sinks, &ForwardEnv::from_lookup(lookup, sinks.len()))
}

/// The credential of sink `index`: none when the sink names no key, an error when it names
/// one that the environment lacks.
fn secret(
    sink: &ExportSink,
    index: usize,
    env: &ForwardEnv,
) -> Result<Option<Zeroizing<String>>, ForwardError> {
    if sink.secret_key.is_none() {
        return Ok(None);
    }
    match env.secrets.get(index) {
        Some(Some(secret)) => Ok(Some(secret.clone())),
        _ => Err(ForwardError::MissingSecret { index }),
    }
}

#[cfg(test)]
mod tests;
