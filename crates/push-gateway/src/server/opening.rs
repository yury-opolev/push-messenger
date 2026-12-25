//! How a connection starts to serve its client, and what the log says when it is kicked.

use push_proto::internal::v1::KickReason;
use push_proto::v1::frame::Body;

use super::Connected;
use crate::socket::{Closed, send};

impl Connected {
    pub(super) fn log_kick(&self, reason: KickReason) {
        let (connection, session) = self.socket.log.ids();
        let device = self.device;
        tracing::info!(%connection, session, %device, ?reason, "connection kicked");
    }

    /// Sends `ready`, and what waits for the device.
    pub(super) async fn open(&mut self, ready: Body) -> Result<(), Closed> {
        send(&mut self.socket, ready).await?;
        self.socket.log.connected();
        self.deliver().await
    }
}
