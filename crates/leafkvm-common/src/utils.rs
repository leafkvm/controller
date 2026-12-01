// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

use std::net::Ipv4Addr;

pub fn ipv4_mask_to_prefix(mask: Ipv4Addr) -> Result<u8, ()> {
    let mask = u32::from(mask);

    let prefix = mask.leading_ones();
    if mask.checked_shl(prefix).unwrap_or(0) == 0 {
        Ok(prefix as u8)
    } else {
        Err(())
    }
}

pub fn ipv4_prefix_to_mask(prefix: u8) -> Result<Ipv4Addr, ()> {
    if prefix > 32 {
        return Err(());
    }
    let mask = if prefix == 0 {
        0
    } else {
        (!0u32).checked_shl(32 - prefix as u32).unwrap_or(0)
    };
    Ok(Ipv4Addr::from(mask))
}

pub fn parse_ip_cidr(ip_cidr: &str) -> Result<(Ipv4Addr, u8), ()> {
    let parts: Vec<&str> = ip_cidr.split('/').collect();
    if parts.len() != 2 {
        return Err(());
    }
    let ip: Ipv4Addr = parts[0].parse().map_err(|_| ())?;
    let prefix: u8 = parts[1].parse().map_err(|_| ())?;
    if prefix > 32 {
        return Err(());
    }
    Ok((ip, prefix))
}

/// A size for people: "512 bytes", "1.5 KB", "3.0 GB" — 1024-based with
/// one fixed decimal, so a growing figure keeps its width; the web UI's
/// `formatters.bytes` writes the same.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut size = bytes as f64 / 1024.0;
    let mut unit = 0;
    // 1023.95 would print as "1024.0".
    while size >= 1023.95 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    format!("{size:.1} {}", UNITS[unit])
}

pub fn random_string(len: usize, charset: &str) -> String {
    use rand::Rng as _;
    let uniform = rand::distr::Uniform::new(0, charset.len()).unwrap();
    let mut rng = rand::rng();

    (0..len)
        .map(|_| {
            let idx = rng.sample(uniform);
            charset.chars().nth(idx).unwrap()
        })
        .collect()
}
