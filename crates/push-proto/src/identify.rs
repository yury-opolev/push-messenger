//! Making the first frame.

use crate::v1::Identify;

impl Identify {
    /// The first frame of a client with `token` that can do `capabilities`, in no visit.
    pub fn new(token: String, capabilities: Vec<i32>) -> Self {
        Self {
            token,
            capabilities,
            session_id: None,
        }
    }
}
