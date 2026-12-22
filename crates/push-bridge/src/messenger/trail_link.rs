//! How each messenger hands its audit trail to the core (see [`crate::trail`]).

use super::{SdkMessenger, TestMessenger};
use crate::trail::{Trail, TrailLink};

impl TrailLink for SdkMessenger {
    fn trail(&self) -> &Trail {
        &self.trail
    }
}

impl TrailLink for TestMessenger {
    fn trail(&self) -> &Trail {
        &self.trail
    }
}

impl TestMessenger {
    /// The ids the sends carried, in order: the running turn's, or none.
    pub fn stamps(&self) -> Vec<Option<push_sdk::SendCorrelation>> {
        self.lock().stamps.clone()
    }
}
