// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Storage emulation from on-board storage: virtual media whose image is
//! a regular file in the device's own file store (conventionally under
//! `media/`), and the blank disk images made for it. All of it lives in
//! this file so that the `onboard_storage_emulation` build feature gates
//! the file as a whole: without the feature, `onboard_off.rs` takes its
//! place with the same interface, and the drive only takes remote images.
//!
//! A selection is persisted as `usb_storage_local_file` and
//! `usb_storage_mode` in the config, so it survives a reboot: the USB
//! subsystem calls `gadget_applied` after every gadget (re)build and the
//! image is re-attached ([`reattach_persisted`]), inserted again if the
//! target had ejected it. Events on the target's side (reboot, sleep,
//! unplug) keep a target eject. While inserted, the file cannot be
//! renamed or deleted (`files::referenced`); while ejected it can, and
//! the selection follows it ([`file_moved`]).

use color_eyre::eyre::{self, eyre};
use leafkvm_common::proto::{self, virtual_media_state::Source, VirtualMediaMode};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use tracing::warn;

use super::{image_fields, lun_mode, STATE};
use crate::files::{self, fail, Error};
use crate::usb::LunMode;

// ---- Actions ----------------------------------------------------------------

pub async fn mount_storage(req: proto::MountStorageMediaRequest) -> eyre::Result<()> {
    let mode = req.mode();
    let image = backing_file(&req.path)?;
    let (image_path, size) = (image.kernel_path(), image.size);
    // Without CAP_DAC_OVERRIDE a file root does not own may not open (a
    // writable disk then silently turns read-only in the kernel).
    if let Ok(meta) = std::fs::metadata(&image_path) {
        if meta.uid() != 0 {
            warn!("{}: owned by uid {}, not root", req.path, meta.uid());
        }
    }

    let mut guard = super::try_session_lock()?;
    super::ensure_no_medium()?;
    {
        let usb = crate::usb::manager().await;
        usb.mount_image(&image_path, lun_mode(mode)).await?;
        super::attached(&usb);
    }
    drop(image);
    // The msd function reads the local file now; a lingering HTTP
    // session only holds an NBD device hostage.
    if let Some(session) = guard.take() {
        super::shutdown_session(session).await;
    }

    persist(Some(req.path.clone()), mode);
    match mode {
        VirtualMediaMode::DiskRw => remember_disk_mode(&req.path, true),
        VirtualMediaMode::DiskRo => remember_disk_mode(&req.path, false),
        VirtualMediaMode::Cdrom => {}
    }
    let (fs_type, volume_label) = image_fields(inspect(&req.path));
    STATE.send_replace(proto::VirtualMediaState {
        source: Some(Source::Path(req.path)),
        mode: mode as i32,
        fs_type,
        volume_label,
        size,
        inserted: true,
        ..Default::default()
    });
    Ok(())
}

/// A blank disk image: fully allocated up front, so that the store
/// running full cannot fail the target's writes later, and zero-filled but
/// for an MBR with one partition spanning the disk from 1 MiB on. Targets
/// then offer to format that partition instead of asking to initialize a
/// bare disk, and listings can tell the file is a disk image.
pub fn create_disk_image(path: &str, size: u64) -> Result<(), Error> {
    const MIN_SIZE: u64 = 2 << 20; // the 1 MiB alignment gap plus 1 MiB
    files::validate(path)?;
    if size < MIN_SIZE || size % 512 != 0 {
        return Err(fail(
            "invalid image size",
            format!("{size} bytes; it must be a multiple of 512 and at least 2 MiB"),
        ));
    }
    files::prepare_parent(path)?;
    files::check_free_space(size)?;
    let mut file = files::dir()
        .open_with(
            path,
            cap_std::fs::OpenOptions::new().write(true).create_new(true),
        )
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => fail("destination exists", path),
            _ => fail("cannot create file", format!("{path:?}: {e}")),
        })?
        .into_std();
    if let Err(e) = fill_disk_image(&mut file, size) {
        drop(file);
        let _ = files::dir().remove_file(path);
        return Err(e);
    }
    // A blank disk is made to be written: offer read-write first.
    if let Err(e) = set_rw_disk_flag(&file, true) {
        warn!("{path}: cannot mark the new disk read-write: {e}");
    }
    files::notify(vec![path.to_string()]);
    Ok(())
}

fn fill_disk_image(file: &mut std::fs::File, size: u64) -> Result<(), Error> {
    use mbrman::{MBRPartitionEntry, BOOT_INACTIVE, CHS, MBR};
    /// "HPFS/NTFS/exFAT": what Windows creates by default; the target's
    /// formatter rewrites it to match the filesystem it puts there.
    const PARTITION_TYPE: u8 = 0x07;

    let len = libc::off_t::try_from(size).map_err(|_| fail("invalid image size", size))?;
    // SAFETY: plain syscall on a descriptor we own.
    if unsafe { libc::fallocate(file.as_raw_fd(), 0, 0, len) } != 0 {
        let e = std::io::Error::last_os_error();
        return Err(fail("cannot allocate the image", e));
    }
    let table = |e: mbrman::Error| fail("cannot write the partition table", e);
    // Default alignment: 2048 sectors, the 1 MiB every modern
    // partitioner uses.
    let mut mbr = MBR::new_from(file, 512, rand::random()).map_err(table)?;
    let sectors = mbr.get_maximum_partition_size().map_err(table)?;
    let starting_lba = mbr
        .find_optimal_place(sectors)
        .ok_or_else(|| table(mbrman::Error::NoSpaceLeft))?;
    mbr[1] = MBRPartitionEntry {
        boot: BOOT_INACTIVE,
        first_chs: CHS::empty(),
        sys: PARTITION_TYPE,
        last_chs: CHS::empty(),
        starting_lba,
        sectors,
    };
    mbr.write_into(file).map_err(table)
}

// ---- The selection ----------------------------------------------------------

/// A store image opened for the drive; only files under `media/`
/// qualify (`files::open_media_image`).
pub(super) fn backing_file(path: &str) -> eyre::Result<files::MediaImage> {
    files::open_media_image(path).map_err(|e| eyre!("{}: {}", e.message, e.detail))
}

pub fn inserted_path() -> Option<String> {
    let state = STATE.borrow();
    match &state.source {
        Some(Source::Path(path)) if state.inserted => Some(path.clone()),
        _ => None,
    }
}

pub fn writable_path() -> Option<String> {
    inserted_path().filter(|_| super::writable_inserted())
}

fn persist(path: Option<String>, mode: VirtualMediaMode) {
    {
        let config = crate::config::read();
        if config.usb_storage_local_file == path && config.usb_storage_mode() == mode {
            return;
        }
    }
    crate::config::edit(|c| {
        c.usb_storage_local_file = path;
        c.set_usb_storage_mode(mode);
    });
}

/// Drops the persisted selection: the drive was emptied, or took a
/// remote image, so a reboot must not bring the store image back.
pub(super) fn forget() {
    persist(None, VirtualMediaMode::Cdrom);
}

/// The LUN mode a gadget rebuild starts with: the persisted selection's,
/// so that re-attaching it does not change the device type.
pub fn persisted_lun_mode() -> LunMode {
    let config = crate::config::read();
    if config
        .usb_storage_local_file
        .as_ref()
        .is_some_and(|p| !p.is_empty())
    {
        lun_mode(config.usb_storage_mode())
    } else {
        LunMode::Cdrom
    }
}

/// The file store renamed `from` to `to` (`None`: deleted it). Neither
/// touches an inserted image (`files::referenced` refuses that), but a
/// selected, ejected one moves along or is forgotten.
pub fn file_moved(from: &str, to: Option<&str>) {
    let selected = match &STATE.borrow().source {
        Some(Source::Path(path)) => Some(path.clone()),
        _ => None,
    };
    let Some(path) = selected else { return };
    let moved = if path == from {
        to.map(str::to_owned)
    } else if let Some(rest) = path.strip_prefix(from).filter(|r| r.starts_with('/')) {
        to.map(|to| format!("{to}{rest}"))
    } else {
        return;
    };
    let mode = STATE.borrow().mode();
    match moved {
        Some(path) => {
            persist(Some(path.clone()), mode);
            STATE.send_modify(|s| s.source = Some(Source::Path(path)));
        }
        None => {
            forget();
            STATE.send_replace(proto::VirtualMediaState::default());
        }
    }
}

/// The drive state after a gadget rebuild: the persisted selection
/// attached to the fresh gadget, inserted unless that fails.
pub(super) async fn reattach_persisted() -> proto::VirtualMediaState {
    let (persisted, mode) = {
        let config = crate::config::read();
        let path = config
            .usb_storage_local_file
            .clone()
            .filter(|p| !p.is_empty());
        (path, config.usb_storage_mode())
    };
    let Some(path) = persisted else {
        return proto::VirtualMediaState::default();
    };
    let image = match files::open_media_image(&path) {
        Ok(image) => image,
        Err(e) => {
            warn!(
                "cannot re-attach {path:?} as mass storage: {}: {}",
                e.message, e.detail
            );
            return proto::VirtualMediaState::default();
        }
    };
    let (fs_type, volume_label) = image_fields(inspect(&path));
    let selected = proto::VirtualMediaState {
        source: Some(Source::Path(path.clone())),
        mode: mode as i32,
        size: image.size,
        fs_type,
        volume_label,
        ..Default::default()
    };
    let usb = crate::usb::manager().await;
    if !usb.has_mass_storage() {
        // The config keeps the selection for when the function comes back.
        return proto::VirtualMediaState::default();
    }
    super::attached(&usb);
    match usb.attach_image(&image.kernel_path(), lun_mode(mode)) {
        Ok(_) => proto::VirtualMediaState {
            inserted: true,
            ..selected
        },
        Err(e) => {
            warn!("failed to re-attach {path:?} as mass storage: {e:#}");
            selected
        }
    }
}

/// Re-reads what an inserted DISK_RW store image holds; on a change,
/// updates the drive state and tells listers (its `ImageSummary` changed
/// too). Skips the tick whenever a media operation is in flight.
pub(super) async fn rescan() {
    let Ok(_guard) = super::HTTP_SESSION.try_lock() else { return };
    let path = {
        let state = STATE.borrow();
        let rw = state.inserted && state.mode() == VirtualMediaMode::DiskRw;
        match &state.source {
            Some(Source::Path(path)) if rw => path.clone(),
            _ => return,
        }
    };
    let read = path.clone();
    let Ok(info) = tokio::task::spawn_blocking(move || inspect(&read)).await else {
        return;
    };
    let (fs_type, volume_label) = image_fields(info);
    let changed = STATE.send_if_modified(|s| {
        if !matches!(&s.source, Some(Source::Path(p)) if p == &path)
            || (&s.fs_type, &s.volume_label) == (&fs_type, &volume_label)
        {
            return false;
        }
        s.fs_type = fs_type;
        s.volume_label = volume_label;
        true
    });
    if changed {
        // Changed behind the store's back: listers re-read its summary.
        files::notify(vec![path]);
    }
}

fn inspect(path: &str) -> Option<files::image::ImageInfo> {
    files::image::inspect(&files::dir().open(path).ok()?.into_std())
}

// ---- Disk mode memory -------------------------------------------------------

/// Present (empty) on a disk image last mounted read-write; see
/// `ImageSummary.last_mounted_rw`.
const RW_DISK_XATTR: &std::ffi::CStr = c"user.leafkvm.rw_disk";

pub fn last_mounted_rw(file: &impl AsRawFd) -> bool {
    // SAFETY: size query only (null buffer, zero length) on a live fd.
    unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            RW_DISK_XATTR.as_ptr(),
            std::ptr::null_mut(),
            0,
        ) >= 0
    }
}

fn set_rw_disk_flag(file: &impl AsRawFd, rw: bool) -> std::io::Result<()> {
    let fd = file.as_raw_fd();
    let name = RW_DISK_XATTR.as_ptr();
    // SAFETY: a NUL-terminated name and an empty value on a live fd.
    let rc = unsafe {
        if rw {
            libc::fsetxattr(fd, name, std::ptr::null(), 0, 0)
        } else {
            libc::fremovexattr(fd, name)
        }
    };
    match rc {
        0 => Ok(()),
        _ => match std::io::Error::last_os_error() {
            e if !rw && e.raw_os_error() == Some(libc::ENODATA) => Ok(()),
            e => Err(e),
        },
    }
}

/// Records how a disk image was last mounted (best-effort: a store
/// without xattr support just never remembers), and tells listers when
/// that changes what they show.
fn remember_disk_mode(path: &str, rw: bool) {
    let Ok(file) = files::dir().open(path) else { return };
    if last_mounted_rw(&file) == rw {
        return;
    }
    match set_rw_disk_flag(&file, rw) {
        Ok(()) => files::notify(vec![path.to_string()]),
        Err(e) => warn!("{path}: cannot record the disk mode: {e}"),
    }
}
