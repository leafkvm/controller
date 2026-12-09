// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Moonlight client pairing state machine and JSON persistence.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::sync::Notify;
use tracing::{info, warn};

use super::crypto;

const PAIRING_REQUEST_TIMEOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PairedRecord {
    pub fingerprint: String,
    pub unique_id: String,
    pub paired_at: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct PersistedClients {
    paired_ids: HashSet<String>,
    paired_certs: BTreeMap<String, PairedRecord>,
}

pub(crate) struct PendingClient {
    pub id: String,
    pub pem: String,
    pub salt: [u8; 16],
    pub pin_notify: Arc<Notify>,
    pub key: Option<[u8; 16]>,
    pub server_secret: Option<[u8; 16]>,
    pub server_challenge: Option<[u8; 16]>,
    pub client_hash: Option<Vec<u8>>,
    pub since: SystemTime,
}

#[derive(Clone)]
pub(crate) struct ClientManager {
    pending: Arc<RwLock<BTreeMap<String, PendingClient>>>,
    persisted: Arc<RwLock<PersistedClients>>,
    store_path: PathBuf,
    server_cert_pem: String,
    server_key_pem: String,
}

impl ClientManager {
    pub(crate) fn new(
        store_path: PathBuf,
        server_cert_pem: String,
        server_key_pem: String,
    ) -> Self {
        let persisted = match std::fs::read_to_string(&store_path) {
            Ok(json) => serde_json::from_str(&json).unwrap_or_default(),
            Err(_) => PersistedClients::default(),
        };
        Self {
            pending: Arc::new(RwLock::new(BTreeMap::new())),
            persisted: Arc::new(RwLock::new(persisted)),
            store_path,
            server_cert_pem,
            server_key_pem,
        }
    }

    pub(crate) fn server_cert_pem(&self) -> &str {
        &self.server_cert_pem
    }

    pub(crate) fn is_id_paired(&self, id: &str) -> bool {
        self.persisted
            .read()
            .map(|p| p.paired_ids.contains(id))
            .unwrap_or(false)
    }

    pub(crate) fn is_cert_paired(&self, fingerprint: &str) -> bool {
        self.persisted
            .read()
            .map(|p| p.paired_certs.contains_key(fingerprint))
            .unwrap_or(false)
    }

    pub(crate) fn start_pairing(&self, pending_client: PendingClient) -> Result<(), String> {
        let mut map = self
            .pending
            .write()
            .map_err(|_| "pending lock poisoned".to_string())?;
        // Prune stale pairing requests.
        map.retain(|_, c| {
            c.since
                .elapsed()
                .is_ok_and(|age| age < PAIRING_REQUEST_TIMEOUT)
        });
        map.insert(pending_client.id.clone(), pending_client);
        Ok(())
    }

    /// Pending pairing unique IDs waiting for a PIN.
    pub(crate) fn pending_ids(&self) -> Vec<String> {
        let Ok(map) = self.pending.read() else {
            return Vec::new();
        };
        map.values()
            .filter(|c| {
                c.key.is_none() && c.since.elapsed().is_ok_and(|a| a < PAIRING_REQUEST_TIMEOUT)
            })
            .map(|c| c.id.clone())
            .collect()
    }

    pub(crate) fn register_pin(&self, id: &str, pin: &str) -> Result<(), String> {
        let mut map = self
            .pending
            .write()
            .map_err(|_| "pending lock poisoned".to_string())?;
        let client = if let Some(c) = map.get_mut(id) {
            c
        } else if map.len() == 1 {
            // Convenience: if only one client is waiting, accept even if uniqueid was omitted.
            map.values_mut().next().unwrap()
        } else {
            return Err(format!("no pending pairing request for id {id}"));
        };
        let key = derive_pin_key(&client.salt, pin);
        client.key = Some(key);
        client.pin_notify.notify_one();
        Ok(())
    }

    pub(crate) fn client_challenge(&self, id: &str, challenge: Vec<u8>) -> Result<Vec<u8>, String> {
        let mut map = self
            .pending
            .write()
            .map_err(|_| "pending lock poisoned".to_string())?;
        let client = map
            .get_mut(id)
            .ok_or_else(|| format!("no pending client with id {id}"))?;
        let key = client
            .key
            .ok_or_else(|| "client has not received a PIN yet".to_string())?;

        let mut server_secret = [0u8; 16];
        let mut server_challenge = [0u8; 16];
        rand::rng().fill_bytes(&mut server_secret);
        rand::rng().fill_bytes(&mut server_challenge);
        client.server_secret = Some(server_secret);
        client.server_challenge = Some(server_challenge);

        let mut decrypted = crypto::aes_decrypt_ecb(&challenge, &key)?;
        let server_sig = crypto::extract_cert_signature(&self.server_cert_pem)?;
        decrypted.extend_from_slice(&server_sig);
        decrypted.extend_from_slice(&server_secret);

        let hash = Sha256::digest(&decrypted);
        let mut response_plain = Vec::with_capacity(48);
        response_plain.extend_from_slice(&hash);
        response_plain.extend_from_slice(&server_challenge);

        crypto::aes_encrypt_ecb(&response_plain, &key)
    }

    pub(crate) fn server_challenge_response(
        &self,
        id: &str,
        challenge_response: Vec<u8>,
    ) -> Result<Vec<u8>, String> {
        let mut map = self
            .pending
            .write()
            .map_err(|_| "pending lock poisoned".to_string())?;
        let client = map
            .get_mut(id)
            .ok_or_else(|| format!("no pending client with id {id}"))?;
        let key = client
            .key
            .ok_or_else(|| "client has not received a PIN yet".to_string())?;

        let decrypted = crypto::aes_decrypt_ecb(&challenge_response, &key)?;
        client.client_hash = Some(decrypted);

        let server_secret = client
            .server_secret
            .ok_or_else(|| "missing server_secret".to_string())?;
        let signed = crypto::rsa_sign_sha256(&server_secret, &self.server_key_pem)?;

        let mut pairing_secret = Vec::with_capacity(16 + signed.len());
        pairing_secret.extend_from_slice(&server_secret);
        pairing_secret.extend_from_slice(&signed);
        Ok(pairing_secret)
    }

    pub(crate) fn check_client_pairing_secret(
        &self,
        id: &str,
        client_secret: Vec<u8>,
    ) -> Result<(), String> {
        let client_pem = {
            let mut map = self
                .pending
                .write()
                .map_err(|_| "pending lock poisoned".to_string())?;
            let client = map
                .get_mut(id)
                .ok_or_else(|| format!("no pending client with id {id}"))?;

            let client_hash = client
                .client_hash
                .as_ref()
                .ok_or_else(|| "missing client_hash".to_string())?;
            let server_challenge = client
                .server_challenge
                .ok_or_else(|| "missing server_challenge".to_string())?;
            if client_secret.len() < 16 {
                return Err("client pairing secret too short".to_string());
            }

            let secret_payload = &client_secret[..16];
            let client_sig = &client_secret[16..];

            let cert_sig = crypto::extract_cert_signature(&client.pem)?;
            let mut data = Vec::with_capacity(16 + cert_sig.len() + 16);
            data.extend_from_slice(&server_challenge);
            data.extend_from_slice(&cert_sig);
            data.extend_from_slice(secret_payload);

            let expected_hash = Sha256::digest(&data);
            if expected_hash.as_slice() != client_hash.as_slice() {
                return Err("client hash mismatch (wrong PIN or MITM)".to_string());
            }
            crypto::rsa_verify_sha256(&client.pem, secret_payload, client_sig)?;
            client.pem.clone()
        };

        let fp = crypto::cert_pem_fingerprint(&client_pem)
            .ok_or_else(|| "failed to compute client cert fingerprint".to_string())?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        {
            let mut p = self
                .persisted
                .write()
                .map_err(|_| "persisted lock poisoned".to_string())?;
            p.paired_ids.insert(id.to_string());
            p.paired_certs.insert(
                fp.clone(),
                PairedRecord {
                    fingerprint: fp.clone(),
                    unique_id: id.to_string(),
                    paired_at: now,
                },
            );
            if let Ok(json) = serde_json::to_string_pretty(&*p) {
                if let Err(e) = crate::config::atomic_write(&self.store_path, json.as_bytes()) {
                    warn!("failed to persist moonlight clients.json: {e}");
                }
            }
        }

        info!(
            "moonlight: paired new client id={id} fingerprint={}",
            &fp[..fp.len().min(12)]
        );
        Ok(())
    }
}

fn derive_pin_key(salt: &[u8; 16], pin: &str) -> [u8; 16] {
    let mut h = Sha256::new();
    h.update(salt);
    h.update(pin.as_bytes());
    let digest = h.finalize();
    let mut key = [0u8; 16];
    key.copy_from_slice(&digest[..16]);
    key
}
