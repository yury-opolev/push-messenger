//! Deleting export packages after their expiry.
//!
//! A package is a folder named by its export id, with a `package.json` that states `expires_at`.
//! The sweep deletes a folder only when its `package.json` reads, names the folder's own id and
//! has expired. A folder without it is an export in progress or something else, and stays. It
//! follows no link and never deletes a target itself. It sweeps local directories: Azure Blob
//! targets expire by a lifecycle rule on the `expires_at` tag (docs/audit-trail.md).

use std::path::{Path, PathBuf};
use std::time::Duration;

use push_audit::record::Timestamp;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::target::resolve;

/// How often the sweep runs.
const INTERVAL: Duration = Duration::from_secs(3600);

/// How deep under a target a package may lie: a target may hold folders for cases.
const MAX_DEPTH: usize = 8;

/// The part of `package.json` that the sweep reads.
#[derive(Deserialize)]
struct Expiry {
    export_id: Uuid,
    expires_at: Timestamp,
}

/// The local directories among the allowed targets.
pub fn local_roots(allowed: &[String]) -> Vec<PathBuf> {
    allowed
        .iter()
        .filter_map(|entry| resolve(entry, std::slice::from_ref(entry), &[]).ok())
        .filter_map(|target| target.local_path())
        .collect()
}

/// Deletes the expired packages under `root`, and returns the folders that were deleted.
pub fn sweep(root: &Path, now: Timestamp) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    visit(root, 0, now, &mut removed);
    removed
}

fn visit(directory: &Path, depth: usize, now: Timestamp, removed: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        // The file type of a link is the link's own, so a link is never followed.
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let path = entry.path();
        if expired(&path, now) {
            remove_package(path, removed);
        } else if depth < MAX_DEPTH {
            visit(&path, depth + 1, now, removed);
        }
    }
}

fn remove_package(path: PathBuf, removed: &mut Vec<PathBuf>) {
    match std::fs::remove_dir_all(&path) {
        Ok(()) => removed.push(path),
        Err(error) => {
            tracing::warn!(package = %path.display(), error = %error, "an expired export package was not deleted");
        }
    }
}

/// Whether `folder` is a package of its own id that has expired at `now`.
fn expired(folder: &Path, now: Timestamp) -> bool {
    let Ok(text) = std::fs::read_to_string(folder.join("package.json")) else {
        return false;
    };
    let Ok(found) = serde_json::from_str::<Expiry>(&text) else {
        return false;
    };
    let named = folder.file_name().and_then(|name| name.to_str());
    named == Some(found.export_id.to_string().as_str()) && found.expires_at <= now
}

/// Starts the hourly sweep of the local targets, if there are any. It stops with `shutdown`.
pub fn start(allowed: &[String], shutdown: &CancellationToken) {
    let roots = local_roots(allowed);
    if roots.is_empty() {
        return;
    }
    let stop = shutdown.clone();
    tokio::spawn(async move {
        loop {
            let swept = tokio::task::spawn_blocking({
                let roots = roots.clone();
                move || {
                    let now = Timestamp(chrono::Utc::now());
                    roots
                        .iter()
                        .flat_map(|root| sweep(root, now))
                        .collect::<Vec<_>>()
                }
            })
            .await;
            for package in swept.unwrap_or_default() {
                tracing::info!(package = %package.display(), "an expired export package was deleted");
            }
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(INTERVAL) => {}
            }
        }
    });
}

#[cfg(test)]
mod tests;
