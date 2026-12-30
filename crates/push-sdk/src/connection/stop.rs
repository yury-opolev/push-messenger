//! A connection that the server closed for a reason only the app can clear.

use super::Connection;
use crate::model::{ConnectionState, Event};
use crate::policy::AfterClose;

impl Connection {
    /// The connection stays closed until the app asks for it again; the device is not signed out.
    pub(super) fn stop_for(&mut self, stop: AfterClose) {
        let (state, event) = match stop {
            AfterClose::DeviceRemoved => {
                (ConnectionState::DeviceRemoved, Some(Event::DeviceRemoved))
            }
            AfterClose::SessionInUse => (ConnectionState::SessionInUse, None),
            _ => (
                ConnectionState::OpenedElsewhere,
                Some(Event::OpenedElsewhere),
            ),
        };
        self.set_state(state);
        if let Some(event) = event {
            self.shared.emit(event);
        }
    }
}
