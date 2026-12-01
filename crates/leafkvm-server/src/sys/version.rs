// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! What this box is and what it is running: the `device_info` and
//! `update_status` properties.
//!
//! Nothing in `DeviceInfo` can change while the process runs — the machine
//! id, the build's feature set, the firmware version and the hardware
//! revision — so the one reading that costs anything happens once, in
//! [`probe`], and both properties are views over what it cached.
//!
//! Both versions come from the on-device helper, `get-system-version`,
//! which owns the details: the software version off the running rootfs
//! label, the hardware revision off the OTP model word, checksum
//! included. It prints one `KEY=VALUE` per line:
//!
//! ```text
//! HW_PRODUCT=<decimal>   product series id (0 = LeafKVM)
//! HW_MAJOR=<decimal>     hardware series major
//! HW_MINOR=<decimal>     hardware series minor
//! HW_LABEL=<4 hex>       the hardware field of a rootfs label for this board
//! SW_VERSION=<decimal>   the running rootfs's version
//! FIRMWARE_LABEL=<label>  the full running rootfs volume label
//! ```
//!
//! The `HW_*` lines are absent when the helper found no checksum-valid
//! descriptor (unprovisioned or corrupt OTP); the exit status is nonzero
//! when it could not read the software version. Each is parsed on its
//! own, so one being missing does not lose the other.
//!
//! [`hardware_version`] is the internal entry point — other subsystems
//! call it to gate behaviour on the board revision. Unknown hardware is
//! `None`.

use std::fmt;
use std::sync::OnceLock;

use leafkvm_common::proto::{self, property::Prop};

use crate::properties::{PropertySource, Registry};

pub fn init(registry: &mut Registry) {
    registry.register(Box::new(DeviceInfoSource));
    registry.register(Box::new(UpdateStatusSource));
}

const HELPER: &str = "/usr/bin/get-system-version";

/// The board this firmware is running on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardwareVersion {
    /// Product series. 0 = LeafKVM.
    pub product_id: u8,
    pub major: u8,
    pub minor: u8,
}

impl fmt::Display for HardwareVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "product {} v{}.{}",
            self.product_id, self.major, self.minor
        )
    }
}

/// The immutable facts about this device, read once by [`probe`].
struct Facts {
    /// Firmware version, the helper's `SW_VERSION`.
    software: Option<String>,
    firmware_label: Option<String>,
    /// The probe failure behind a missing software version, for
    /// `update_status.error`.
    probe_error: Option<String>,
    /// Board revision, or None for unknown hardware.
    hardware: Option<HardwareVersion>,
}

static FACTS: OnceLock<Facts> = OnceLock::new();

fn facts() -> &'static Facts {
    // Nothing serves a client before probe() runs, but a caller that
    // beats it deserves an answer rather than a panic.
    static UNPROBED: Facts = Facts {
        software: None,
        firmware_label: None,
        probe_error: None,
        hardware: None,
    };
    FACTS.get().unwrap_or(&UNPROBED)
}

/// Run the on-device helper once and cache what it said. Call at
/// startup, before anything can serve a client; both values are
/// immutable, so nothing reads them again.
pub async fn probe() {
    let _ = FACTS.set(probe_facts().await);
}

/// The firmware version, or "Unknown" when the helper could not be read.
pub fn software_version() -> &'static str {
    facts().software.as_deref().unwrap_or("Unknown")
}

/// The full running rootfs label, as reported by the on-device helper.
pub fn firmware_label() -> Option<&'static str> {
    facts().firmware_label.as_deref()
}

/// The board's hardware version, or None when the helper reported no
/// valid OTP descriptor.
pub fn hardware_version() -> Option<HardwareVersion> {
    facts().hardware
}

async fn probe_facts() -> Facts {
    let output = tokio::process::Command::new(HELPER).output().await;
    match output {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let mut facts = parse(&stdout);
            if !output.status.success() {
                facts.probe_error = Some(format!(
                    "get-system-version failed ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            } else if facts.software.is_none() {
                facts.probe_error = Some("get-system-version printed no SW_VERSION".to_string());
            }
            if facts.hardware.is_none() {
                tracing::warn!(
                    "no hardware version: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            facts
        }
        // Also the dev-host case, where the helper does not exist.
        Err(e) => Facts {
            software: None,
            firmware_label: None,
            probe_error: Some(format!("could not run get-system-version: {e}")),
            hardware: None,
        },
    }
}

/// Parse the helper's `KEY=VALUE` lines. Whatever cannot be parsed is
/// simply absent: a partial hardware triple is unknown hardware, and a
/// missing or non-numeric `SW_VERSION` is no software version.
fn parse(stdout: &str) -> Facts {
    let field = |key: &str| {
        stdout
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .map(str::trim)
    };
    let byte = |key: &str| field(key)?.parse::<u8>().ok();

    let software = field("SW_VERSION")
        .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        .map(str::to_string);
    let hardware = (|| {
        Some(HardwareVersion {
            product_id: byte("HW_PRODUCT")?,
            major: byte("HW_MAJOR")?,
            minor: byte("HW_MINOR")?,
        })
    })();
    Facts {
        software,
        firmware_label: field("FIRMWARE_LABEL")
            .filter(|v| !v.is_empty())
            .map(str::to_string),
        probe_error: None,
        hardware,
    }
}

struct DeviceInfoSource;

impl PropertySource for DeviceInfoSource {
    fn number(&self) -> u32 {
        Prop::DeviceInfo(Default::default()).number()
    }
    fn current(&self) -> Option<Prop> {
        Some(Prop::DeviceInfo(proto::DeviceInfo {
            software_version: software_version().to_string(),
            device_id: crate::config::device::device_id().to_string(),
            onboard_storage_emulation_supported: cfg!(feature = "onboard_storage_emulation"),
            hardware_version: hardware_version().map(|v| proto::HardwareVersion {
                product_id: v.product_id.into(),
                major: v.major.into(),
                minor: v.minor.into(),
            }),
        }))
    }
}

struct UpdateStatusSource;

impl PropertySource for UpdateStatusSource {
    fn number(&self) -> u32 {
        Prop::UpdateStatus(Default::default()).number()
    }
    fn current(&self) -> Option<Prop> {
        // One firmware image carries the whole stack, so the app and
        // system versions are the same number.
        Some(Prop::UpdateStatus(proto::UpdateStatus {
            local: Some(proto::VersionMetadata {
                app_version: software_version().to_string(),
                system_version: software_version().to_string(),
            }),
            prod_server_url: crate::config::read()
                .system
                .as_ref()
                .map(|s| s.prod_server_url.clone())
                .unwrap_or_default(),
            error: facts().probe_error.clone(),
        }))
    }
}
