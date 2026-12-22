//! Routes the MCP requests that pass through the tray to the bridge they are for, as
//! `record_mcp` calls, so the audit trail can show what the agent called.
//!
//! The observer never blocks an MCP request: it queues what it sees in a bounded channel,
//! and a task sends it on. What cannot be sent (the queue is full, the adapter did not say
//! which bridge it serves, the bridge is not running) is dropped and counted.

use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use push_bridge_control::{Call, MAX_ARGUMENTS_BYTES, McpRecord, endpoint, transport};
use push_mcp_connections::runtime::{McpObserver, McpSeen};
use tokio::sync::mpsc;

use crate::client::{self, ControlClient};

/// Requests waiting to be sent on.
const QUEUE: usize = 256;
/// How long the bridge may take to take one record.
const CALL_TIMEOUT: Duration = Duration::from_secs(2);

/// Opens the control channel of a bridge by its instance id.
#[async_trait::async_trait]
pub trait Dial: Send + Sync + 'static {
    async fn dial(&self, instance: &str) -> io::Result<crate::supervisor::Connection>;
}

/// The real channel: the bridge's endpoint, checked to be that instance.
pub struct EndpointDial;

#[async_trait::async_trait]
impl Dial for EndpointDial {
    async fn dial(&self, instance: &str) -> io::Result<crate::supervisor::Connection> {
        let Some(endpoint) = endpoint(instance) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no control endpoint",
            ));
        };
        let stream = transport::connect(&endpoint).await?;
        let (client, events) = client::connect_stream(stream).await?;
        if client.hello().instance != instance {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the bridge on this endpoint is another instance",
            ));
        }
        Ok((client, events))
    }
}

/// The observer to give the connection manager. Cheap to share.
pub struct McpRouter {
    queue: mpsc::Sender<McpSeen>,
    dropped: Arc<AtomicU64>,
}

impl McpRouter {
    /// Starts the task that sends on what the router sees.
    pub fn start(dial: Arc<dyn Dial>) -> Arc<Self> {
        let (queue, seen) = mpsc::channel(QUEUE);
        let dropped = Arc::new(AtomicU64::new(0));
        tokio::spawn(send_on(dial, seen, Arc::clone(&dropped)));
        Arc::new(Self { queue, dropped })
    }

    /// Requests that could not be sent on since the start.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl McpObserver for McpRouter {
    fn seen(&self, seen: McpSeen) {
        if self.queue.try_send(seen).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// What the bridge is told of `seen`. Arguments over the bridge's limit are left out and the
/// call is kept: the bridge would refuse the whole record.
fn record_of(seen: McpSeen) -> McpRecord {
    let fits = |arguments: &serde_json::Value| arguments.to_string().len() <= MAX_ARGUMENTS_BYTES;
    McpRecord {
        connection: seen.connection,
        destination: seen.destination,
        method: seen.method,
        tool: seen.tool,
        arguments: seen.arguments.filter(fits),
        status: seen.status,
        error_code: seen.error_code,
        result_size: seen.result_size,
        started_ms: seen.started_ms,
        duration_ms: seen.duration_ms,
    }
}

/// The control channels the router has open, by instance id.
struct Links {
    dial: Arc<dyn Dial>,
    open: HashMap<String, ControlClient>,
}

impl Links {
    /// Whether a channel to `instance` is open, opening it when it is not.
    async fn ensure(&mut self, instance: &str) -> bool {
        if self.open.contains_key(instance) {
            return true;
        }
        let Ok((client, mut events)) = self.dial.dial(instance).await else {
            return false;
        };
        // The events are not for the router, but the client waits for them to be read.
        tokio::spawn(async move { while events.recv().await.is_some() {} });
        self.open.insert(instance.to_owned(), client);
        true
    }

    /// Sends `record` to the bridge `instance`; whether it took it.
    async fn send(&mut self, instance: &str, record: McpRecord) -> bool {
        if !self.ensure(instance).await {
            return false;
        }
        let call = Call::RecordMcp(record);
        match self.open[instance].call(call, CALL_TIMEOUT).await {
            Ok(_) => true,
            Err(error) => {
                if matches!(error.code.as_str(), "disconnected" | "timeout") {
                    self.open.remove(instance);
                }
                false
            }
        }
    }
}

async fn send_on(dial: Arc<dyn Dial>, mut queue: mpsc::Receiver<McpSeen>, dropped: Arc<AtomicU64>) {
    let mut links = Links {
        dial,
        open: HashMap::new(),
    };
    while let Some(seen) = queue.recv().await {
        let taken = match seen.instance.clone() {
            Some(instance) => links.send(&instance, record_of(seen)).await,
            None => false,
        };
        if !taken {
            dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}
#[cfg(test)]
mod tests;
