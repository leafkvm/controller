// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Built without `onboard_storage_emulation`: the interface of
//! `onboard.rs`, with nothing behind it. The drive only takes remote
//! images, so no file-store image is ever selected, inserted or
//! persisted.

use color_eyre::eyre::{self, eyre};
use leafkvm_common::proto;
use std::os::fd::AsRawFd;

use crate::files::{fail, Error};
use crate::usb::LunMode;

const UNAVAILABLE: &str = "this firmware was built without on-board storage emulation";

pub async fn mount_storage(_req: proto::MountStorageMediaRequest) -> eyre::Result<()> {
    Err(eyre!(UNAVAILABLE))
}

pub fn create_disk_image(_path: &str, _size: u64) -> Result<(), Error> {
    Err(fail("not supported", UNAVAILABLE))
}

pub(super) fn backing_file(_path: &str) -> eyre::Result<crate::files::MediaImage> {
    Err(eyre!(UNAVAILABLE))
}

pub fn inserted_path() -> Option<String> {
    None
}

pub fn writable_path() -> Option<String> {
    None
}

pub(super) fn forget() {}

pub fn persisted_lun_mode() -> LunMode {
    LunMode::Cdrom
}

pub fn file_moved(_from: &str, _to: Option<&str>) {}

pub(super) async fn reattach_persisted() -> proto::VirtualMediaState {
    proto::VirtualMediaState::default()
}

pub(super) async fn rescan() {}

pub fn last_mounted_rw(_file: &impl AsRawFd) -> bool {
    false
}
