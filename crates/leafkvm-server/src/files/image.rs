// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Disc and disk images by content: what filesystem they carry, and its
//! label. A disc is an ISO9660 and/or UDF image; a disk is an MBR-partitioned image,
//! described by the filesystem in its first used partition.
//!
//! Every read is a positioned read on a plain `File`: a store file, or
//! the NBD device an HTTP image is served on (where each read is a range
//! request), so only a few small reads are made, at known offsets.

use std::fs::File;
use std::os::unix::fs::FileExt as _;

#[derive(Debug, PartialEq)]
pub struct ImageInfo {
    /// `ImageSummary.fs_type`: "iso9660", "udf", "fat12", "fat16", "fat32",
    /// "exfat", "ntfs", "ext2", "ext3", "ext4", "unformatted" or
    /// "unknown".
    pub fs_type: &'static str,
    /// Volume label, "" when there is none.
    pub label: String,
}

impl ImageInfo {
    pub fn is_disc(&self) -> bool {
        matches!(self.fs_type, "iso9660" | "udf")
    }
}

/// None = neither a disc nor a partitioned disk.
pub fn inspect(image: &File) -> Option<ImageInfo> {
    // ISO first: a hybrid ISO also carries an MBR, and is meant to be a
    // disc.
    if let Some(info) = disc(image) {
        return Some(info);
    }
    let start = first_partition(image)?;
    Some(partition_fs(image, start))
}

fn read(image: &File, offset: u64, len: usize) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; len];
    image.read_exact_at(&mut buf, offset).ok()?;
    Some(buf)
}

fn u16_at(buf: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([buf[at], buf[at + 1]])
}

fn u32_at(buf: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(buf[at..at + 4].try_into().unwrap())
}

fn u64_at(buf: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(buf[at..at + 8].try_into().unwrap())
}

/// A space- or NUL-padded single-byte label (FAT's OEM code page is
/// read as Latin-1, close enough for labels).
fn byte_label(raw: &[u8]) -> String {
    let text: String = raw.iter().map(|&b| b as char).collect();
    text.trim_end_matches([' ', '\0']).to_string()
}

fn utf16_label(raw: &[u8]) -> String {
    let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16_at(c, 0)).collect();
    String::from_utf16_lossy(&units)
        .trim_end_matches([' ', '\0'])
        .to_string()
}

// ---- Disc -------------------------------------------------------------------

/// A disc: its volume recognition sequence (2 KiB sectors from 16 on)
/// holds ISO9660 descriptors ("CD001"), UDF's ("BEA01", "NSR02/03",
/// "TEA01"), or both, as on most DVD images (a UDF bridge). UDF wins
/// the type, being what the target reads; its label falls back to the
/// ISO9660 primary volume descriptor's volume identifier.
fn disc(image: &File) -> Option<ImageInfo> {
    let mut iso_label = None;
    let mut udf = false;
    for sector in 16..32 {
        let Some(buf) = read(image, sector * DISC_SECTOR, DISC_SECTOR as usize) else {
            break;
        };
        match &buf[1..6] {
            b"CD001" if buf[0] == 1 => {
                let label = String::from_utf8_lossy(&buf[40..72]);
                iso_label = Some(label.trim_end_matches([' ', '\0']).to_string());
            }
            b"NSR02" | b"NSR03" => udf = true,
            b"CD001" | b"BEA01" | b"BOOT2" | b"CDW02" => {}
            _ => break, // TEA01 ends the sequence; anything else is not one
        }
    }
    if udf {
        let label = udf_label(image)
            .filter(|label| !label.is_empty())
            .or(iso_label)
            .unwrap_or_default();
        return Some(ImageInfo {
            fs_type: "udf",
            label,
        });
    }
    Some(ImageInfo {
        fs_type: "iso9660",
        label: iso_label?,
    })
}

const DISC_SECTOR: u64 = 2048;

/// UDF's logical volume identifier (what blkid and the OSes show): the
/// anchor at sector 256 points at the main volume descriptor sequence,
/// whose logical volume descriptor (tag 6) holds it.
fn udf_label(image: &File) -> Option<String> {
    const ANCHOR: u64 = 256;
    let tag = |buf: &[u8]| u16_at(buf, 0);
    let anchor = read(image, ANCHOR * DISC_SECTOR, DISC_SECTOR as usize)?;
    if tag(&anchor) != 2 {
        return None;
    }
    let (len, location) = (
        u64::from(u32_at(&anchor, 16)),
        u64::from(u32_at(&anchor, 20)),
    );
    for sector in location..location + (len / DISC_SECTOR).min(32) {
        let buf = read(image, sector * DISC_SECTOR, DISC_SECTOR as usize)?;
        match tag(&buf) {
            6 => return Some(dstring(&buf[84..212])),
            8 => break, // terminating descriptor
            _ => {}
        }
    }
    None
}

/// An OSTA CS0 "dstring": compression id (8 = one byte per character,
/// 16 = UTF-16BE), the characters, and the used length in the last byte.
fn dstring(field: &[u8]) -> String {
    let used = usize::from(field[field.len() - 1]).min(field.len() - 1);
    if used == 0 {
        return String::new();
    }
    let chars = &field[1..used];
    match field[0] {
        8 => byte_label(chars),
        16 => {
            let units: Vec<u16> = chars
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16_lossy(&units).trim_end().to_string()
        }
        _ => String::new(),
    }
}

// ---- Partition table --------------------------------------------------------

/// Byte offset of the first used entry of a valid MBR partition table:
/// signature and boot flags valid, at least one entry in use and every
/// used entry inside the file. A filesystem written straight to the disk
/// has the signature too, but its boot code sits where the entries would
/// be, so it fails the last two checks (or, as mkfs.fat's zeroed tail,
/// has no entries at all). A GPT disk qualifies through its protective
/// entry, whose "partition" is the GPT itself.
fn first_partition(image: &File) -> Option<u64> {
    const SECTOR: u64 = 512;
    /// GPT's protective entry; it may claim more than the disk holds.
    const GPT_PROTECTIVE: u8 = 0xee;
    let sectors = image.metadata().ok()?.len() / SECTOR;
    // The serde MBR parser reads individual fields (including hundreds of
    // bootstrap bytes). Buffer one sector to avoid a syscall for each read;
    // retain Seek over the whole image for extended partition tables.
    let mut reader = std::io::BufReader::with_capacity(SECTOR as usize, image);
    let mbr = mbrman::MBR::read_from(&mut reader, SECTOR as u32).ok()?;
    let fits = |p: &mbrman::MBRPartitionEntry| {
        p.starting_lba >= 1
            && (p.sys == GPT_PROTECTIVE
                || u64::from(p.starting_lba) + u64::from(p.sectors) <= sectors)
    };
    let used: Vec<_> = mbr.iter().map(|(_, p)| p).filter(|p| p.is_used()).collect();
    if used.is_empty() || !used.iter().all(|p| fits(p)) {
        return None;
    }
    Some(u64::from(used[0].starting_lba) * SECTOR)
}

// ---- Filesystems ------------------------------------------------------------

/// The filesystem at `start`, by its boot sector or superblock (all in
/// the partition's first 4 KiB).
fn partition_fs(image: &File, start: u64) -> ImageInfo {
    let unknown = ImageInfo {
        fs_type: "unknown",
        label: String::new(),
    };
    let Some(head) = read(image, start, 4096) else {
        return unknown;
    };
    if head.iter().all(|&b| b == 0) {
        return ImageInfo {
            fs_type: "unformatted",
            label: String::new(),
        };
    }
    let found = if &head[3..11] == b"NTFS    " {
        ntfs(image, start, &head)
    } else if &head[3..11] == b"EXFAT   " {
        exfat(image, start, &head)
    } else if u16_at(&head, 1024 + 56) == 0xef53 {
        Some(ext(&head[1024..2048]))
    } else {
        fat(image, start, &head)
    };
    found.unwrap_or(unknown)
}

/// ext2/3/4: the superblock 1 KiB into the partition. ext4 = any feature
/// ext3 lacks (blkid's rule); ext3 = a journal.
fn ext(sb: &[u8]) -> ImageInfo {
    const COMPAT_HAS_JOURNAL: u32 = 0x4;
    /// filetype, recover, meta_bg: what ext3 itself sets.
    const INCOMPAT_EXT3: u32 = 0x2 | 0x4 | 0x10;
    /// sparse_super, large_file, btree_dir.
    const RO_COMPAT_EXT3: u32 = 0x1 | 0x2 | 0x4;
    let (compat, incompat, ro_compat) = (u32_at(sb, 92), u32_at(sb, 96), u32_at(sb, 100));
    let fs_type = if incompat & !INCOMPAT_EXT3 != 0 || ro_compat & !RO_COMPAT_EXT3 != 0 {
        "ext4"
    } else if compat & COMPAT_HAS_JOURNAL != 0 {
        "ext3"
    } else {
        "ext2"
    };
    ImageInfo {
        fs_type,
        label: String::from_utf8_lossy(&sb[120..136])
            .trim_end_matches('\0')
            .to_string(),
    }
}

/// FAT12/16/32, typed by the boot sector's filesystem-type string
/// (what mkfs.fat and Windows write). The label is the root directory's
/// volume-label entry, which is what Windows updates on a rename; the
/// boot sector's copy is the fallback.
fn fat(image: &File, start: u64, bs: &[u8]) -> Option<ImageInfo> {
    let bytes_per_sector = u64::from(u16_at(bs, 11));
    let per_cluster = u64::from(bs[13]);
    let reserved = u64::from(u16_at(bs, 14));
    let fats = u64::from(bs[16]);
    if !bytes_per_sector.is_power_of_two()
        || !(512..=4096).contains(&bytes_per_sector)
        || !per_cluster.is_power_of_two()
        || reserved == 0
        || !(1..=2).contains(&fats)
    {
        return None;
    }
    let fat32 = &bs[82..87] == b"FAT32";
    let (fs_type, boot_label, root, root_len) = if fat32 {
        let data = reserved + fats * u64::from(u32_at(bs, 36));
        let root_cluster = u64::from(u32_at(bs, 44));
        let root = data + root_cluster.checked_sub(2)? * per_cluster;
        ("fat32", &bs[71..82], root, per_cluster * bytes_per_sector)
    } else {
        let fs_type = match &bs[54..59] {
            b"FAT12" => "fat12",
            b"FAT16" | b"FAT  " => "fat16",
            _ => return None,
        };
        let root = reserved + fats * u64::from(u16_at(bs, 22));
        (fs_type, &bs[43..54], root, u64::from(u16_at(bs, 17)) * 32)
    };
    let mut label = byte_label(boot_label);
    if label == "NO NAME" {
        label.clear();
    }
    // The label entry comes first in practice; a bounded read of the
    // root directory's start is enough.
    let len = root_len.min(64 * 1024) as usize;
    if let Some(dir) = read(image, start + root * bytes_per_sector, len) {
        for entry in dir.chunks_exact(32) {
            match entry[0] {
                0x00 => break,
                0xe5 => continue,
                _ if entry[11] & 0x3f == 0x08 => {
                    label = byte_label(&entry[..11]);
                    break;
                }
                _ => {}
            }
        }
    }
    Some(ImageInfo { fs_type, label })
}

/// exFAT: the label is an entry (type 0x83) of the root directory.
fn exfat(image: &File, start: u64, bs: &[u8]) -> Option<ImageInfo> {
    let (sector_shift, cluster_shift) = (u32::from(bs[108]), u32::from(bs[109]));
    if !(9..=12).contains(&sector_shift) || cluster_shift > 25 - sector_shift {
        return None;
    }
    let cluster_heap = u64::from(u32_at(bs, 88)) << sector_shift;
    let root = u64::from(u32_at(bs, 96)).checked_sub(2)? << (sector_shift + cluster_shift);
    let len = (1usize << (sector_shift + cluster_shift)).min(64 * 1024);
    let mut label = String::new();
    if let Some(dir) = read(image, start + cluster_heap + root, len) {
        for entry in dir.chunks_exact(32) {
            match entry[0] {
                0x00 => break,
                0x83 => {
                    let chars = usize::from(entry[1]).min(11);
                    label = utf16_label(&entry[2..2 + 2 * chars]);
                    break;
                }
                _ => {}
            }
        }
    }
    Some(ImageInfo {
        fs_type: "exfat",
        label,
    })
}

/// NTFS: the label is the $VOLUME_NAME attribute (0x60) of MFT record 3
/// ($Volume).
fn ntfs(image: &File, start: u64, bs: &[u8]) -> Option<ImageInfo> {
    const VOLUME_RECORD: u64 = 3;
    const MIN_RECORD_LEN: u64 = 512;
    const MAX_RECORD_LEN: u64 = 64 * 1024;
    let info = |label| {
        Some(ImageInfo {
            fs_type: "ntfs",
            label,
        })
    };
    let bytes_per_sector = u64::from(u16_at(bs, 11));
    let per_cluster = u64::from(bs[13]);
    if !bytes_per_sector.is_power_of_two()
        || !(512..=4096).contains(&bytes_per_sector)
        || per_cluster == 0
    {
        return None;
    }
    let cluster = bytes_per_sector * per_cluster;
    // Positive: clusters per record; negative: 2^-n bytes.
    let record_len = match bs[64] as i8 {
        n @ 1.. => cluster.saturating_mul(n as u64),
        n @ -31..=-1 => 1u64 << (-n as u32),
        _ => return info(String::new()),
    };
    if !(MIN_RECORD_LEN..=MAX_RECORD_LEN).contains(&record_len) {
        return info(String::new());
    }
    let Some(mft) = u64_at(bs, 48)
        .checked_mul(cluster)
        .and_then(|off| start.checked_add(off))
        .and_then(|off| off.checked_add(VOLUME_RECORD * record_len))
    else {
        return info(String::new());
    };
    let Some(mut rec) = read(image, mft, record_len as usize) else {
        return info(String::new());
    };
    if &rec[0..4] != b"FILE" || !apply_fixups(&mut rec, bytes_per_sector as usize) {
        return info(String::new());
    }
    let mut at = usize::from(u16_at(&rec, 20));
    while at.checked_add(24).is_some_and(|end| end <= rec.len()) {
        let (kind, len) = (u32_at(&rec, at), u32_at(&rec, at + 4) as usize);
        if kind == 0xffff_ffff || len == 0 {
            break;
        }
        // Resident (non-resident flag at +8 clear), value at +20.
        if kind == 0x60 && rec[at + 8] == 0 {
            let value_len = u32_at(&rec, at + 16) as usize;
            let value = at + usize::from(u16_at(&rec, at + 20));
            if let Some(raw) = value
                .checked_add(value_len)
                .and_then(|end| rec.get(value..end))
            {
                return info(utf16_label(raw));
            }
            break;
        }
        let Some(next) = at.checked_add(len) else {
            break;
        };
        at = next;
    }
    info(String::new())
}

/// NTFS's update sequence: the last two bytes of each sector were
/// replaced by a check value, and the originals stored in the array.
fn apply_fixups(rec: &mut [u8], sector: usize) -> bool {
    if sector < 2 || rec.len() < 8 {
        return false;
    }
    let (offset, count) = (usize::from(u16_at(rec, 4)), usize::from(u16_at(rec, 6)));
    if count == 0
        || offset
            .checked_add(2 * count)
            .is_none_or(|end| end > rec.len())
        || (count - 1)
            .checked_mul(sector)
            .is_none_or(|end| end > rec.len())
    {
        return false;
    }
    let check = [rec[offset], rec[offset + 1]];
    for i in 1..count {
        let end = i * sector;
        if rec[end - 2..end] != check {
            return false;
        }
        let saved = [rec[offset + 2 * i], rec[offset + 2 * i + 1]];
        rec[end - 2..end].copy_from_slice(&saved);
    }
    true
}
