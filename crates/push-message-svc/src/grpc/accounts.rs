use std::sync::Arc;

use push_domain::Messaging;
use uuid::Uuid;

/// The worker's account API, with an opaque identity for this serving instance.
pub struct AccountsApi<S, C, N> {
    pub(super) messaging: Arc<Messaging<S, C, N>>,
    pub(super) boot_id: Uuid,
}

impl<S, C, N> AccountsApi<S, C, N> {
    pub fn new(messaging: Arc<Messaging<S, C, N>>) -> Self {
        Self {
            messaging,
            boot_id: Uuid::now_v7(),
        }
    }
}
