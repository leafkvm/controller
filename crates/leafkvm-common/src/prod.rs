// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub enum ChallengeContent {
    Test,
    GetFirmwareDownloadUrl { update_id: String },
    GetTailscaleDownloadUrl { path: String },
}

#[derive(Serialize, Deserialize)]
pub struct CreateChallengeRequest {
    pub content: ChallengeContent,
    pub device_id: String,
}

#[derive(Serialize, Deserialize)]
pub struct CreateChallengeResponse {
    #[serde(with = "hex")]
    pub nonce: [u8; 32],
}

#[derive(Serialize, Deserialize)]
pub struct ResolveChallengeRequest {
    #[serde(with = "hex")]
    pub encrypted_nonce: [u8; 32],
}

/// resolve-challenge response for `ChallengeContent::GetFirmwareDownloadUrl`.
#[derive(Serialize, Deserialize)]
pub struct FirmwareDownloadUrl {
    pub url: String,
    /// BLAKE3 hex digest of the image, when the server knows it.
    pub hash: Option<String>,
}

/// resolve-challenge response for `ChallengeContent::GetTailscaleDownloadUrl`.
#[derive(Serialize, Deserialize)]
pub struct TailscaleDownloadUrl {
    pub url: String,
}

/// check-update request. The absent-vs-empty distinction matters to the
/// server, hence the skipped `None`s.
#[derive(Serialize, Deserialize)]
pub struct CheckForUpdateRequest {
    pub device_id: String,
    /// Complete running rootfs label, e.g. lks-0002-0017se.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub firmware_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_newer_than: Option<i64>,
    /// A channel points to one version; absent means all versions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typ: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_all: Option<bool>,
}

#[derive(Serialize, Deserialize)]
pub struct UpdateInfo {
    pub id: String,
    pub name: Option<String>,
    pub version: i64,
    /// Publish time, RFC 3339.
    pub time: Option<String>,
    pub typ: String,
    /// All channels pointing to this version; empty for an unmarked version.
    pub channels: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct CheckForUpdateResponse {
    pub versions: Vec<UpdateInfo>,
}
