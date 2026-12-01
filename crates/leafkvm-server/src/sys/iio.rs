// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal Linux IIO sysfs reader: one voltage or current channel of a
//! named device (the board's voltage dividers and USB current-sense
//! amplifiers).

use std::io;
use std::path::{Path, PathBuf};

pub struct Channel {
    raw_path: PathBuf,
    /// Multiplier from the device's scale file, cached at construction —
    /// it never changes and saves one sysfs read per sample.
    scale: f64,
}

impl Channel {
    /// `in_voltage<channel>` of the named device; millivolts for a divider.
    pub fn voltage(device_name: &str, channel: u32) -> io::Result<Self> {
        Self::new(device_name, "voltage", channel)
    }

    /// `in_current<channel>` of the named device; milliamps for a
    /// current-sense amplifier.
    pub fn current(device_name: &str, channel: u32) -> io::Result<Self> {
        Self::new(device_name, "current", channel)
    }

    fn new(device_name: &str, kind: &str, channel: u32) -> io::Result<Self> {
        let device_dir = find_device(device_name)?;
        // Channel-specific scale first (in_voltage0_scale); drivers that
        // share one scale across channels expose in_voltage_scale instead.
        let scale_str = std::fs::read_to_string(
            device_dir.join(format!("in_{kind}{channel}_scale")),
        )
        .or_else(|_| std::fs::read_to_string(device_dir.join(format!("in_{kind}_scale"))))?;
        let scale: f64 = scale_str
            .trim()
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "unparsable IIO scale"))?;
        Ok(Self {
            raw_path: device_dir.join(format!("in_{kind}{channel}_raw")),
            scale,
        })
    }

    /// Raw sample times the cached scale; the unit is the driver's
    /// (millivolts / milliamps).
    pub fn read(&self) -> io::Result<f64> {
        let raw: f64 = std::fs::read_to_string(&self.raw_path)?
            .trim()
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "unparsable IIO raw value"))?;
        Ok(raw * self.scale)
    }
}

fn find_device(device_name: &str) -> io::Result<PathBuf> {
    for entry in std::fs::read_dir(Path::new("/sys/bus/iio/devices"))? {
        let path = entry?.path();
        if let Ok(name) = std::fs::read_to_string(path.join("name")) {
            if name.trim() == device_name {
                return Ok(path);
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("IIO device {device_name:?} not found"),
    ))
}
