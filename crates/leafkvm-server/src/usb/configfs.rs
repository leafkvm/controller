// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Configfs lifecycle for LeafKVM's single composite gadget.
//!
//! Adapted from usb-gadget 1.2.0 by Sebastian Urban and the usb-gadget authors
//! (Apache-2.0). This backend only supports LeafKVM's
//! HID interfaces and one removable LUN, presented as a CD-ROM or a disk.

use std::ffi::OsString;
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, WrapErr as _};
use leafkvm_common::proto::UsbConfig;
use tracing::warn;

use super::hid::HidKind;
use super::{LunHostState, LunMode};

const GADGET_ROOT: &str = "/sys/kernel/config/usb_gadget";
const UDC_ROOT: &str = "/sys/class/udc";
const GADGET_NAME: &str = "leafkvm";
const CONFIG: &str = "configs/c.1";
const STRINGS: &str = "strings/0x0409";
const STORAGE_FUNCTION: &str = "functions/mass_storage.lun";
const STORAGE_LUN: &str = "lun.0";

/// Endpoint bInterval at every speed: 4 ms at full speed, 1 ms at high speed.
const HID_INTERVAL: u8 = 4;

/// bInterval for a redirected device. bInterval is in frames at full speed
/// and in 2^(n-1) microframes at high speed, so 1 is the fastest either bus
/// allows (1 ms / 125 us). A keyboard does not care, but a gamepad polled at
/// 1 kHz does: 4 would cap it at 1 kHz on high speed and 250 Hz on full speed.
const REDIRECT_INTERVAL: u8 = 1;

#[derive(Clone)]
pub(super) struct Udc {
    name: OsString,
}

impl Udc {
    fn discover() -> eyre::Result<Self> {
        let mut names = fs::read_dir(UDC_ROOT)
            .wrap_err("cannot list USB device controllers")?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        names.sort();
        let name = names
            .into_iter()
            .next()
            .ok_or_else(|| eyre::eyre!("no UDC available"))?;
        Ok(Self { name })
    }

    pub fn state(&self) -> io::Result<String> {
        fs::read_to_string(Path::new(UDC_ROOT).join(&self.name).join("state"))
            .map(|state| state.trim().to_owned())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RuntimeHid {
    pub id: u64,
    pub vendor_id: u16,
    pub product_id: u16,
    pub report_desc: Vec<u8>,
    pub report_length: u16,
    pub no_out_endpoint: bool,
}

#[derive(Default)]
pub(super) struct HidDevices {
    pub keyboard: Option<PathBuf>,
    pub abs_mouse: Option<PathBuf>,
    pub rel_mouse: Option<PathBuf>,
    pub runtime: Vec<(u64, PathBuf)>,
}

/// Owns the tree as soon as its root directory is created, including during
/// setup. A failed attribute write, link, bind, or device lookup drops it and
/// removes the partial gadget. Explicit removal surfaces teardown errors.
pub(super) struct Gadget {
    dir: PathBuf,
    udc: Udc,
    hids: [bool; 3],
    runtime_ids: Vec<u64>,
    mass_storage: bool,
    /// What the LUN presents; only changed while it has no backing file.
    lun_mode: Mutex<LunMode>,
    removed: bool,
}

impl Gadget {
    pub fn rebuild(
        cfg: &UsbConfig,
        lun_mode: LunMode,
        runtime_hids: &[RuntimeHid],
    ) -> eyre::Result<Option<Self>> {
        let runtime_hids = if cfg.gamepad.unwrap_or(true) {
            runtime_hids
        } else {
            &[]
        };
        let has_runtime = !runtime_hids.is_empty();
        let enabled = cfg.keyboard
            || (!has_runtime && (cfg.absolute_mouse || cfg.relative_mouse))
            || has_runtime
            || cfg.mass_storage;
        let dir = Path::new(GADGET_ROOT).join(GADGET_NAME);
        // An unclean exit leaves the kernel's gadget tree behind. Always
        // remove our reserved tree first, including partially built trees
        // and when the new config disables every function.
        remove_at(&dir)?;
        if !enabled {
            return Ok(None);
        }
        Self::create_at(dir, Udc::discover()?, cfg, lun_mode, runtime_hids).map(Some)
    }

    fn create_at(
        dir: PathBuf,
        udc: Udc,
        cfg: &UsbConfig,
        lun_mode: LunMode,
        runtime_hids: &[RuntimeHid],
    ) -> eyre::Result<Self> {
        fs::create_dir(&dir).wrap_err_with(|| format!("cannot create {}", dir.display()))?;
        let has_runtime = !runtime_hids.is_empty();
        let hids = HidKind::ALL.map(|kind| match kind {
            HidKind::Keyboard => kind.enabled(cfg),
            HidKind::AbsoluteMouse | HidKind::RelativeMouse => !has_runtime && kind.enabled(cfg),
        });
        let gadget = Self {
            dir,
            udc,
            hids,
            runtime_ids: runtime_hids.iter().map(|r| r.id).collect(),
            mass_storage: cfg.mass_storage,
            lun_mode: Mutex::new(lun_mode),
            removed: false,
        };

        for (attr, value) in [
            ("bDeviceClass", "0x00"),
            ("bDeviceSubClass", "0x00"),
            ("bDeviceProtocol", "0x00"),
            ("bMaxPacketSize0", "0x40"),
            ("bcdDevice", "0x0000"),
            ("bcdUSB", "0x0200"),
        ] {
            write(&gadget.dir.join(attr), value)?;
        }
        // Present the redirected device's own identity. Hosts pick drivers by
        // VID/PID, and so does Chrome's gamepad mapping on macOS, so a pad has
        // to look like itself rather than like LeafKVM; a device that reports
        // no product id keeps the configured identity.
        let (vendor_id, product_id) = runtime_hids
            .iter()
            .find(|r| r.product_id != 0)
            .map_or((cfg.vendor_id as u16, cfg.product_id as u16), |r| {
                (r.vendor_id, r.product_id)
            });
        write(&gadget.dir.join("idVendor"), format!("0x{vendor_id:04x}"))?;
        write(&gadget.dir.join("idProduct"), format!("0x{product_id:04x}"))?;
        let strings = gadget.dir.join(STRINGS);
        fs::create_dir(&strings)?;
        write(&strings.join("manufacturer"), &cfg.manufacturer)?;
        write(&strings.join("product"), &cfg.product)?;
        write(&strings.join("serialnumber"), &cfg.serial_number)?;

        // Write EVERY function attribute before ANY configuration link. In
        // the kernel, config_usb_cfg_link() calls usb_get_function(), and
        // hidg_alloc() copies the options and increments opts->refcnt. HID
        // option stores (including interval and overwrite) then return EBUSY,
        // even before UDC binding. Moving these writes after linking is wrong.
        let mut functions = Vec::new();
        for (kind, enabled) in HidKind::ALL.into_iter().zip(gadget.hids) {
            if !enabled {
                continue;
            }
            let dir = gadget.dir.join("functions").join(kind.name());
            fs::create_dir(&dir)?;
            let desc = kind.descriptor();
            write(&dir.join("subclass"), desc.sub_class.to_string())?;
            write(&dir.join("protocol"), desc.protocol.to_string())?;
            write(&dir.join("report_desc"), desc.report_desc)?;
            write(&dir.join("report_length"), desc.report_len.to_string())?;
            write(
                &dir.join("no_out_endpoint"),
                if desc.no_out_endpoint { "1" } else { "0" },
            )?;
            write(&dir.join("interval"), HID_INTERVAL.to_string())?;
            // Required kernel extension: silently ignoring its absence would
            // break the input subsystem's newest-state delivery contract.
            write(&dir.join("overwrite"), "1")?;
            functions.push(dir);
        }
        for rh in runtime_hids {
            let dir = gadget
                .dir
                .join("functions")
                .join(format!("hid.redirect{}", rh.id));
            fs::create_dir(&dir)?;
            write(&dir.join("subclass"), "0")?;
            write(&dir.join("protocol"), "0")?;
            write(&dir.join("report_desc"), &rh.report_desc)?;
            write(&dir.join("report_length"), rh.report_length.to_string())?;
            write(
                &dir.join("no_out_endpoint"),
                if rh.no_out_endpoint { "1" } else { "0" },
            )?;
            write(&dir.join("interval"), REDIRECT_INTERVAL.to_string())?;
            write(&dir.join("overwrite"), "1")?;
            functions.push(dir);
        }
        if cfg.mass_storage {
            let dir = gadget.dir.join(STORAGE_FUNCTION);
            fs::create_dir(&dir)?;
            // The kernel creates lun.0 automatically; never mkdir/rmdir it.
            // Removable: hosts may lock and eject it, and medium changes
            // are plain unit attentions.
            let lun = dir.join(STORAGE_LUN);
            write(&lun.join("nofua"), "0")?;
            write(&lun.join("removable"), "1")?;
            write_lun_mode(&lun, lun_mode)?;
            functions.push(dir);
        }

        let config = gadget.dir.join(CONFIG);
        fs::create_dir(&config)?;
        // Bus-powered with remote wakeup, 500 mA max.
        write(&config.join("bmAttributes"), "0xa0")?;
        write(&config.join("MaxPower"), "500")?;
        fs::create_dir(config.join(STRINGS))?;
        write(&config.join(STRINGS).join("configuration"), "cfg")?;
        for dir in functions {
            symlink(&dir, config.join(dir.file_name().unwrap()))?;
        }
        gadget.set_bound(true)?;
        Ok(gadget)
    }

    pub fn udc(&self) -> Udc {
        self.udc.clone()
    }

    pub fn hid_devices(&self) -> eyre::Result<HidDevices> {
        let mut devices = HidDevices::default();
        // udev/devtmpfs may lag binding. One deadline covers all interfaces.
        let deadline = Instant::now() + Duration::from_secs(1);
        for (kind, enabled) in HidKind::ALL.into_iter().zip(self.hids) {
            if !enabled {
                continue;
            }
            let dev = self.dir.join("functions").join(kind.name()).join("dev");
            let (major, minor) = device_numbers(&fs::read_to_string(&dev)?)?;
            let path = loop {
                match device_path(major, minor) {
                    Ok(path) => break path,
                    Err(e) if e.kind() == ErrorKind::NotFound && Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(e) => {
                        return Err(e).wrap_err_with(|| format!("waiting for {}", dev.display()));
                    }
                }
            };
            match kind {
                HidKind::Keyboard => devices.keyboard = Some(path),
                HidKind::AbsoluteMouse => devices.abs_mouse = Some(path),
                HidKind::RelativeMouse => devices.rel_mouse = Some(path),
            }
        }
        for &id in &self.runtime_ids {
            let dev = self
                .dir
                .join("functions")
                .join(format!("hid.redirect{id}"))
                .join("dev");
            let (major, minor) = device_numbers(&fs::read_to_string(&dev)?)?;
            let path = loop {
                match device_path(major, minor) {
                    Ok(path) => break path,
                    Err(e) if e.kind() == ErrorKind::NotFound && Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(e) => {
                        return Err(e).wrap_err_with(|| format!("waiting for {}", dev.display()));
                    }
                }
            };
            devices.runtime.push((id, path));
        }
        Ok(devices)
    }

    pub fn set_bound(&self, bound: bool) -> eyre::Result<()> {
        let path = self.dir.join("UDC");
        let value = if bound {
            self.udc.name.as_bytes()
        } else {
            b"\n"
        };
        match fs::write(&path, value) {
            Err(e) if !bound && e.raw_os_error() == Some(libc::ENODEV) => Ok(()),
            result => result.wrap_err_with(|| format!("writing {}", path.display())),
        }
    }

    pub fn has_mass_storage(&self) -> bool {
        self.mass_storage
    }

    pub fn lun_mode(&self) -> LunMode {
        *self.lun_mode.lock().unwrap()
    }

    fn lun(&self) -> eyre::Result<PathBuf> {
        eyre::ensure!(self.mass_storage, "mass storage function is not enabled");
        Ok(self.dir.join(STORAGE_FUNCTION).join(STORAGE_LUN))
    }

    /// Detach the backing file, dropping the host's medium lock if it
    /// holds one: whether that is acceptable is the caller's call. The
    /// kernel flushes the file first, and the host sees "medium not
    /// present" on its next command.
    pub fn eject(&self) -> eyre::Result<()> {
        write(&self.lun()?.join("forced_eject"), "1")
    }

    pub fn load(&self, image: &Path, mode: LunMode) -> eyre::Result<()> {
        eyre::ensure!(image.is_absolute(), "the LUN file path must be absolute");
        let lun = self.lun()?;
        let mut current = self.lun_mode.lock().unwrap();
        if mode != *current {
            // ro returns EBUSY while a file is attached: callers eject first.
            write_lun_mode(&lun, mode)?;
            *current = mode;
        }
        write(&lun.join("file"), image.as_os_str().as_bytes())
    }

    /// The host's view of the LUN. A kernel without the host_state
    /// attribute only tells `present` (from `file`).
    pub fn host_state(&self) -> eyre::Result<LunHostState> {
        let lun = self.lun()?;
        match fs::read_to_string(lun.join("host_state")) {
            Ok(text) => Ok(LunHostState::parse(&text)),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let file = fs::read(lun.join("file")).wrap_err("reading the LUN file")?;
                Ok(LunHostState {
                    present: !file.trim_ascii().is_empty(),
                    ..Default::default()
                })
            }
            Err(e) => Err(e).wrap_err("reading the LUN host_state"),
        }
    }

    pub fn remove(mut self) -> eyre::Result<()> {
        remove_at(&self.dir)?;
        self.removed = true;
        Ok(())
    }
}

impl Drop for Gadget {
    fn drop(&mut self) {
        if !self.removed {
            if let Err(e) = remove_at(&self.dir) {
                warn!("cannot remove gadget {}: {e:#}", self.dir.display());
            }
        }
    }
}

/// Present the LUN as `mode`. Only valid while it has no backing file. A
/// changed device type also needs a re-enumeration: hosts cache INQUIRY.
fn write_lun_mode(lun: &Path, mode: LunMode) -> eyre::Result<()> {
    // INQUIRY: vendor (8), product (16), revision (4).
    let (cdrom, ro, inquiry) = match mode {
        LunMode::Cdrom => ("1", "1", "LeafKVM Virtual CD-ROM  1.00"),
        LunMode::Disk { read_only } => (
            "0",
            if read_only { "1" } else { "0" },
            "LeafKVM Virtual Disk    1.00",
        ),
    };
    // cdrom=1 forces ro=1 itself; leaving CD-ROM mode keeps ro=1 until
    // written, so ro goes second.
    write(&lun.join("cdrom"), cdrom)?;
    write(&lun.join("ro"), ro)?;
    write(&lun.join("inquiry_string"), inquiry)
}

fn write(path: &Path, value: impl AsRef<[u8]>) -> eyre::Result<()> {
    fs::write(path, value).wrap_err_with(|| format!("writing {}", path.display()))
}

fn device_numbers(value: &str) -> io::Result<(u32, u32)> {
    let parse = || {
        let (major, minor) = value.trim().split_once(':')?;
        Some((major.parse().ok()?, minor.parse().ok()?))
    };
    parse().ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "invalid HID device numbers"))
}

fn device_path(major: u32, minor: u32) -> io::Result<PathBuf> {
    let target = libc::makedev(major, minor);
    for entry in fs::read_dir("/dev")? {
        let entry = entry?;
        // An unrelated entry may disappear or be inaccessible while udev is
        // working. It must not prevent finding our character device.
        let Ok(metadata) = entry.metadata() else { continue };
        if metadata.file_type().is_char_device() && metadata.rdev() == target {
            return Ok(entry.path());
        }
    }
    Err(io::Error::new(
        ErrorKind::NotFound,
        format!("no HID device node for {major}:{minor}"),
    ))
}

/// Only remove our reserved gadget, including after an unclean restart.
/// Configfs attributes and default groups belong to the kernel: unlink the
/// configuration's function links, then rmdir user-created directories.
fn remove_at(dir: &Path) -> eyre::Result<()> {
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        result => {
            result?;
        }
    }
    match fs::write(dir.join("UDC"), "\n") {
        Err(e) if e.kind() == ErrorKind::NotFound || e.raw_os_error() == Some(libc::ENODEV) => {}
        result => {
            result.wrap_err("cannot unbind gadget during removal")?;
        }
    }
    for config in entries(&dir.join("configs"))? {
        if !config.file_type()?.is_dir() {
            continue;
        }
        for entry in entries(&config.path())? {
            if entry.file_type()?.is_symlink() {
                fs::remove_file(entry.path())?;
            }
        }
        remove_string_dirs(&config.path().join("strings"))?;
        fs::remove_dir(config.path())?;
    }
    for function in entries(&dir.join("functions"))? {
        if function.file_type()?.is_dir() {
            fs::remove_dir(function.path())?;
        }
    }
    remove_string_dirs(&dir.join("strings"))?;
    fs::remove_dir(dir).wrap_err_with(|| format!("removing {}", dir.display()))
}

fn entries(dir: &Path) -> io::Result<Vec<fs::DirEntry>> {
    match fs::read_dir(dir) {
        Ok(entries) => entries.collect(),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn remove_string_dirs(dir: &Path) -> io::Result<()> {
    for entry in entries(dir)? {
        if entry.file_type()?.is_dir() {
            fs::remove_dir(entry.path())?;
        }
    }
    Ok(())
}
