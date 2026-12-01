// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The mouse jiggler: on a cron schedule (with random jitter so the
//! movement pattern is not perfectly periodic), nudge the mouse if no
//! client input arrived within the configured inactivity window — enough
//! to keep the target machine from idling into sleep or a lock screen.
//!
//! The schedule is evaluated in the device time zone (`sys::tz`), so
//! "9 to 17, Mon to Fri" means the target's working hours, and a zone
//! change restarts the wait at once.

use std::str::FromStr as _;
use std::time::Duration;

use chrono::TimeZone as _;
use color_eyre::eyre;
use leafkvm_common::proto;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::config;
use crate::sys::tz::{self, Zone};
use crate::usb;

/// Supervised task: runs the jiggle loop while `Jiggler.enabled`,
/// restarting it whenever the jiggler config or the time zone changes.
pub async fn run(shutdown: CancellationToken) -> eyre::Result<()> {
    let mut cfg_rx = config::subscribe();
    let mut tz_rx = tz::subscribe();
    let mut current = cfg_rx
        .borrow_and_update()
        .jiggler
        .clone()
        .unwrap_or_default();
    loop {
        let cfg = current.clone();
        let zone = tz_rx.borrow_and_update().clone();
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            // Completes only on an actual jiggler change, so unrelated
            // config writes don't reset a pending schedule wait.
            () = jiggler_config_changed(&mut cfg_rx, &mut current) => {
                debug!("mouse jiggler config changed: {current:?}");
            }
            changed = tz_rx.changed() => {
                if changed.is_err() {
                    std::future::pending::<()>().await; // store is static; unreachable
                }
                debug!("mouse jiggler schedule now in {:?}", tz::current());
            }
            _ = run_jiggler(&cfg, &zone), if cfg.enabled => {}
        }
    }
}

async fn jiggler_config_changed(
    cfg_rx: &mut tokio::sync::watch::Receiver<proto::DeviceConfig>,
    current: &mut proto::Jiggler,
) {
    loop {
        if cfg_rx.changed().await.is_err() {
            std::future::pending::<()>().await; // store is static; unreachable
        }
        let new = cfg_rx
            .borrow_and_update()
            .jiggler
            .clone()
            .unwrap_or_default();
        if new != *current {
            *current = new;
            return;
        }
    }
}

async fn run_jiggler(config: &proto::Jiggler, zone: &Zone) {
    let Ok(schedule) = cron::Schedule::from_str(&config.schedule_crontab) else {
        warn!(
            "invalid jiggler schedule crontab: {}",
            config.schedule_crontab
        );
        return std::future::pending().await;
    };
    loop {
        // Matched in the device zone, then back to UTC instants (which
        // are Copy and subtract across zones).
        let now = zone.from_utc_datetime(&chrono::Utc::now().naive_utc());
        let times = schedule
            .after(&now)
            .take(2)
            .map(|t| t.with_timezone(&chrono::Utc))
            .collect::<Vec<_>>();
        let next = match times.len() {
            0 => {
                warn!("no upcoming times for jiggler schedule");
                return std::future::pending().await;
            }
            1 => times[0],
            _ => {
                let interval = times[1] - times[0];
                let jitter_millis = interval.num_milliseconds() as f64
                    * (config.jitter_percentage as f64 / 100.0)
                    * rand::random_range(0.0..1.0);
                times[0] + chrono::Duration::milliseconds(jitter_millis as i64)
            }
        };
        let wait = next
            .signed_duration_since(chrono::Utc::now())
            .to_std()
            .unwrap_or(Duration::ZERO);
        debug!("next mouse jiggle at {next}, in {} seconds", wait.as_secs());
        tokio::time::sleep(wait).await;

        // A paused macro or a long drag/wait still owns the input devices.
        if super::MACRO.lock().unwrap().is_some() {
            debug!("skipping mouse jiggle during macro playback");
            continue;
        }
        let idle = super::last_activity().elapsed();
        if idle.as_secs() < config.inactivity_limit_seconds as u64 {
            debug!(
                "skipping mouse jiggle, input activity {} seconds ago",
                idle.as_secs()
            );
            continue;
        }
        if let Err(e) = usb::hid_reports().jiggle_mouse() {
            warn!("failed to jiggle mouse: {e:#}");
        }
    }
}
