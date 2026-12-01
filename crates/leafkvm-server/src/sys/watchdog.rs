// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Hardware watchdog (`/dev/watchdog`) keepalive and graceful handoff.
//!
//! On RV1126B (`snps,dw-wdt` without a DT reset line), once the hardware
//! watchdog is started it cannot be stopped in hardware. Linux's watchdog
//! core (`watchdog_dev.c` + `dw_wdt.c`) therefore has two distinct states
//! when `/dev/watchdog` is closed:
//!   - Closed **without** writing the magic `'V'` character (crash, panic,
//!     `SIGKILL`, OOM, or a fatal supervised task exit): `WDOG_ACTIVE`
//!     remains set and the kernel worker does NOT feed the dog, so the
//!     SoC resets if `leafkvm-server` does not recover before timeout.
//!   - Closed **after** writing `'V'` (manual `systemctl stop` via
//!     `SIGTERM`/`SIGINT`): `dw_wdt_stop` sets `WDOG_HW_RUNNING` and
//!     `watchdog_stop` clears `WDOG_ACTIVE`, causing the Linux kernel's
//!     `watchdog_kworker` (`[watchdogd]`) to feed the hardware watchdog on
//!     behalf of the OS while `leafkvm-server` is stopped.
//!
//! Anytime `leafkvm-server` starts again, opening `/dev/watchdog` and
//! immediately writing a keepalive byte (`0`) re-asserts `WDOG_ACTIVE` and
//! cancels the kernel's background feeding timer.

use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::os::fd::AsRawFd as _;
use std::path::Path;
use std::time::Duration;

use color_eyre::eyre;
use tokio::time::{interval_at, Instant};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

const WATCHDOG_PATH: &str = "/dev/watchdog";
const TIMEOUT_SECS: libc::c_int = 5;
const FEED_INTERVAL: Duration = Duration::from_secs(1);

// Linux <linux/watchdog.h>: _IOWR('W', 6, int)
const WDIOC_SETTIMEOUT: libc::Ioctl = 0xc004_5706u32 as libc::Ioctl;

pub async fn run(
    shutdown: CancellationToken,
    graceful_stop: CancellationToken,
) -> eyre::Result<()> {
    run_with_path(
        Path::new(WATCHDOG_PATH),
        FEED_INTERVAL,
        true,
        shutdown,
        graceful_stop,
    )
    .await
}

fn set_timeout(file: &File, secs: libc::c_int) -> io::Result<libc::c_int> {
    let mut actual = secs;
    let ret = unsafe { libc::ioctl(file.as_raw_fd(), WDIOC_SETTIMEOUT, &mut actual) };
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(actual)
    }
}

async fn run_with_path(
    path: &Path,
    interval: Duration,
    configure_timeout: bool,
    shutdown: CancellationToken,
    graceful_stop: CancellationToken,
) -> eyre::Result<()> {
    let mut file = match OpenOptions::new().write(true).open(path) {
        Ok(file) => file,
        Err(e) => {
            warn!(
                "unable to open {} ({e}); skipping hardware watchdog",
                path.display()
            );
            shutdown.cancelled().await;
            return Ok(());
        }
    };

    if configure_timeout {
        match set_timeout(&file, TIMEOUT_SECS) {
            Ok(actual) => info!(
                "configured {} timeout to {actual}s (requested {TIMEOUT_SECS}s)",
                path.display()
            ),
            Err(e) => warn!(
                "failed to set {} timeout to {TIMEOUT_SECS}s: {e}",
                path.display()
            ),
        }
    }

    // Ping immediately to reclaim the watchdog from the kernel worker.
    if let Err(e) = file.write_all(&[0]) {
        warn!("error writing initial keepalive to {}: {e}", path.display());
    } else {
        info!("hardware watchdog active ({})", path.display());
    }

    let mut ticker = interval_at(Instant::now() + interval, interval);

    loop {
        tokio::select! {
            biased;
            _ = graceful_stop.cancelled() => {
                if let Err(e) = file.write_all(b"V") {
                    warn!("failed to disarm {} with magic close: {e}", path.display());
                } else {
                    info!("disarmed {} on graceful stop; OS will feed watchdog", path.display());
                }
                return Ok(());
            }
            _ = shutdown.cancelled() => {
                warn!("leaving {} armed on abnormal shutdown", path.display());
                return Ok(());
            }
            _ = ticker.tick() => {
                if let Err(e) = file.write_all(&[0]) {
                    warn!("error writing keepalive to {}, system may reboot: {e}", path.display());
                }
            }
        }
    }
}
