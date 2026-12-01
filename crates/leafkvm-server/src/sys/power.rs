// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Reboot and factory reset, over systemd's D-Bus manager. Behind the
//! `device` feature because that's what owns the D-Bus connection; without
//! it these answer with a plain error.

#[cfg(feature = "device")]
pub use real::*;
#[cfg(not(feature = "device"))]
pub use stub::*;

#[cfg(feature = "device")]
mod real {
    use color_eyre::eyre::{self, WrapErr as _};
    use leafkvm_common::proto;

    use crate::sys::dbus;

    pub async fn reboot(mode: proto::RebootMode) -> eyre::Result<()> {
        // systemd passes the param to reboot(2), which is how the
        // bootloader is told to come back up in rockusb mode ("loader")
        // or in its boot menu ("recovery").
        let param = match mode {
            proto::RebootMode::Normal => None,
            proto::RebootMode::Loader => Some("loader"),
            proto::RebootMode::Menu => Some("recovery"),
        };
        if let Some(param) = param {
            std::fs::write("/run/systemd/reboot-param", param)
                .wrap_err("failed to write /run/systemd/reboot-param")?;
        }
        dbus::reboot().await
    }

    /// Wipes config and reboots; the target owns the actual steps.
    pub async fn factory_reset() -> eyre::Result<()> {
        dbus::isolate_unit("factory-reset.target").await
    }
}

#[cfg(not(feature = "device"))]
mod stub {
    use color_eyre::eyre::{self, bail};
    use leafkvm_common::proto;

    const UNAVAILABLE: &str = "server built without system D-Bus support";

    pub async fn reboot(_mode: proto::RebootMode) -> eyre::Result<()> {
        bail!(UNAVAILABLE);
    }
    pub async fn factory_reset() -> eyre::Result<()> {
        bail!(UNAVAILABLE);
    }
}
