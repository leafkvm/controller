// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Prod-server client and the device key: the update check and the
//! challenge round-trip behind firmware and Tailscale downloads, plus
//! the sign_nonce oracle (prod.proto).
//!
//! The device key is a 32-byte AES key burned into OTP at provisioning;
//! the prod server authenticates the device by having it encrypt a
//! 32-byte nonce with that key (AES-256-ECB). The OTP path needs
//! `rkcrypto`, which only builds against the Rockchip sysroot, so it sits
//! behind the `device` feature. For development, LEAFKVM_KEY_TEST holds a
//! 64-hex-char key that substitutes for the OTP slot.

use color_eyre::eyre::{bail, Result, WrapErr as _};
use leafkvm_common::prod::{
    ChallengeContent, CheckForUpdateRequest, CheckForUpdateResponse, CreateChallengeRequest,
    CreateChallengeResponse, FirmwareDownloadUrl, ResolveChallengeRequest, UpdateInfo,
};
use serde::{de::DeserializeOwned, Serialize};
use std::sync::LazyLock;

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(reqwest::Client::new);

async fn post_api<TReq: Serialize, TResp: DeserializeOwned>(
    api: &str,
    req: &TReq,
) -> Result<TResp> {
    let base = crate::config::read()
        .system
        .as_ref()
        .map(|s| s.prod_server_url.clone())
        .unwrap_or_default();
    let url = reqwest::Url::parse(&base)
        .and_then(|base| base.join(api))
        .wrap_err_with(|| format!("invalid prod server URL {base:?}"))?;

    let resp = HTTP
        .post(url)
        .json(req)
        .send()
        .await
        .wrap_err("failed to contact the prod server")?;
    if !resp.status().is_success() {
        bail!("prod server answered {}", resp.status());
    }
    resp.json()
        .await
        .wrap_err("unparsable prod server response")
}

// ---- Update check ------------------------------------------------------------

/// Ask the prod server which firmware versions this device may install.
/// Default mode: the stable channel's EROFS version, if newer than the running
/// firmware. show_all: all versions/types, current version included.
pub async fn check_updates(show_all: bool) -> Result<Vec<UpdateInfo>> {
    // An unparsable local version (dev builds report "Unknown") degrades
    // to 0 — "everything is newer" — rather than failing the check.
    let version: i64 = crate::sys::version::software_version().parse().unwrap_or(0);
    let device_id = crate::config::device::device_id().to_string();
    let req = if show_all {
        CheckForUpdateRequest {
            device_id,
            firmware_label: crate::sys::version::firmware_label().map(str::to_string),
            version_newer_than: Some(version - 1),
            channel: None,
            typ: None,
            show_all: Some(true),
        }
    } else {
        CheckForUpdateRequest {
            device_id,
            firmware_label: crate::sys::version::firmware_label().map(str::to_string),
            version_newer_than: Some(version),
            channel: Some("stable".to_string()),
            typ: Some("erofs".to_string()),
            show_all: None,
        }
    };
    let resp: CheckForUpdateResponse = post_api("check-update", &req).await?;
    Ok(resp.versions)
}

/// Resolve one update id into its download URL (and expected BLAKE3 hash)
/// by answering a prod-server challenge with the device key.
pub async fn firmware_download_url(update_id: String) -> Result<FirmwareDownloadUrl> {
    resolve_challenge(ChallengeContent::GetFirmwareDownloadUrl { update_id }).await
}

/// Resolve a path below pkgs.tailscale.com into a signed CDN URL.
#[cfg(feature = "device")]
pub async fn tailscale_download_url(path: String) -> Result<String> {
    let response: leafkvm_common::prod::TailscaleDownloadUrl =
        resolve_challenge(ChallengeContent::GetTailscaleDownloadUrl { path }).await?;
    Ok(response.url)
}

async fn resolve_challenge<T: DeserializeOwned>(content: ChallengeContent) -> Result<T> {
    let challenge: CreateChallengeResponse = post_api(
        "create-challenge",
        &CreateChallengeRequest {
            content,
            device_id: crate::config::device::device_id().to_string(),
        },
    )
    .await?;

    let encrypted_nonce = sign_nonce(challenge.nonce)?;
    post_api(
        "resolve-challenge",
        &ResolveChallengeRequest { encrypted_nonce },
    )
    .await
}

// ---- Device key --------------------------------------------------------------

/// Encrypt a 32-byte nonce with the device key (AES-256-ECB). Also
/// answers the sign_nonce request — the key itself never leaves the
/// device (or, on real hardware, the OTP engine).
pub fn sign_nonce(nonce: [u8; 32]) -> Result<[u8; 32]> {
    if let Some(key) = test_key()? {
        return Ok(sign_with_key(&key, &nonce));
    }
    otp_sign_nonce(nonce)
}

fn test_key() -> Result<Option<[u8; 32]>> {
    let Ok(value) = std::env::var("LEAFKVM_KEY_TEST") else {
        return Ok(None);
    };
    let mut key = [0u8; 32];
    hex::decode_to_slice(value.trim(), &mut key)
        .wrap_err("LEAFKVM_KEY_TEST must be a 64-hex-char AES-256 key")?;
    Ok(Some(key))
}

fn sign_with_key(key: &[u8; 32], nonce: &[u8; 32]) -> [u8; 32] {
    use aes::cipher::{BlockEncrypt as _, KeyInit as _};
    let cipher = aes::Aes256::new(key.into());
    let mut out = [0u8; 32];
    for (plain, encrypted) in nonce.chunks(16).zip(out.chunks_mut(16)) {
        let mut block = *aes::cipher::generic_array::GenericArray::from_slice(plain);
        cipher.encrypt_block(&mut block);
        encrypted.copy_from_slice(&block);
    }
    out
}

#[cfg(feature = "device")]
fn otp_sign_nonce(nonce: [u8; 32]) -> Result<[u8; 32]> {
    use color_eyre::eyre::eyre;
    use rkcrypto::{otp_key_cipher_virt, OtpKeyId, RkCipherConfig};
    // The provisioning slot; must match what the factory tool burned.
    const KEY_SLOT: OtpKeyId = OtpKeyId::Key3;
    let mut config = RkCipherConfig::new_aes_256_ecb(true, Default::default());
    let mut out = [0u8; 32];
    otp_key_cipher_virt(KEY_SLOT, &mut config, &nonce, &mut out)
        .map_err(|e| eyre!("OTP cipher failed: {e}"))?;
    Ok(out)
}

#[cfg(not(feature = "device"))]
fn otp_sign_nonce(_nonce: [u8; 32]) -> Result<[u8; 32]> {
    bail!("server built without OTP support and LEAFKVM_KEY_TEST is not set");
}
