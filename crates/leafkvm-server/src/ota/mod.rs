// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! OTA firmware update (ota.proto).
//!
//! Two properties, both owned here and mirrored onto the bus by [`run`]:
//!   - `ota_state`: the update task's progress. One update at a time;
//!     producers write the watch channel from `task.rs`.
//!   - `ota_update_check_state`: what the prod server last offered. The
//!     check itself is `prod::check_updates`, so a future auto-check is
//!     one more [`start_check`] caller.
//!
//! The frontend never talks to the prod server: checks run here, and a
//! start_ota naming an update id has [`task`] resolve the download URL
//! through the device-key challenge before downloading.

mod task;

use std::sync::LazyLock;

use color_eyre::eyre::{self, bail};
use leafkvm_common::proto::{self, property::Prop};
use tokio::sync::{watch, Mutex};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::properties::{Bus, PropertySource, Registry};

/// Update-task wire state. Default: not running, nothing attempted.
static STATE: LazyLock<watch::Sender<proto::OtaState>> =
    LazyLock::new(|| watch::channel(proto::OtaState::default()).0);

/// Last update-check result. Default: never checked since boot.
static CHECK_STATE: LazyLock<watch::Sender<proto::OtaUpdateCheckState>> =
    LazyLock::new(|| watch::channel(proto::OtaUpdateCheckState::default()).0);

struct Running {
    task: JoinHandle<()>,
    cancel: CancellationToken,
}

/// The single update slot. Also serializes start against cancel.
static RUNNING: Mutex<Option<Running>> = Mutex::const_new(None);

/// Serializes update checks: every accepted check runs, in request order,
/// so a mode change queued behind an in-flight check still lands.
static CHECKING: Mutex<()> = Mutex::const_new(());

pub fn init(registry: &mut Registry) {
    registry.register(Box::new(StateSource));
    registry.register(Box::new(CheckStateSource));
}

struct StateSource;

impl PropertySource for StateSource {
    fn number(&self) -> u32 {
        Prop::OtaState(Default::default()).number()
    }
    fn current(&self) -> Option<Prop> {
        Some(Prop::OtaState(STATE.borrow().clone()))
    }
}

struct CheckStateSource;

impl PropertySource for CheckStateSource {
    fn number(&self) -> u32 {
        Prop::OtaUpdateCheckState(Default::default()).number()
    }
    fn current(&self) -> Option<Prop> {
        Some(Prop::OtaUpdateCheckState(CHECK_STATE.borrow().clone()))
    }
}

/// Supervised task: broadcast update/check progress. First probes
/// ota-util, so an applied-but-not-rebooted update survives a daemon
/// restart as "update successful — reboot".
pub async fn run(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
    match task::update_applied().await {
        Ok(true) => STATE.send_modify(|s| {
            if !s.running && s.write.is_none() {
                s.write = Some(proto::OtaWriteProgress {
                    messages: String::new(),
                    done: true,
                    successful: true,
                });
            }
        }),
        Ok(false) => {}
        // Also the dev-host case, where there is no ota-util at all.
        Err(e) => info!("could not probe the OTA slot state: {e:#}"),
    }

    let mut state_rx = STATE.subscribe();
    let mut check_rx = CHECK_STATE.subscribe();
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            changed = state_rx.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                bus.property(Prop::OtaState(state_rx.borrow_and_update().clone()));
            }
            changed = check_rx.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                bus.property(Prop::OtaUpdateCheckState(check_rx.borrow_and_update().clone()));
            }
        }
    }
}

/// Start an update. Errors if one is already running; on success the
/// caller gets the ack immediately and follows progress on `ota_state`.
pub async fn start(req: proto::StartOtaRequest) -> eyre::Result<()> {
    let source = task::Source::parse(req.source)?;
    let no_switch_ab = req.no_switch_ab;

    let mut slot = RUNNING.lock().await;
    if slot.as_ref().is_some_and(|r| !r.task.is_finished()) {
        bail!("an OTA update is already running");
    }

    // Reset: a previous run's error/progress must not linger next to
    // running = true.
    STATE.send_replace(proto::OtaState {
        running: true,
        no_switch_ab,
        ..Default::default()
    });

    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            info!("OTA update started from {source:?}");
            let result = task::update(source, no_switch_ab, &cancel).await;
            match &result {
                Ok(()) => info!("OTA update completed"),
                Err(e) => warn!("OTA update failed: {e:#}"),
            }
            // The one place `running` goes false, so no exit path can
            // leave the UI spinning.
            STATE.send_modify(|s| {
                s.running = false;
                if let Err(e) = &result {
                    s.error = Some(format!("{e:#}"));
                }
            });
        }
    });

    *slot = Some(Running { task, cancel });
    Ok(())
}

/// Cancel a running update and wait for it to unwind, then have ota-util
/// revert any pending A/B flip. Doubles as the "reset after a failed or
/// even successful-but-unwanted update" action, so it is not an error
/// when nothing is running.
pub async fn cancel() -> eyre::Result<()> {
    let mut slot = RUNNING.lock().await;
    // The task never takes this lock, so awaiting it while holding it is
    // safe.
    if let Some(running) = slot.take() {
        info!("cancelling the OTA update");
        running.cancel.cancel();
        let _ = running.task.await;
    }
    STATE.send_replace(proto::OtaState::default());
    task::cancel_applied_update().await
}

/// Run an update check against the prod server. Fire-and-forget: the ack
/// means the check is queued, the result reaches every client as the
/// ota_update_check_state property.
pub fn start_check(show_all: bool) {
    tokio::spawn(async move {
        let _guard = CHECKING.lock().await;
        CHECK_STATE.send_modify(|s| s.checking = true);

        let result = crate::prod::check_updates(show_all).await;

        let checked_at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        CHECK_STATE.send_modify(|s| {
            s.checking = false;
            s.checked_at_ms = Some(checked_at_ms);
            match result {
                Ok(updates) => {
                    s.updates = updates.into_iter().map(update_view).collect();
                    s.show_all = show_all;
                    s.error = None;
                }
                // A failed check keeps the previous list — stale offers
                // beat a page that empties on a network blip.
                Err(e) => {
                    warn!("update check failed: {e:#}");
                    s.error = Some(format!("{e:#}"));
                }
            }
        });
    });
}

fn update_view(u: leafkvm_common::prod::UpdateInfo) -> proto::OtaUpdateInfo {
    proto::OtaUpdateInfo {
        id: u.id,
        name: u.name,
        version: u.version,
        time: u.time,
        typ: u.typ,
        channels: u.channels,
    }
}
