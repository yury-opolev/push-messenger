//! What happens to the computers of a person (docs/computers.md). auth-svc keeps the computers;
//! here a change is recorded for the audit trail, and the owner hears of a new one.

use chrono::{DateTime, Utc};
use push_audit::record::system::{ConnectedBy, EndedBy};
use uuid::Uuid;

use crate::clock::Clock;
use crate::error::DomainResult;
use crate::ids::{ComputerId, UserId};
use crate::notify::{Event, Notifier};
use crate::service::Messaging;
use crate::store::{Store, Tx};

/// A change of a computer, as auth-svc reports it (`computer.changed`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputerChange {
    /// The id of the event. The same event may come twice.
    pub event: Uuid,
    pub owner: UserId,
    pub computer: ComputerId,
    pub key_thumbprint: String,
    /// The name after the change.
    pub name: String,
    pub step: ComputerChangeStep,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComputerChangeStep {
    Connected {
        by: ConnectedBy,
        /// It was not connected before.
        is_new: bool,
    },
    Renamed,
    Ended(EndedBy),
}

impl<S: Store, C: Clock, N: Notifier> Messaging<S, C, N> {
    /// Records the change while audit is on, once for each event, and tells the owner's devices
    /// about a new computer.
    pub async fn computer_changed(&self, change: ComputerChange) -> DomainResult<()> {
        let mut tx = self.store.begin().await?;
        crate::audit::computer_changed(&mut tx, self.moment_at(change.at), &change).await?;
        tx.commit().await?;
        if let ComputerChangeStep::Connected { by, is_new: true } = change.step {
            let told = Event::ComputerConnected {
                owner: change.owner,
                computer: change.computer,
                name: change.name,
                by,
            };
            self.publish(vec![told]).await;
        }
        Ok(())
    }
}
