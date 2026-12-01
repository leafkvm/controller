// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Content summaries for directory listings: `edid/*.{hex,json}` by extension, disc
//! and disk images by content (see `image`).

use cap_std::fs::FileExt as _;
use leafkvm_common::proto::{self, file_entry::Summary};

/// Largest EDID entry the sniffer will read; entries are a few hundred bytes.
const MAX_EDID_FILE: u64 = 64 * 1024;

/// Best-effort content peek for one listing entry (a regular file).
/// None = nothing recognized (never an error).
pub fn sniff(path: &str) -> Option<Summary> {
    let extension = std::path::Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if path.starts_with("edid/") && matches!(extension.as_str(), "hex" | "json") {
        return Some(Summary::Edid(crate::media::video::edid::summarize(
            path,
            &read_edid_file(path)?,
        )?));
    }
    let file = super::dir().open(path).ok()?.into_std();
    let info = super::image::inspect(&file)?;
    Some(Summary::Image(proto::ImageSummary {
        last_mounted_rw: !info.is_disc() && crate::storage::last_mounted_rw(&file),
        fs_type: info.fs_type.to_string(),
        label: info.label,
    }))
}

fn read_edid_file(path: &str) -> Option<Vec<u8>> {
    let file = super::dir().open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_EDID_FILE {
        return None;
    }
    let mut data = vec![0u8; meta.len() as usize];
    file.read_exact_at(&mut data, 0).ok()?;
    Some(data)
}
