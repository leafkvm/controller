// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Device identity.
//!
//! A leaf module so `config`, which derives the default hostname, AP SSID
//! and USB serial from the device ID, doesn't depend on anything else.

use std::sync::LazyLock;

/// Stable per-device identifier: the first 16 hex chars of the systemd
/// machine ID. The board's ID is natively 16 hex chars; the bootloader
/// repeats it once to form the 32 chars systemd requires.
static DEVICE_ID: LazyLock<String> =
    LazyLock::new(|| match std::fs::read_to_string("/etc/machine-id") {
        Ok(id) if id.trim().len() == 32 => id.trim()[..16].to_ascii_lowercase(),
        other => {
            tracing::error!("unusable /etc/machine-id ({other:?}), using zeros");
            "0".repeat(16)
        }
    });

pub fn device_id() -> &'static str {
    &DEVICE_ID
}
