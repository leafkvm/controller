// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! System-domain properties that need code of their own. The ones that
//! are just `DeviceConfig` fields — language, TLS mode — are
//! table entries in `properties/config_props.rs` and never come through here.
//!
//!   - `dbus`: shared system D-Bus connection and systemd operations.
//!   - `iio`: minimal Linux IIO sysfs reader.
//!   - `power`: reboot and factory reset.
//!   - `ssh`: the authorized_keys file as a property.
//!   - `stats`: system statistics (static info, metrics, time).
//!   - `tz`: the device time zone — resolved from the config field,
//!     mirrored into `/etc/localtime`, and the chrono zone the schedulers
//!     and the device clock use.
//!   - `version`: device identity, firmware and hardware versions.
//!   - `watchdog`: `/dev/watchdog` keepalive and graceful stop handoff.

#[cfg(feature = "device")]
pub mod dbus;
mod ddr;
mod iio;
pub mod power;
mod ssh;
mod stats;
pub mod tz;
pub mod version;
pub mod watchdog;

use crate::properties::Registry;

pub fn init(registry: &mut Registry) {
    ssh::init(registry);
    stats::init(registry);
    version::init(registry);
}

pub fn sd_notify(state: &str) -> color_eyre::eyre::Result<()> {
    use std::os::linux::net::SocketAddrExt as _;
    use std::os::unix::net::{SocketAddr, UnixDatagram};

    let Some(addr) = std::env::var_os("NOTIFY_SOCKET").filter(|v| !v.is_empty()) else {
        return Ok(());
    };
    let target = match addr.as_encoded_bytes().strip_prefix(b"@") {
        Some(name) => SocketAddr::from_abstract_name(name)?,
        None => SocketAddr::from_pathname(&addr)?,
    };
    UnixDatagram::unbound()?.send_to_addr(state.as_bytes(), &target)?;
    Ok(())
}
