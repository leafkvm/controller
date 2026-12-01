// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Kernel input switches (EV_SW) as a stream of on/off changes. The PoE
//! detect and the VGA-converter detect are both `adc-switch` devices,
//! told apart only by device name and switch code.

use std::time::Duration;

use color_eyre::eyre;
use leafkvm_evdev::{devices_named, SwitchStream};
use tokio_util::sync::CancellationToken;

/// Boards without the circuit have no device; re-check occasionally in
/// case the driver probes late.
const MISSING_RETRY: Duration = Duration::from_secs(60);

/// Call `on_change` with the state of switch `code` on the evdev device
/// named `name`: once when the device is opened, then on every change.
/// Runs until shutdown; a missing device is retried, not an error.
pub async fn run(
    name: &str,
    code: u16,
    shutdown: CancellationToken,
    mut on_change: impl FnMut(bool),
) -> eyre::Result<()> {
    loop {
        match watch(name, code, &shutdown, &mut on_change).await {
            Ok(()) => return Ok(()),
            Err(e) => tracing::debug!("{name} switch watch: {e:#}"),
        }
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            _ = tokio::time::sleep(MISSING_RETRY) => {}
        }
    }
}

async fn watch(
    name: &str,
    code: u16,
    shutdown: &CancellationToken,
    on_change: &mut impl FnMut(bool),
) -> eyre::Result<()> {
    let Some(info) = devices_named(&[name])?.into_iter().next() else {
        eyre::bail!("input device not found");
    };
    let mut events = SwitchStream::new(info.open()?, code)?;
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            state = events.next_state() => on_change(state?),
        }
    }
}
