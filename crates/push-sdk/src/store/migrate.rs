//! The schema steps of the local database, applied in order.

use rusqlite::{Connection, TransactionBehavior};

use crate::SdkError;

/// Brings the database to the last version, one step at a time. Each step and its
/// version bump are one transaction: a failed or interrupted step changes nothing.
pub(super) fn migrate(conn: &mut Connection, steps: &[&str]) -> Result<(), SdkError> {
    loop {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Read under the write lock: another opener may have migrated meanwhile.
        let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let step = usize::try_from(version).ok().filter(|v| *v <= steps.len());
        match step {
            Some(done) if done == steps.len() => return Ok(()),
            Some(done) => {
                tx.execute_batch(steps[done])?;
                tx.pragma_update(None, "user_version", version + 1)?;
                tx.commit()?;
            }
            None => {
                return Err(SdkError::Storage(format!(
                    "the database is from a newer SDK (schema {version})"
                )));
            }
        }
    }
}
