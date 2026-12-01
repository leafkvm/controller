// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Saved WLAN station profiles.
//!
//! One `WlanNetwork` ProtoJSON file per profile under
//! `<config-dir>/wlan-networks/`, mirrored in a process-wide watch
//! channel. Managed by connect_wlan / forget_wlan, never by set_property.
//! Credentials never leave this store: the wire-facing view is the
//! credential-free `saved_wlan_networks` property, derived in
//! `properties`.
//!
//! The profile a connect is trying out is the candidate: wpa_supplicant
//! gets it, but it is held in memory only and becomes a saved profile
//! once it has connected. A restart forgets it.
#![cfg_attr(not(feature = "device"), allow(dead_code))]

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use color_eyre::eyre::{self, WrapErr as _};
use leafkvm_common::proto::WlanNetwork;

struct Store {
    tx: tokio::sync::watch::Sender<Vec<WlanNetwork>>,
    dir: PathBuf,
    candidate: Mutex<Option<WlanNetwork>>,
}

static STORE: OnceLock<Store> = OnceLock::new();

fn store() -> &'static Store {
    STORE
        .get()
        .expect("wlan_networks::init must be called before the store is used")
}

/// Load every profile from `dir` (creating it if needed) and install the
/// process-wide store. An unparsable file is skipped with a warning, not a
/// startup failure. Must be called once.
pub fn init(dir: PathBuf) -> eyre::Result<()> {
    std::fs::create_dir_all(&dir)
        .wrap_err_with(|| format!("failed to create {}", dir.display()))?;

    let mut networks: Vec<WlanNetwork> = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        match std::fs::read_to_string(&path)
            .map_err(eyre::Report::from)
            .and_then(|json| serde_json::from_str(&json).map_err(Into::into))
        {
            Ok(network) => networks.push(network),
            Err(e) => tracing::warn!("skipping wlan network {}: {e}", path.display()),
        }
    }
    networks.sort_by(|a, b| a.ssid.cmp(&b.ssid));

    let store = Store {
        tx: tokio::sync::watch::channel(networks).0,
        dir,
        candidate: Mutex::new(None),
    };
    if STORE.set(store).is_err() {
        return Err(eyre::eyre!("wlan_networks::init called twice"));
    }
    Ok(())
}

pub fn list() -> Vec<WlanNetwork> {
    store().tx.borrow().clone()
}

/// What wpa_supplicant should know: the saved profiles, with the candidate
/// on top (it replaces a saved profile of the same SSID).
pub fn list_with_candidate() -> Vec<WlanNetwork> {
    let mut networks = list();
    if let Some(candidate) = store().candidate.lock().unwrap().clone() {
        networks.retain(|n| n.ssid != candidate.ssid);
        networks.push(candidate);
    }
    networks
}

pub fn set_candidate(network: WlanNetwork) {
    *store().candidate.lock().unwrap() = Some(network);
}

pub fn take_candidate() -> Option<WlanNetwork> {
    store().candidate.lock().unwrap().take()
}

pub fn is_candidate(ssid: &str) -> bool {
    store()
        .candidate
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|c| c.ssid == ssid)
}

pub fn subscribe() -> tokio::sync::watch::Receiver<Vec<WlanNetwork>> {
    store().tx.subscribe()
}

/// Add or replace the profile for `network.ssid`, persisting it to its own
/// file. Write failures are logged, not propagated (same policy as
/// `config::edit`).
pub fn upsert(network: WlanNetwork) {
    let store = store();
    store.tx.send_modify(|list| {
        let json = serde_json::to_string_pretty(&network).expect("WlanNetwork serializes");
        let path = store.dir.join(file_name(&network.ssid));
        if let Err(e) = crate::config::atomic_write(&path, json.as_bytes()) {
            tracing::error!("failed to write {}: {e}", path.display());
        }
        match list.binary_search_by(|n| n.ssid.cmp(&network.ssid)) {
            Ok(i) => list[i] = network,
            Err(i) => list.insert(i, network),
        }
    });
}

pub fn remove(ssid: &str) -> bool {
    let store = store();
    let mut removed = false;
    store.tx.send_modify(|list| {
        let Ok(i) = list.binary_search_by(|n| n.ssid.as_str().cmp(ssid)) else {
            return;
        };
        list.remove(i);
        removed = true;
        let path = store.dir.join(file_name(ssid));
        if let Err(e) = std::fs::remove_file(&path) {
            tracing::error!("failed to remove {}: {e}", path.display());
        }
    });
    removed
}

/// SSIDs are arbitrary strings; percent-encode everything outside
/// [A-Za-z0-9._-] (plus a leading dot) so every SSID maps to a distinct,
/// filesystem-safe name. Only a key — the ssid inside the file is
/// authoritative.
fn file_name(ssid: &str) -> String {
    let mut out = String::new();
    for (i, b) in ssid.bytes().enumerate() {
        let plain = matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-')
            || (b == b'.' && i != 0);
        if plain {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out.push_str(".json");
    out
}
