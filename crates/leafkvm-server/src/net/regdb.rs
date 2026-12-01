// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Country list from the kernel wireless regulatory database
//! (`regulatory.db`, format defined by wireless-regdb's db2fw.py).

use color_eyre::eyre::{self, bail};

pub fn regdb_countries(path: &str) -> eyre::Result<Vec<String>> {
    let buffer = std::fs::read(path)?;

    // Header: 4-byte magic + 4-byte version.
    if buffer.len() < 8 {
        bail!("file too small to be a regulatory.db");
    }
    if buffer[0..4] != *b"RGDB" {
        bail!("regulatory.db magic mismatch");
    }

    // Country entries follow the header, 4 bytes each: alpha-2 code plus a
    // 2-byte pointer we don't need. All-zero entry terminates the list.
    let mut countries = Vec::new();
    for entry in buffer[8..].chunks_exact(4) {
        if entry == [0, 0, 0, 0] {
            break;
        }
        match std::str::from_utf8(&entry[0..2]) {
            Ok(code) => countries.push(code.to_string()),
            Err(_) => {
                bail!("invalid country code entry in regulatory.db");
            }
        }
    }

    Ok(countries)
}
