// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::Device;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub path: PathBuf,
    pub name: String,
    identity: (u64, u64, u64), // filesystem, inode, device number
}

impl DeviceInfo {
    /// Validate again after open: an event number can be reused between discovery
    /// and opening. A stale descriptor must never attach to an unrelated device.
    pub fn open(&self) -> io::Result<Device> {
        let device = Device::open(&self.path)?;
        let meta = device.file.metadata()?;
        if self.identity != (meta.dev(), meta.ino(), meta.rdev()) || self.name != device.name() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "input device changed during discovery",
            ));
        }
        Ok(device)
    }
}

/// Match sysfs names before opening any /dev/input nodes. Missing sysfs/devtmpfs
/// entries are normal during early boot/hotplug; callers can repeat discovery.
pub fn devices_named(names: &[&str]) -> io::Result<Vec<DeviceInfo>> {
    discover(
        Path::new("/sys/class/input"),
        Path::new("/dev/input"),
        names,
    )
}

fn discover(sysfs: &Path, dev: &Path, names: &[&str]) -> io::Result<Vec<DeviceInfo>> {
    let entries = match fs::read_dir(sysfs) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut devices = Vec::new();
    for entry in entries {
        let entry = entry?;
        let filename = entry.file_name();
        let Some(number) = filename.to_str().and_then(|s| s.strip_prefix("event")) else {
            continue;
        };
        if number.is_empty() || !number.bytes().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let name = match fs::read_to_string(entry.path().join("device/name")) {
            Ok(name) => name.trim_end_matches('\n').to_owned(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if !names.contains(&name.as_str()) {
            continue;
        }
        let path = dev.join(filename);
        match fs::metadata(&path) {
            Ok(meta) => devices.push(DeviceInfo {
                path,
                name,
                identity: (meta.dev(), meta.ino(), meta.rdev()),
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
    }
    devices.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(devices)
}
