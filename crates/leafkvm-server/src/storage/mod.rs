// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Virtual media (`storage.proto`): single-slot virtual drive backed by
//! either an on-board file-store image ([`onboard`], persisted across reboots)
//! or an ephemeral HTTP range-streamed NBD device ([`http`]).
//!
//! Images are never swapped in place: [`eject`] empties the drive and waits
//! for the target to observe "medium not present" so hosts that poll for media
//! changes (Windows) do not keep a cached view of the previous image. Taking a
//! target-locked `DISK_RW` medium away requires `force` (`ERROR_CODE_MEDIA_BUSY`): Linux
//! and macOS hold the medium lock while mounted, while Windows holds it around
//! write bursts (relying on Windows' default "Quick removal" write-through
//! policy so an unlocked disk is safe to eject).

use color_eyre::eyre::{self, eyre, WrapErr as _};
use leafkvm_common::proto::{self, property::Prop, virtual_media_state::Source, VirtualMediaMode};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::Duration;
use tokio::sync::{watch, Mutex, MutexGuard};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::properties::{Bus, PropertySource, Registry};
use crate::usb::{LunMode, UsbManager};

mod http;
mod http_cache;
mod http_history;
mod probe;
mod stats;
// The only switch for storage emulation from on-board storage: without
// the feature, a stub with the same interface takes the module's place.
#[cfg_attr(not(feature = "onboard_storage_emulation"), path = "onboard_off.rs")]
mod onboard;

pub(crate) use http::resolve as resolve_http;
pub use http_history::clear as clear_http_history;
pub use onboard::{
    create_disk_image, file_moved, inserted_path, last_mounted_rw, mount_storage,
    persisted_lun_mode, writable_path,
};
pub use probe::start_probe;

/// Serializes media operations and owns the HTTP session of an HTTP
/// selection. Lock order: this first, then the USB manager.
static HTTP_SESSION: Mutex<Option<http::HttpMountSession>> = Mutex::const_new(None);

/// Current wire state; `source: None` when the slot is empty.
static STATE: LazyLock<watch::Sender<proto::VirtualMediaState>> =
    LazyLock::new(|| watch::channel(proto::VirtualMediaState::default()).0);

/// The gadget generation (`usb::UsbManager::generation`) the inserted
/// medium was attached to. A rebuild empties the LUN before
/// [`gadget_applied`] reconciles; the host poller must not mistake that
/// for the target ejecting.
static MEDIUM_GENERATION: AtomicU64 = AtomicU64::new(0);

/// How often the target's side of the LUN is read.
const HOST_POLL: Duration = Duration::from_millis(250);

/// How often an inserted DISK_RW store image is re-read for `fs_type`
/// and `volume_label`, which the target changes by formatting or renaming.
const RW_RESCAN: Duration = Duration::from_secs(5);

/// How long [`eject`] waits for the target to see the empty drive.
const EJECT_NOTICE_TIMEOUT: Duration = Duration::from_secs(2);

fn lun_mode(mode: VirtualMediaMode) -> LunMode {
    match mode {
        VirtualMediaMode::Cdrom => LunMode::Cdrom,
        VirtualMediaMode::DiskRo => LunMode::Disk { read_only: true },
        VirtualMediaMode::DiskRw => LunMode::Disk { read_only: false },
    }
}

fn attached(usb: &UsbManager) {
    MEDIUM_GENERATION.store(usb.generation(), Ordering::Relaxed);
    stats::attached();
}

fn writable_inserted() -> bool {
    let state = STATE.borrow();
    state.inserted && state.mode() == VirtualMediaMode::DiskRw
}

pub fn writable_busy() -> bool {
    writable_inserted() && STATE.borrow().busy
}

/// `ERROR_CODE_MEDIA_BUSY` (via [`crate::error::Coded`]) unless forced or
/// nothing of the target's is at stake. Reads the LUN afresh rather than
/// trusting the last poll.
fn ensure_takeable(usb: &UsbManager, force: bool) -> eyre::Result<()> {
    if force || !writable_inserted() {
        return Ok(());
    }
    match usb.lun_host_state() {
        Some(Ok(host)) if host.locked => Err(crate::error::Coded::new(
            proto::ErrorCode::MediaBusy,
            "the target is using the read-write disk; eject it on the target, \
             or force it (whatever the target has not written yet may be lost)",
        )
        .into()),
        Some(Err(e)) => Err(e),
        _ => Ok(()),
    }
}

fn ensure_no_medium() -> eyre::Result<()> {
    if STATE.borrow().inserted {
        return Err(eyre!("eject the current medium first"));
    }
    Ok(())
}

fn try_session_lock() -> eyre::Result<MutexGuard<'static, Option<http::HttpMountSession>>> {
    HTTP_SESSION
        .try_lock()
        .map_err(|_| eyre!("another virtual media operation is in progress"))
}

async fn shutdown_session(session: http::HttpMountSession) {
    if let Err(e) = session.shutdown().await {
        warn!("failed to stop HTTP media session: {e:#}");
    }
}

// ---- Actions ----------------------------------------------------------------

pub async fn mount_http(req: proto::MountHttpMediaRequest) -> eyre::Result<()> {
    let mode = req.mode();
    if mode == VirtualMediaMode::DiskRw {
        return Err(eyre!("HTTP virtual media is read-only (CDROM or DISK_RO)"));
    }
    let url = reqwest::Url::parse(&req.url).wrap_err("invalid HTTP URL")?;

    let mut guard = try_session_lock()?;
    ensure_no_medium()?;
    let cache_mib = crate::config::read().http_media_cache_mib;
    let session = http::HttpMountSession::start(url, cache_mib).await?;
    let size = session.size();
    let (fs_type, volume_label) = image_fields(session.inspect().await);
    {
        let usb = crate::usb::manager().await;
        if let Err(e) = usb.mount_image(session.device_path(), lun_mode(mode)).await {
            drop(usb);
            shutdown_session(session).await;
            return Err(e);
        }
        attached(&usb);
    }
    if let Some(old) = guard.replace(session) {
        shutdown_session(old).await;
    }

    // An HTTP selection replaces a persisted storage one, so a reboot
    // doesn't bring that back.
    onboard::forget();
    http_history::record(&req.url);
    STATE.send_replace(proto::VirtualMediaState {
        source: Some(Source::Url(req.url)),
        mode: mode as i32,
        size,
        fs_type,
        volume_label,
        inserted: true,
        ..Default::default()
    });
    Ok(())
}

pub async fn eject(req: proto::EjectMediaRequest) -> eyre::Result<()> {
    let mut guard = try_session_lock()?;
    if STATE.borrow().inserted {
        let notice = {
            let usb = crate::usb::manager().await;
            ensure_takeable(&usb, req.force)?;
            let before = no_medium_count(&usb);
            let cdrom = usb.lun_mode() == Some(LunMode::Cdrom);
            usb.unmount_image().await?;
            // A CD-ROM re-enumerated: the fresh device starts out empty.
            (!cdrom).then_some(before)
        };
        if let Some(before) = notice {
            wait_noticed_empty(before).await;
        }
    }
    if let Some(session) = guard.take() {
        shutdown_session(session).await;
    }
    onboard::forget();
    STATE.send_replace(proto::VirtualMediaState::default());
    Ok(())
}

fn no_medium_count(usb: &UsbManager) -> Option<u32> {
    usb.lun_host_state()?.ok()?.no_medium
}

/// Wait until the target has been answered "medium not present", so the
/// next medium is not taken for the one just ejected. Gives up after
/// [`EJECT_NOTICE_TIMEOUT`], and does not wait without a host. A kernel
/// that does not count those answers (`before` is None) always waits the
/// full timeout.
async fn wait_noticed_empty(before: Option<u32>) {
    let start = tokio::time::Instant::now();
    while crate::usb::host_configured() && start.elapsed() < EJECT_NOTICE_TIMEOUT {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let now = no_medium_count(&*crate::usb::manager().await);
        if before.is_some() && now != before {
            info!(
                "the target noticed the empty drive after {:?}",
                start.elapsed()
            );
            return;
        }
    }
    if crate::usb::host_configured() {
        info!("the target did not look at the empty drive within {EJECT_NOTICE_TIMEOUT:?}");
    }
}

/// The backing file of the selected (ejected) image, its size, and for a
/// store image the open file the path refers to: hold it until the LUN
/// has opened the path.
fn selected_image(
    session: &Option<http::HttpMountSession>,
    state: &proto::VirtualMediaState,
) -> eyre::Result<(std::path::PathBuf, u64, Option<crate::files::MediaImage>)> {
    match &state.source {
        Some(Source::Url(_)) => {
            let session = session
                .as_ref()
                .ok_or_else(|| eyre!("the HTTP session is gone; mount the URL again"))?;
            Ok((session.device_path().to_path_buf(), state.size, None))
        }
        Some(Source::Path(path)) => {
            let image = onboard::backing_file(path)?;
            Ok((image.kernel_path(), image.size, Some(image)))
        }
        None => Err(eyre!("no image is selected")),
    }
}

fn mark_inserted(size: u64) {
    STATE.send_modify(|s| {
        s.inserted = true;
        s.size = size;
    });
}

pub async fn insert() -> eyre::Result<()> {
    let guard = try_session_lock()?;
    let state = STATE.borrow().clone();
    if state.source.is_none() {
        return Err(eyre!("no image is selected"));
    }
    if state.inserted {
        return Ok(());
    }
    let (image_path, size, _image) = selected_image(&guard, &state)?;
    {
        let usb = crate::usb::manager().await;
        usb.mount_image(&image_path, lun_mode(state.mode())).await?;
        attached(&usb);
    }
    mark_inserted(size);
    Ok(())
}

// ---- Gadget lifecycle -------------------------------------------------------

/// Called by the USB subsystem after every gadget (re)build. The rebuild
/// dropped the msd backing file, so any live HTTP session is stale; the
/// persisted storage selection, if any, is re-attached to the fresh
/// gadget, ejected or not.
pub async fn gadget_applied() {
    // Held throughout, so the host poller never sees a half-reconciled
    // state.
    let mut guard = HTTP_SESSION.lock().await;
    if let Some(session) = guard.take() {
        shutdown_session(session).await;
    }

    let state = onboard::reattach_persisted().await;
    STATE.send_replace(state);
    drop(guard);
}

fn image_fields(info: Option<crate::files::image::ImageInfo>) -> (Option<String>, Option<String>) {
    let Some(info) = info else {
        return (None, None);
    };
    let label = (!info.label.is_empty()).then_some(info.label);
    (Some(info.fs_type.to_string()), label)
}

// ---- Property plumbing ------------------------------------------------------

struct MediaStateSource;

impl PropertySource for MediaStateSource {
    fn number(&self) -> u32 {
        Prop::VirtualMediaState(Default::default()).number()
    }
    fn current(&self) -> Option<Prop> {
        Some(Prop::VirtualMediaState(STATE.borrow().clone()))
    }
}

struct HttpHistorySource;

impl PropertySource for HttpHistorySource {
    fn number(&self) -> u32 {
        Prop::HttpMediaHistory(Default::default()).number()
    }
    fn current(&self) -> Option<Prop> {
        Some(Prop::HttpMediaHistory(http_history::current()))
    }
}

/// `virtual_media_stats` (read-only, lazy): sampled on every request;
/// `inserted: false` without an inserted medium.
struct MediaStatsSource;

impl PropertySource for MediaStatsSource {
    fn number(&self) -> u32 {
        Prop::VirtualMediaStats(Default::default()).number()
    }
    fn lazy(&self) -> bool {
        true
    }
    fn current(&self) -> Option<Prop> {
        Some(Prop::VirtualMediaStats(media_stats().unwrap_or_default()))
    }
}

fn unix_ms(t: std::time::SystemTime) -> i64 {
    t.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn media_stats() -> Option<proto::VirtualMediaStats> {
    let (inserted, is_http, image_size) = {
        let state = STATE.borrow();
        (
            state.inserted,
            matches!(state.source, Some(Source::Url(_))),
            state.size,
        )
    };
    if !inserted {
        return None;
    }
    let mut stats = stats::with_target_io(|io| {
        let (read_rate, write_rate) = io.rates();
        proto::VirtualMediaStats {
            inserted: true,
            since_unix_ms: unix_ms(io.since),
            image_size,
            read_bytes: io.host.read_bytes,
            write_bytes: io.host.write_bytes,
            read_errors: io.host.read_errors,
            write_errors: io.host.write_errors,
            read_bytes_per_sec: read_rate,
            write_bytes_per_sec: write_rate,
            dirty: io.host.dirty,
            write_age_ms: io.host.write_age_ms,
            http: None,
        }
    })?;
    if is_http {
        stats.http = http::stats().map(|s| http_stats(&s));
    }
    Some(stats)
}

fn http_stats(s: &http_cache::HttpMediaStats) -> proto::HttpMediaStats {
    let n = |a: &AtomicU64| a.load(Ordering::Relaxed);
    let last_error = s.last_error.lock().unwrap().clone();
    let (ttfb_us, link_bps) = (n(&s.ttfb_median_us), n(&s.link_bps));
    proto::HttpMediaStats {
        fetches: n(&s.fetches),
        fetched_bytes: n(&s.fetched_bytes),
        fetch_errors: n(&s.fetch_errors),
        fetches_in_flight: n(&s.fetches_in_flight),
        last_error_unix_ms: last_error.as_ref().map(|(_, at)| unix_ms(*at)),
        last_error: last_error.map(|(e, _)| e),
        cache_used_bytes: n(&s.cache_used),
        cache_budget_bytes: s.cache_budget,
        runs: n(&s.runs),
        evictions: n(&s.evictions),
        ttfb_median_ms: (ttfb_us > 0).then(|| ttfb_us as f64 / 1000.0),
        link_mbps: (link_bps > 0).then(|| link_bps as f64 * 8.0 / 1e6),
        run_cap_bytes: n(&s.run_cap),
        fetched_bytes_per_sec: s.fetched_rate(std::time::Instant::now()),
    }
}

pub fn init(registry: &mut Registry) {
    registry.register(Box::new(MediaStateSource));
    registry.register(Box::new(MediaStatsSource));
    registry.register(Box::new(HttpHistorySource));
}

// ---- The target's side --------------------------------------------------------

/// One look at the LUN: track `busy`, or turn the slot ejected if the
/// target ejected the medium. Skips the tick whenever a media operation
/// or a gadget rebuild is in flight.
async fn poll_host() {
    static WARNED: AtomicBool = AtomicBool::new(false);
    let Ok(_guard) = HTTP_SESSION.try_lock() else { return };
    if !STATE.borrow().inserted {
        return;
    }
    let host = {
        let Some(usb) = crate::usb::try_manager() else { return };
        if usb.generation() != MEDIUM_GENERATION.load(Ordering::Relaxed) {
            return;
        }
        match usb.lun_host_state() {
            Some(Ok(host)) => host,
            Some(Err(e)) => {
                if !WARNED.swap(true, Ordering::Relaxed) {
                    warn!("cannot read the mass-storage LUN state: {e:#}");
                }
                return;
            }
            None => return,
        }
    };
    if !host.present {
        // Only the target empties the LUN outside a media operation.
        {
            let state = STATE.borrow();
            let name = match &state.source {
                Some(Source::Path(p)) => p.as_str(),
                Some(Source::Url(u)) => u.as_str(),
                None => "?",
            };
            info!("the target ejected the medium ({name})");
        }
        STATE.send_modify(|s| {
            s.inserted = false;
            s.busy = false;
        });
        return;
    }
    stats::sample(&host);
    if let Some(http) = http::stats() {
        http.sample(std::time::Instant::now());
    }
    let busy = host.locked;
    STATE.send_if_modified(|s| {
        let changed = s.busy != busy;
        s.busy = busy;
        changed
    });
}

/// Supervised task: broadcast `virtual_media_state` and
/// `http_media_history` changes and watch the target's side of the
/// inserted medium.
pub async fn run(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
    let mut rx = STATE.subscribe();
    let mut history = http_history::subscribe();
    let mut poll = tokio::time::interval(HOST_POLL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut rescan = tokio::time::interval(RW_RESCAN);
    rescan.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            _ = poll.tick() => poll_host().await,
            _ = rescan.tick() => onboard::rescan().await,
            changed = rx.changed() => {
                if changed.is_err() {
                    return Ok(()); // sender is static; unreachable
                }
                let state = rx.borrow_and_update().clone();
                bus.property(Prop::VirtualMediaState(state));
            }
            changed = history.changed() => {
                if changed.is_err() {
                    return Ok(()); // sender is static; unreachable
                }
                let entries = history.borrow_and_update().clone();
                bus.property(Prop::HttpMediaHistory(entries));
            }
        }
    }
}
