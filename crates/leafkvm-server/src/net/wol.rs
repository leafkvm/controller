// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Wake-on-LAN: broadcast a magic packet toward the target machine.

use color_eyre::eyre::{self, bail, Context as _};
use leafkvm_common::proto::ErrorCode;
use tokio::process::Command;

use super::generate::{ethernet_ifname, wlan_ifname};
use crate::error::Coded;

/// Broadcast the magic packet on both interfaces; succeeds if either send
/// worked (the target may hang off either side).
pub async fn send_magic_packet(mac: &str) -> eyre::Result<()> {
    let mac = parse_mac(mac)?;
    let mac_str = format_mac(mac);

    let mut sent = false;
    let mut errors: Vec<String> = Vec::new();
    for iface in [ethernet_ifname(), wlan_ifname()] {
        let output = Command::new("ether-wake")
            .args(["-b", "-i", iface, &mac_str])
            .output()
            .await
            .wrap_err_with(|| format!("failed to execute ether-wake on {iface}"))?;
        if output.status.success() {
            sent = true;
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            errors.push(format!("{iface}: {}", stderr.trim()));
        }
    }
    if sent {
        return Ok(());
    }
    bail!("failed to send WOL magic packet: {}", errors.join("; "));
}

fn parse_mac(mac: &str) -> eyre::Result<[u8; 6]> {
    let invalid = || Coded::new(ErrorCode::InvalidArgument, "invalid MAC address");
    let cleaned = mac.trim().replace('-', ":").to_lowercase();
    let parts: Vec<&str> = cleaned.split(':').collect();
    if parts.len() != 6 {
        return Err(invalid().into());
    }
    let mut bytes = [0u8; 6];
    for (idx, part) in parts.iter().enumerate() {
        if part.len() != 2 {
            return Err(invalid().into());
        }
        bytes[idx] = u8::from_str_radix(part, 16).map_err(|_| invalid())?;
    }
    Ok(bytes)
}

fn format_mac(mac: [u8; 6]) -> String {
    mac.map(|b| format!("{b:02x}")).join(":")
}
