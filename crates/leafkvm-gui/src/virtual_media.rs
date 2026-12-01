// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The media page: the virtual drive, fed by whichever image sources the
//! firmware was built with. The drive itself — what is in it, ejecting
//! it — is common to every source; each source module adds where images
//! come from, and the page is reachable only when at least one is built.
//!
//! Sources: [`onboard`], images in the device's own file store (the
//! `onboard_storage_emulation` feature). Another one (e.g. mounting a
//! URL) is a module implementing [`Source`], listed in [`SOURCES`].

use leafkvm_common::proto;
use slint::{ComponentHandle, SharedString};

use crate::api;
use crate::main_ui::{update_usb_status, AppWindow, UsbMediaFile};
use crate::main_ui::{UsbMediaForm, UsbStatus};
use leafkvm_common::utils::format_bytes;
use log::error;

#[cfg(feature = "onboard_storage_emulation")]
mod onboard;

/// Where images come from: one part of the media page. Everything runs
/// on the Slint event loop, as the property reducer does.
trait Source: Sync {
    /// Wires the page's callbacks; once, at startup.
    fn init(&self, ui: &AppWindow);
    /// Re-reads what it offers: the page opened, or the server connected.
    fn refresh(&self) {}
    /// The server connection dropped: forget everything it said.
    fn reset(&self) {}
    /// The drive changed (`virtual_media_state`).
    fn medium_changed(&self, _media: &proto::VirtualMediaState) {}
    /// The file store's usage changed (`file_store_space`).
    fn space_changed(&self, _space: proto::FileStoreSpace) {}
    /// Entries in the file store changed (`Event.files_changed`).
    fn files_changed(&self) {}
}

static SOURCES: &[&dyn Source] = &[
    #[cfg(feature = "onboard_storage_emulation")]
    &onboard::Onboard,
];

pub fn init(ui: &AppWindow) {
    ui.global::<UsbStatus>().on_refresh_media(|| {
        refresh();
    });
    ui.global::<UsbMediaForm>().on_unmount_media(|| {
        tokio::spawn(eject());
    });
    for source in SOURCES {
        source.init(ui);
    }
}

/// Empties the drive. That can take a few seconds, so the page shows
/// the eject under way until the reply; Err when it failed (logged).
pub async fn eject() -> Result<(), ()> {
    update_usb_status(|state| state.ejecting = true);
    let result = api::request(proto::request::Req::EjectMedia(Default::default())).await;
    let ok = result.is_ok();
    if let Err(e) = result {
        error!("eject_media: {e}");
    }
    update_usb_status(move |state| {
        state.ejecting = false;
        // Ahead of the virtual_media_state push, so the image does not
        // come back for a moment.
        if ok {
            state.mount_file = UsbMediaFile::default();
        }
    });
    if ok {
        Ok(())
    } else {
        Err(())
    }
}

pub fn refresh() {
    for source in SOURCES {
        source.refresh();
    }
}

pub fn reset() {
    for source in SOURCES {
        source.reset();
    }
}

fn media_display_name(name: &str) -> &str {
    match name.rsplit('/').next() {
        Some(last) if !last.is_empty() => last,
        _ => name,
    }
}

pub fn medium_changed(media: proto::VirtualMediaState) {
    use proto::virtual_media_state::Source;
    let name = match &media.source {
        Some(Source::Path(p)) => Some(p.as_str()),
        Some(Source::Url(u)) => Some(u.as_str()),
        None => None,
    };
    let mount_file = match name {
        Some(name) => UsbMediaFile {
            name: SharedString::from(media_display_name(name)),
            size: format_bytes(media.size).into(),
            create_time: SharedString::new(),
        },
        None => UsbMediaFile::default(),
    };
    update_usb_status(move |state| {
        // The page (the USB tile's `storage-emulation-enabled`) needs a
        // source to mount from. Set here because every (re)connect
        // resets the state and then pushes `virtual_media_state`.
        state.storage_emulation_enabled = !SOURCES.is_empty();
        state.mount_file = mount_file;
    });
    for source in SOURCES {
        source.medium_changed(&media);
    }
}

pub fn space_changed(space: proto::FileStoreSpace) {
    for source in SOURCES {
        source.space_changed(space);
    }
}

pub fn files_changed() {
    for source in SOURCES {
        source.files_changed();
    }
}
