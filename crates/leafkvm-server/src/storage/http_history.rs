// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! `http_media_history`: the image URLs of the latest HTTP mounts, for
//! clients to offer again. A successful mount moves its URL to the front;
//! nothing else adds one. The list is ProtoJSON in a file of its own in the
//! config dir (`config::http_media_history_path`), read on first use;
//! [`clear`] empties it.

use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use leafkvm_common::proto::{HttpMediaHistory, HttpMediaHistoryEntry};
use tokio::sync::watch;
use tracing::{error, warn};

const MAX_ENTRIES: usize = 10;

static HISTORY: LazyLock<watch::Sender<HttpMediaHistory>> =
    LazyLock::new(|| watch::channel(load()).0);

fn load() -> HttpMediaHistory {
    let path = crate::config::http_media_history_path();
    match std::fs::read_to_string(&path) {
        Ok(json) => serde_json::from_str(&json).unwrap_or_else(|e| {
            warn!("ignoring {}: {e}", path.display());
            HttpMediaHistory::default()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => HttpMediaHistory::default(),
        Err(e) => {
            warn!("cannot read {}: {e}", path.display());
            HttpMediaHistory::default()
        }
    }
}

pub(super) fn current() -> HttpMediaHistory {
    HISTORY.borrow().clone()
}

pub(super) fn subscribe() -> watch::Receiver<HttpMediaHistory> {
    HISTORY.subscribe()
}

/// `url` was mounted: to the front, persisted. A write failure is logged
/// and the in-memory list still changes.
pub(super) fn record(url: &str) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    HISTORY.send_modify(|history| {
        push(&mut history.entries, url, now);
        let json = serde_json::to_string_pretty(history).expect("HttpMediaHistory serializes");
        let path = crate::config::http_media_history_path();
        if let Err(e) = crate::config::atomic_write(&path, json.as_bytes()) {
            error!("failed to write {}: {e}", path.display());
        }
    });
}

pub fn clear() {
    HISTORY.send_modify(|history| {
        history.entries.clear();
        let path = crate::config::http_media_history_path();
        if let Err(e) = std::fs::remove_file(&path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                error!("failed to remove {}: {e}", path.display());
            }
        }
    });
}

fn push(entries: &mut Vec<HttpMediaHistoryEntry>, url: &str, now_unix_ms: i64) {
    entries.retain(|e| e.url != url);
    entries.insert(
        0,
        HttpMediaHistoryEntry {
            url: url.to_owned(),
            mounted_unix_ms: now_unix_ms,
        },
    );
    entries.truncate(MAX_ENTRIES);
}
