// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The USB gadget presented to the target machine: HID keyboard and
//! mouse functions written by [`crate::input`], plus the mass-storage
//! function used by [`crate::storage`]. The LeafKVM configfs backend owns
//! setup, binding, and removal of this one composite gadget.
//!
//! [`run`] applies `UsbConfig` on boot and re-applies it on every config
//! change — each apply tears the whole gadget down and rebuilds it, so
//! the target host sees a brief re-enumeration. Apply failures are
//! logged, not fatal: a development PC has no UDC at all.
//!
//! The mass-storage function has one removable LUN, presented as a CD-ROM
//! or a disk ([`LunMode`]). With the LeafKVM kernel extension its
//! `host_state` attribute reports what the target does with the medium
//! (lock, flushes, writes, its own ejects): see [`LunHostState`].
//!
//! HID reports go through [`HidReports`], a snapshot of the current
//! gadget's report files. The kernel side is f_hid in *overwrite mode*
//! (a LeafKVM kernel extension, configfs `overwrite`; see the f_hid
//! commits in the kernel tree): a write never blocks and never fails for
//! a slow or sleeping host. While the host has not polled the previous
//! report, the kernel parks the new one (per report ID) and delivers it
//! on the next poll; a newer report replaces a parked one; a parked
//! report survives a bus suspend and the first write during a suspend
//! asks the host for a remote wakeup. The invariant this buys is
//! that the last state written is always the next state the host sees,
//! which is what lets the input handler trust its own keys-down mirror.
//! The trade is that relative motion written during a host stall loses
//! the replaced deltas, which is what a physical mouse does too.

use std::fs::{File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use color_eyre::eyre;
use leafkvm_common::proto;
use libc::ESHUTDOWN;
use prost::Message as _;
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;
use tokio::sync::{mpsc, watch};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, trace, warn};

mod configfs;
mod hid;
mod scroll;

use configfs::{Gadget, RuntimeHid};

use crate::config;
use crate::properties::{Bus, PropertySource, Registry};

bitflags::bitflags! {
    /// Keyboard output-report LED bits (see `hid.rs`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct KeyboardLedMask: u8 {
        const NumLock = 1 << 0;
        const CapsLock = 1 << 1;
        const ScrollLock = 1 << 2;
        const Compose = 1 << 3;
        const Kana = 1 << 4;
    }
}

/// UDC state string ("configured", "not attached", ...; "closed" while no
/// gadget is bound). Broadcast as the `usb_state` property by [`run`].
static USB_STATE: LazyLock<watch::Sender<String>> =
    LazyLock::new(|| watch::channel("closed".to_string()).0);

/// Lock LEDs last reported by the target host, watched by the input
/// subsystem (which owns the `keyboard_led_state` property).
static KEYBOARD_LED: LazyLock<watch::Sender<KeyboardLedMask>> =
    LazyLock::new(|| watch::channel(KeyboardLedMask::empty()).0);

/// How the mass-storage LUN presents its medium.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LunMode {
    Cdrom,
    Disk { read_only: bool },
}

/// The target host's side of the LUN, from the kernel's `host_state`.
/// Counters restart with every attach (`ejects` only with the gadget).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LunHostState {
    /// A backing file is attached (the host has not ejected it).
    pub present: bool,
    /// The host holds PREVENT MEDIUM REMOVAL.
    pub locked: bool,
    /// The host sent STOP UNIT.
    pub stopped: bool,
    /// The host wrote since its last flush.
    pub dirty: bool,
    pub ejects: u32,
    pub writes: u64,
    pub write_age_ms: Option<u64>,
    /// Commands the host had answered with "medium not present"; None
    /// from a kernel that does not count them.
    pub no_medium: Option<u32>,
    /// Bytes the host read and wrote, and its failed reads and writes.
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub read_errors: u64,
    pub write_errors: u64,
}

impl LunHostState {
    /// `key=value` lines; unknown keys are ignored, missing ones default.
    fn parse(text: &str) -> Self {
        let mut state = Self::default();
        for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
            let value = value.trim();
            let flag = value == "1";
            match key.trim() {
                "present" => state.present = flag,
                "locked" => state.locked = flag,
                "stopped" => state.stopped = flag,
                "dirty" => state.dirty = flag,
                "ejects" => state.ejects = value.parse().unwrap_or_default(),
                "writes" => state.writes = value.parse().unwrap_or_default(),
                // -1 = never written
                "write_age_ms" => state.write_age_ms = value.parse().ok(),
                "no_medium" => state.no_medium = value.parse().ok(),
                "read_bytes" => state.read_bytes = value.parse().unwrap_or_default(),
                "write_bytes" => state.write_bytes = value.parse().unwrap_or_default(),
                "read_errors" => state.read_errors = value.parse().unwrap_or_default(),
                "write_errors" => state.write_errors = value.parse().unwrap_or_default(),
                _ => {}
            }
        }
        state
    }
}

/// A host has configured the gadget: someone is there to see the LUN.
pub fn host_configured() -> bool {
    *USB_STATE.borrow() == "configured"
}

pub fn subscribe_keyboard_led() -> watch::Receiver<KeyboardLedMask> {
    KEYBOARD_LED.subscribe()
}

// ---- HID reports -----------------------------------------------------------

/// The report files of the current gadget's HID functions (module docs).
/// Empty while no gadget is bound, or for functions the config leaves
/// out. Cheap to clone: grab a fresh one per write rather than caching
/// across a possible gadget rebuild.
#[derive(Clone, Default)]
pub struct HidReports {
    keyboard: Option<Arc<File>>,
    abs_mouse: Option<Arc<File>>,
    rel_mouse: Option<Arc<scroll::RelativeMouse>>,
    scroll: Option<Arc<scroll::ScrollDevice>>,
    runtime: Vec<(u64, Arc<File>)>,
}

static HID_REPORTS: LazyLock<watch::Sender<HidReports>> =
    LazyLock::new(|| watch::channel(HidReports::default()).0);

static RUNTIME_HIDS: LazyLock<std::sync::Mutex<Vec<RuntimeHid>>> = LazyLock::new(Default::default);
static NEXT_RUNTIME_ID: AtomicU64 = AtomicU64::new(1);

/// Largest report a redirect function may move. f_hid copies `report_length`
/// into the endpoint's `wMaxPacketSize`, so this is also the ceiling for a
/// High-Speed interrupt packet (USB 2.0 allows at most 1024). The kernel's
/// `report_length` attribute accepts up to 65535, so the bound is ours: a
/// descriptor that needs more than this is not something a host will poll.
pub(super) const MAX_REDIRECT_REPORT: usize = 1024;

pub fn hid_reports() -> HidReports {
    HID_REPORTS.borrow().clone()
}

impl HidReports {
    pub fn write_keyboard(&self, modifier: u8, keys: [u8; 6]) {
        let mut buf = [0u8; 8];
        buf[0] = modifier;
        buf[2..8].copy_from_slice(&keys);
        write_report(self.keyboard.as_deref(), "keyboard", &buf);
    }

    /// `x`/`y` in the 0..=32767 HID logical range.
    // TODO: remap through the calibrated source viewport once mouse
    // calibration is ported (MouseCalibration property).
    pub fn write_abs_mouse(&self, x: i32, y: i32, buttons: u8) {
        let buf = [
            1,
            buttons,
            (x & 0xFF) as u8,
            (x >> 8) as u8,
            (y & 0xFF) as u8,
            (y >> 8) as u8,
        ];
        write_report(self.abs_mouse.as_deref(), "absolute mouse", &buf);
    }

    pub fn write_rel_mouse(&self, dx: i32, dy: i32, buttons: u8) {
        if let Some(mouse) = &self.rel_mouse {
            mouse.write_movement(dx, dy, buttons);
        }
    }

    /// Fractional notches, converted to the host-selected wheel resolution.
    pub fn write_wheel(&self, source: u64, x: f64, y: f64, high_precision: bool, relative: bool) {
        if relative {
            if let Some(scroll) = &self.scroll {
                scroll.forget_source(source);
            }
            if let Some(mouse) = &self.rel_mouse {
                mouse.write_scroll(source, y);
            }
            return;
        }
        if let Some(mouse) = &self.rel_mouse {
            mouse.forget_source(source);
        }
        if let Some(scroll) = &self.scroll {
            scroll.write(source, x, y, high_precision);
        }
    }

    pub fn forget_scroll_source(&self, source: u64) {
        if let Some(mouse) = &self.rel_mouse {
            mouse.forget_source(source);
        }
        if let Some(scroll) = &self.scroll {
            scroll.forget_source(source);
        }
    }

    /// A one-count nudge on the relative mouse; no-op if no relative mouse is
    /// enabled (an absolute report would warp the cursor to a screen corner).
    pub fn jiggle_mouse(&self) -> Result<(), eyre::Error> {
        if self.rel_mouse.is_none() {
            debug!("no relative mouse HID function, skipping mouse jiggle");
            return Ok(());
        }
        let dx = rand::random_range(-1..2);
        let dy = rand::random_range(-1..2);
        self.write_rel_mouse(dx, dy, 0);
        Ok(())
    }

    fn runtime_file(&self, id: u64) -> Option<&File> {
        self.runtime
            .iter()
            .find_map(|(rid, f)| (*rid == id).then_some(f.as_ref()))
    }
}

#[repr(C)]
struct CachedHidReport {
    id: u8,
    userspace_req: u8,
    length: u16,
    data: [u8; 64],
    padding: [u8; 4],
}

fn cache_hid_report(file: &File, report_id: u32, payload: &[u8]) {
    let mut data = [0u8; 64];
    let len = if report_id != 0 && payload.first().copied() != Some(report_id as u8) {
        let n = payload.len().min(63);
        data[0] = report_id as u8;
        data[1..1 + n].copy_from_slice(&payload[..n]);
        1 + n
    } else {
        let n = payload.len().min(64);
        data[..n].copy_from_slice(&payload[..n]);
        n
    };
    if len == 0 {
        return;
    }
    let report = CachedHidReport {
        id: data[0],
        userspace_req: 1,
        length: len as u16,
        data,
        padding: [0; 4],
    };
    const WRITE_GET_REPORT: libc::c_ulong = (1 << 30)
        | ((size_of::<CachedHidReport>() as libc::c_ulong) << 16)
        | (b'g' as libc::c_ulong) << 8
        | 0x42;
    unsafe {
        libc::ioctl(file.as_raw_fd(), WRITE_GET_REPORT, &report);
    }
}

fn read_get_report_id(file: &File) -> Option<u8> {
    let mut id = 0u8;
    const READ_GET_REPORT_ID: libc::c_ulong =
        (2 << 30) | (1 << 16) | ((b'g' as libc::c_ulong) << 8) | 0x41;
    let res = unsafe { libc::ioctl(file.as_raw_fd(), READ_GET_REPORT_ID, &mut id) };
    (res >= 0).then_some(id)
}

/// One report to one function. Never blocks (module docs); the outcomes
/// that are not delivery are all "the host is not there to deliver to",
/// which the wire contract already treats as fire-and-forget.
fn write_report(file: Option<&File>, what: &str, buf: &[u8]) {
    let Some(mut file) = file else {
        trace!("{what} HID function not available");
        return;
    };
    match file.write(buf) {
        Ok(_) => {}
        // No host configured the gadget (unplugged, or mid re-enumeration).
        Err(e) if e.raw_os_error() == Some(ESHUTDOWN) => {
            trace!("{what} report dropped: not connected to a host");
        }
        // Only a kernel without overwrite mode answers this; the report
        // is lost rather than waited for, so make it visible.
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
            warn!("{what} report dropped: endpoint busy (kernel HID overwrite mode inactive?)");
        }
        Err(e) => warn!("failed to write {what} report: {e}"),
    }
}

fn open_report_file(path: &Path) -> Result<Arc<File>, eyre::Error> {
    // Non-blocking so that a kernel without overwrite mode fails a write
    // (warned above) instead of parking the input handler on a host that
    // stopped polling.
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    Ok(Arc::new(file))
}

/// Keyboard output reports carry the lock-LED state; mirror them into
/// [`KEYBOARD_LED`] until cancelled or the device goes away.
async fn read_keyboard_leds(path: std::path::PathBuf, cancel: CancellationToken) {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)
        .and_then(AsyncFd::new)
    {
        Ok(file) => file,
        Err(e) => {
            warn!("cannot open keyboard HID device for LED reports: {e}");
            return;
        }
    };
    cancel
        .run_until_cancelled(async move {
            let mut buf = [0u8; 64];
            loop {
                let mut guard = match file.readable().await {
                    Ok(guard) => guard,
                    Err(e) => {
                        warn!("error waiting for keyboard HID device: {e}");
                        return;
                    }
                };
                match guard.try_io(|inner| inner.get_ref().read(&mut buf)) {
                    Ok(Ok(n)) if n > 0 => {
                        let led = KeyboardLedMask::from_bits_truncate(buf[0]);
                        info!("keyboard LED state: {led:?}");
                        KEYBOARD_LED.send_replace(led);
                    }
                    Ok(Ok(_)) => return,
                    Ok(Err(e)) => {
                        warn!("error reading keyboard HID device: {e}");
                        return;
                    }
                    Err(_would_block) => {}
                }
            }
        })
        .await;
}

// ---- Gadget manager --------------------------------------------------------

pub struct UsbManager {
    gadget: Option<Gadget>,
    /// Cancels and joins the readers before tearing down their gadget.
    cancellation_token: Option<CancellationToken>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    /// Bumped by every rebuild: a medium attached to an older gadget is gone.
    generation: u64,
}

impl UsbManager {
    fn new() -> Self {
        Self {
            gadget: None,
            cancellation_token: None,
            tasks: Vec::new(),
            generation: 0,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    async fn close(&mut self) -> eyre::Result<()> {
        HID_REPORTS.send_replace(HidReports::default());
        if let Some(cancel) = self.cancellation_token.take() {
            cancel.cancel();
        }
        for task in self.tasks.drain(..) {
            if let Err(e) = task.await {
                warn!("USB background task failed: {e}");
            }
        }
        KEYBOARD_LED.send_replace(KeyboardLedMask::empty());
        USB_STATE.send_replace("closed".to_string());
        if let Some(gadget) = self.gadget.take() {
            tokio::task::spawn_blocking(move || gadget.remove()).await??;
            sleep(Duration::from_millis(300)).await;
        }
        Ok(())
    }

    /// Tear down and rebuild the gadget for `cfg`. The target host sees a
    /// disconnect + re-enumeration. Publish handles only after full setup,
    /// including opening every enabled HID device, succeeds. The empty LUN
    /// starts out as `lun_mode`, so that a medium re-attached right after
    /// does not change the device type the host has just enumerated.
    pub async fn apply_config(
        &mut self,
        cfg: &proto::UsbConfig,
        lun_mode: LunMode,
    ) -> eyre::Result<()> {
        self.generation += 1;
        self.close().await?;
        let cfg = cfg.clone();
        let runtime_hids = RUNTIME_HIDS.lock().unwrap().clone();
        let prepared = tokio::task::spawn_blocking(move || -> eyre::Result<_> {
            let Some(gadget) = Gadget::rebuild(&cfg, lun_mode, &runtime_hids)? else {
                return Ok(None);
            };
            let paths = gadget.hid_devices()?;
            let mut runtime = Vec::with_capacity(paths.runtime.len());
            for (id, path) in paths.runtime {
                info!(
                    "bound runtime HID function hid.redirect{id} at {}",
                    path.display()
                );
                runtime.push((id, open_report_file(&path)?));
            }
            let mut reports = HidReports {
                keyboard: paths
                    .keyboard
                    .as_deref()
                    .map(open_report_file)
                    .transpose()?,
                abs_mouse: paths
                    .abs_mouse
                    .as_deref()
                    .map(open_report_file)
                    .transpose()?,
                rel_mouse: paths
                    .rel_mouse
                    .as_deref()
                    .map(open_report_file)
                    .transpose()?
                    .map(scroll::RelativeMouse::new),
                scroll: None,
                runtime,
            };
            reports.scroll = reports
                .abs_mouse
                .clone()
                .map(scroll::ScrollDevice::new)
                .transpose()?;
            Ok(Some((gadget, reports, paths.keyboard)))
        })
        .await??;
        let Some((gadget, reports, keyboard_path)) = prepared else { return Ok(()) };

        let udc = gadget.udc();
        self.gadget = Some(gadget);
        let cancel = CancellationToken::new();
        self.cancellation_token = Some(cancel.clone());
        if let Some(path) = keyboard_path {
            self.tasks
                .push(tokio::spawn(read_keyboard_leds(path, cancel.clone())));
        }
        if let Some(scroll) = &reports.scroll {
            self.tasks
                .push(tokio::spawn(scroll.clone().read_features(cancel.clone())));
            self.tasks
                .push(tokio::spawn(scroll.clone().pace_reports(cancel.clone())));
        }
        HID_REPORTS.send_replace(reports);

        // The UDC state file has no change notification; poll it.
        self.tasks.push(tokio::spawn(async move {
            cancel
                .run_until_cancelled(async move {
                    loop {
                        let state = match udc.state() {
                            Ok(state) => state,
                            Err(e) => {
                                warn!("failed to read UDC state: {e}");
                                return;
                            }
                        };
                        USB_STATE.send_if_modified(|prev| {
                            if *prev != state {
                                info!("USB state changed: {state}");
                                *prev = state;
                                true
                            } else {
                                false
                            }
                        });
                        sleep(Duration::from_millis(100)).await;
                    }
                })
                .await;
        }));
        Ok(())
    }

    /// Briefly detach the entire gadget from the UDC and reattach.
    ///
    /// SCSI-level media-change signals (Unit Attention / SS_MEDIUM_NOT_PRESENT)
    /// aren't enough for some hosts: macOS in particular keeps an auto-mounted
    /// CDROM volume alive across media-change events, so the target keeps seeing
    /// the old ISO's label and size even after we swap the backing file.
    /// A UDC unbind forces the host to observe a real USB device-disconnect,
    /// drops any auto-mounts, then enumerates fresh on rebind.
    ///
    /// Side effect: every other function on this gadget (HID keyboard/mouse)
    /// also disconnects for the duration of the bounce (~800ms).
    async fn bounce_udc(&self) -> Result<(), eyre::Error> {
        let Some(gadget) = &self.gadget else { return Ok(()) };
        tokio::task::block_in_place(|| gadget.set_bound(false))
            .map_err(|e| eyre::eyre!("failed to unbind UDC: {e}"))?;
        sleep(Duration::from_millis(800)).await;
        tokio::task::block_in_place(|| gadget.set_bound(true))
            .map_err(|e| eyre::eyre!("failed to rebind UDC: {e}"))?;
        Ok(())
    }

    /// Attach `image_path` as `mode`, dropping whatever medium is
    /// attached (the caller makes sure there is none the host could
    /// mistake it for, see `storage`).
    ///
    /// The UDC is bounced — see [`Self::bounce_udc`] — for a CD-ROM, and
    /// whenever the device type changes, since hosts cache INQUIRY.
    pub async fn mount_image(
        &self,
        image_path: &std::path::Path,
        mode: LunMode,
    ) -> Result<(), eyre::Error> {
        let gadget = self.mass_storage_gadget()?;
        let bounce = mode == LunMode::Cdrom || gadget.lun_mode() == LunMode::Cdrom;
        // Load while the bounce is still pending, so the host enumerates
        // a fresh device with the new disc already loaded — a single
        // host-visible state transition instead of "no medium" → "new
        // medium", which some hosts (macOS) coalesce in a way that
        // preserves stale auto-mounts.
        tokio::task::block_in_place(|| -> eyre::Result<()> {
            gadget.eject()?;
            gadget.load(image_path, mode)
        })?;
        if bounce {
            self.bounce_udc().await?;
        }
        info!("mounted image {} as {mode:?}", image_path.display());
        Ok(())
    }

    /// Attach a backing file to a freshly built gadget, before the host
    /// has seen any medium (or to an empty LUN right before a bounce) —
    /// no eject, no UDC bounce. Ok(false) when the gadget has no
    /// mass-storage function.
    #[cfg_attr(not(feature = "onboard_storage_emulation"), allow(dead_code))]
    pub fn attach_image(
        &self,
        image_path: &std::path::Path,
        mode: LunMode,
    ) -> Result<bool, eyre::Error> {
        let Some(gadget) = self.gadget.as_ref().filter(|g| g.has_mass_storage()) else {
            return Ok(false);
        };
        tokio::task::block_in_place(|| gadget.load(image_path, mode))?;
        info!("attached image {} as {mode:?}", image_path.display());
        Ok(true)
    }

    /// Detach the medium (even one the host has locked); the host sees
    /// "medium not present" on its next command. A CD-ROM also bounces
    /// the UDC so the target fully releases the device (macOS keeps
    /// auto-mounted discs).
    pub async fn unmount_image(&self) -> eyre::Result<()> {
        let gadget = self.mass_storage_gadget()?;
        tokio::task::block_in_place(|| gadget.eject())?;
        if gadget.lun_mode() == LunMode::Cdrom {
            self.bounce_udc().await?;
        }
        Ok(())
    }

    /// Bounce the UDC on request (see [`Self::bounce_udc`]); the
    /// attached medium, if any, stays attached.
    pub async fn reconnect(&self) -> eyre::Result<()> {
        if self.gadget.is_none() {
            return Err(eyre::eyre!("the USB gadget is not active"));
        }
        self.bounce_udc().await?;
        info!("reconnected USB gadget");
        Ok(())
    }

    pub fn lun_host_state(&self) -> Option<eyre::Result<LunHostState>> {
        let gadget = self.gadget.as_ref().filter(|g| g.has_mass_storage())?;
        Some(gadget.host_state())
    }

    pub fn lun_mode(&self) -> Option<LunMode> {
        let gadget = self.gadget.as_ref().filter(|g| g.has_mass_storage())?;
        Some(gadget.lun_mode())
    }

    #[cfg_attr(not(feature = "onboard_storage_emulation"), allow(dead_code))]
    pub fn has_mass_storage(&self) -> bool {
        self.gadget.as_ref().is_some_and(|g| g.has_mass_storage())
    }

    fn mass_storage_gadget(&self) -> eyre::Result<&Gadget> {
        self.gadget
            .as_ref()
            .filter(|g| g.has_mass_storage())
            .ok_or_else(|| eyre::eyre!("mass storage function is not enabled"))
    }
}

// ---- Process-wide gadget manager -------------------------------------------

/// The one USB gadget on the device. A `tokio::Mutex` because callers hold
/// it across awaits (configfs writes, the UDC bounce). HID writes do not
/// go through it: they use the lock-free [`hid_reports`] snapshot.
static MANAGER: LazyLock<tokio::sync::Mutex<UsbManager>> =
    LazyLock::new(|| tokio::sync::Mutex::new(UsbManager::new()));

pub async fn manager() -> tokio::sync::MutexGuard<'static, UsbManager> {
    MANAGER.lock().await
}

/// The manager if nobody holds it, for pollers that would rather skip.
pub fn try_manager() -> Option<tokio::sync::MutexGuard<'static, UsbManager>> {
    MANAGER.try_lock().ok()
}

struct UsbStateSource;

impl PropertySource for UsbStateSource {
    fn number(&self) -> u32 {
        proto::property::Prop::UsbState(Default::default()).number()
    }
    fn current(&self) -> Option<proto::property::Prop> {
        Some(proto::property::Prop::UsbState(proto::UsbState {
            state: USB_STATE.borrow().clone(),
        }))
    }
}

pub fn init(registry: &mut Registry) {
    registry.register(Box::new(UsbStateSource));
}

/// Supervised task: apply the gadget config on boot and on every
/// `UsbConfig` change, and broadcast `usb_state` transitions.
pub async fn run(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
    let mut cfg_rx = config::subscribe();
    let mut current = cfg_rx.borrow_and_update().usb.clone().unwrap_or_default();
    apply(&current).await;
    let mut state_rx = USB_STATE.subscribe();
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return manager().await.close().await,
            changed = cfg_rx.changed() => {
                if changed.is_err() {
                    return Ok(()); // config store is static; unreachable
                }
                let new = cfg_rx.borrow_and_update().usb.clone().unwrap_or_default();
                if new != current {
                    current = new;
                    apply(&current).await;
                }
            }
            changed = state_rx.changed() => {
                if changed.is_err() {
                    return Ok(()); // sender is static; unreachable
                }
                let state = state_rx.borrow_and_update().clone();
                bus.property(proto::property::Prop::UsbState(proto::UsbState { state }));
            }
        }
    }
}

async fn apply(cfg: &proto::UsbConfig) {
    if !cfg.gamepad.unwrap_or(true) {
        RUNTIME_HIDS.lock().unwrap().clear();
    }
    let lun_mode = crate::storage::persisted_lun_mode();
    if let Err(e) = manager().await.apply_config(cfg, lun_mode).await {
        warn!("failed to apply USB gadget config: {e:#}");
    }
    // The rebuild dropped any mounted medium; let the virtual-media
    // subsystem reconcile (stop stale HTTP sessions, re-attach the
    // persisted storage image).
    crate::storage::gadget_applied().await;
}

async fn reapply() {
    let cfg = config::read().usb.clone().unwrap_or_default();
    apply(&cfg).await;
}

/// Bidirectional runtime HID redirect session for one WebHID device.
/// Frames between byte-activity summaries (see the diagnostic in
/// [`run_hid_channel`]).
const ACTIVITY_FRAMES: u32 = 240;

struct ByteActivity {
    min: u8,
    max: u8,
    changes: u32,
    last: u8,
}

/// `0:03-03(0) 1:00-0f(2) …` — per payload byte: min-max(changes).
fn describe_activity(stats: &[ByteActivity]) -> String {
    stats
        .iter()
        .enumerate()
        .map(|(i, s)| format!("{i}:{:02x}-{:02x}({})", s.min, s.max, s.changes))
        .collect::<Vec<_>>()
        .join(" ")
}

pub async fn run_hid_channel(
    mut incoming: mpsc::Receiver<Vec<u8>>,
    outgoing: mpsc::Sender<Vec<u8>>,
    cancel: CancellationToken,
) {
    use proto::hid_client_message::Msg as ClientMsg;
    use proto::hid_server_message::Msg as ServerMsg;

    let mut id: Option<u64> = None;
    let mut use_report_ids = false;
    let mut logged_reports = 0u32;
    let mut activity: Vec<ByteActivity> = Vec::new();
    let mut activity_frames = 0u32;
    let mut reports_rx = HID_REPORTS.subscribe();
    let mut async_file: Option<AsyncFd<File>> = None;

    info!("hid redirect channel connected");

    let update_fd =
        |id: Option<u64>, rx: &mut watch::Receiver<HidReports>| -> Option<AsyncFd<File>> {
            let id = id?;
            let file = rx.borrow_and_update().runtime_file(id)?.try_clone().ok()?;
            AsyncFd::with_interest(file, Interest::READABLE | Interest::PRIORITY).ok()
        };

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            changed = reports_rx.changed(), if id.is_some() => {
                if changed.is_err() {
                    break;
                }
                async_file = update_fd(id, &mut reports_rx);
                if async_file.is_none() {
                    break;
                }
            }
            frame = incoming.recv() => {
                let Some(frame) = frame else { break };
                let Ok(msg) = proto::HidClientMessage::decode(&*frame) else { continue };
                match msg.msg {
                    Some(ClientMsg::Open(open)) if id.is_none() => {
                        let gamepad_enabled = config::read()
                            .usb
                            .as_ref()
                            .and_then(|u| u.gamepad)
                            .unwrap_or(true);
                        if !gamepad_enabled || open.report_desc.is_empty() || open.report_desc.len() > 4096 {
                            warn!(
                                "rejecting hid.redirect open: enabled={gamepad_enabled}, desc_len={}",
                                open.report_desc.len()
                            );
                            break;
                        }
                        use_report_ids = descriptor_uses_report_ids(&open.report_desc);
                        let new_id = NEXT_RUNTIME_ID.fetch_add(1, Ordering::Relaxed);
                        let desc_hex: String = open
                            .report_desc
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect();
                        info!(
                            "opening hid.redirect{new_id}: vid=0x{:04x} pid=0x{:04x} report_len={} no_out_ep={} use_report_ids={use_report_ids} desc=({}B) {desc_hex}",
                            open.vendor_id,
                            open.product_id,
                            open.report_length,
                            open.no_out_endpoint,
                            open.report_desc.len()
                        );
                        {
                            let mut list = RUNTIME_HIDS.lock().unwrap();
                            // Kernel f_hid has 4 minors total (1 keyboard + up to 3 redirect).
                            if list.len() >= 3 {
                                warn!("hid.redirect limit reached (3 active)");
                                break;
                            }
                            list.push(RuntimeHid {
                                id: new_id,
                                vendor_id: (open.vendor_id & 0xffff) as u16,
                                product_id: (open.product_id & 0xffff) as u16,
                                report_desc: open.report_desc,
                                report_length: (open.report_length as u16)
                                    .clamp(1, MAX_REDIRECT_REPORT as u16),
                                no_out_endpoint: open.no_out_endpoint,
                            });
                        }
                        id = Some(new_id);
                        reapply().await;
                        async_file = update_fd(id, &mut reports_rx);
                        info!(
                            "hid.redirect{new_id} ready: fd_open={}",
                            async_file.is_some()
                        );
                    }
                    Some(ClientMsg::InputReport(r)) => {
                        let Some(rid) = id else { continue };
                        crate::input::record_activity();
                        let reports = hid_reports();
                        let Some(file) = reports.runtime_file(rid) else {
                            if logged_reports < 5 {
                                warn!("hid.redirect{rid} input report dropped: no runtime_file");
                                logged_reports += 1;
                            }
                            continue;
                        };
                        // A gamepad report can be larger than 64 bytes (a
                        // DualShock in Bluetooth mode is 78), so the buffer
                        // follows the function's own report length, not the
                        // old fixed 64-byte ceiling.
                        let mut buf = vec![0u8; MAX_REDIRECT_REPORT];
                        let len = if r.report_id != 0 {
                            let n = r.data.len().min(MAX_REDIRECT_REPORT - 1);
                            buf[0] = r.report_id as u8;
                            buf[1..1 + n].copy_from_slice(&r.data[..n]);
                            1 + n
                        } else {
                            let n = r.data.len().min(MAX_REDIRECT_REPORT);
                            buf[..n].copy_from_slice(&r.data[..n]);
                            n
                        };
                        if len > 0 {
                            if logged_reports < 5 {
                                let hex: String =
                                    buf[..len].iter().map(|b| format!("{b:02x}")).collect();
                                info!(
                                    "hid.redirect{rid} write input report_id={} len={len} data={hex}",
                                    r.report_id
                                );
                                logged_reports += 1;
                            }
                            // The report descriptor is rebuilt from WebHID's
                            // collection tree, which carries no bit offsets, so
                            // when a field lands on the wrong byte there is no
                            // other way to tell which declared field is which
                            // than watching the bytes move. Summarize the first
                            // frames per session: min/max and change count per
                            // payload byte says which byte follows which
                            // control. Four summaries, then it goes quiet.
                            if activity_frames < ACTIVITY_FRAMES * 4 {
                                if activity.len() < len {
                                    for i in activity.len()..len {
                                        activity.push(ByteActivity {
                                            min: buf[i],
                                            max: buf[i],
                                            changes: 0,
                                            last: buf[i],
                                        });
                                    }
                                }
                                for (i, byte) in buf[..len].iter().enumerate() {
                                    let stat = &mut activity[i];
                                    if *byte != stat.last {
                                        stat.changes += 1;
                                        stat.last = *byte;
                                    }
                                    stat.min = stat.min.min(*byte);
                                    stat.max = stat.max.max(*byte);
                                }
                                activity_frames += 1;
                                if activity_frames % ACTIVITY_FRAMES == 0 {
                                    info!(
                                        "hid.redirect{rid} byte activity after {activity_frames} frames ({len} bytes): {}",
                                        describe_activity(&activity[..len])
                                    );
                                }
                            }
                            write_report(Some(file), "hid.redirect", &buf[..len]);
                        }
                    }
                    Some(ClientMsg::FeatureReport(r)) => {
                        let Some(rid) = id else { continue };
                        let reports = hid_reports();
                        if let Some(file) = reports.runtime_file(rid) {
                            cache_hid_report(file, r.report_id, &r.data);
                        }
                    }
                    _ => {}
                }
            }
            ev = wait_hid_fd(&mut async_file) => match ev {
                Some(HidFdEvent::Output(buf, n)) => {
                    // Forwarded verbatim: the host writes its own protocol (a
                    // Switch rumble packet, a DualShock lightbar command) and the
                    // physical pad is the only thing that can interpret it. The
                    // trade is that a pad whose protocol differs sees those bytes
                    // as a motor command and can be parked in a rumble.
                    let (report_id, data) = if use_report_ids {
                        (buf[0] as u32, buf[1..n].to_vec())
                    } else {
                        (0, buf[..n].to_vec())
                    };
                    let msg = proto::HidServerMessage {
                        msg: Some(ServerMsg::OutputReport(proto::HidReportData {
                            report_id,
                            data,
                        })),
                    };
                    let _ = outgoing.try_send(msg.encode_to_vec());
                }
                Some(HidFdEvent::GetFeature(report_id)) => {
                    let msg = proto::HidServerMessage {
                        msg: Some(ServerMsg::GetFeatureReport(report_id as u32)),
                    };
                    let _ = outgoing.try_send(msg.encode_to_vec());
                }
                None => {
                    async_file = None;
                }
            }
        }
    }

    if let Some(rid) = id {
        info!("closing hid.redirect{rid}");
        RUNTIME_HIDS.lock().unwrap().retain(|r| r.id != rid);
        reapply().await;
    }
}

enum HidFdEvent {
    Output(Vec<u8>, usize),
    GetFeature(u8),
}

async fn wait_hid_fd(fd: &mut Option<AsyncFd<File>>) -> Option<HidFdEvent> {
    let Some(file) = fd.as_ref() else {
        return std::future::pending().await;
    };
    loop {
        let mut guard = file
            .ready(Interest::READABLE | Interest::PRIORITY)
            .await
            .ok()?;
        let ready = guard.ready();
        if ready.is_priority() {
            guard.clear_ready_matching(tokio::io::Ready::PRIORITY);
            if let Some(id) = read_get_report_id(file.get_ref()) {
                return Some(HidFdEvent::GetFeature(id));
            }
        }
        if ready.is_readable() {
            let mut buf = vec![0u8; MAX_REDIRECT_REPORT];
            match guard.try_io(|inner| inner.get_ref().read(&mut buf)) {
                Ok(Ok(n)) if n > 0 => return Some(HidFdEvent::Output(buf, n)),
                Ok(Ok(_)) => {
                    sleep(Duration::from_millis(50)).await;
                }
                Ok(Err(e)) if matches!(e.raw_os_error(), Some(libc::ESHUTDOWN | libc::ENOMEM)) => {
                    sleep(Duration::from_millis(100)).await;
                }
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Ok(Err(_)) => return None,
                Err(_would_block) => {}
            }
        }
    }
}

fn descriptor_uses_report_ids(desc: &[u8]) -> bool {
    let mut i = 0;
    while i < desc.len() {
        let prefix = desc[i];
        i += 1;
        if prefix == 0xfe {
            if i >= desc.len() {
                break;
            }
            i += 2 + desc[i] as usize;
            continue;
        }
        let size = match prefix & 0x03 {
            3 => 4,
            s => s as usize,
        };
        if i + size > desc.len() {
            break;
        }
        if (prefix & 0xfc) == 0x84 && size == 1 {
            return true;
        }
        i += size;
    }
    false
}
