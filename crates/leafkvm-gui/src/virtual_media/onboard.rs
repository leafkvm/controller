// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Storage emulation from on-board storage: the media page's list of
//! file-store images to mount (or delete), and the store's usage. The
//! list shows names within [`MEDIA_DIR`]; requests take store paths.

use std::rc::Rc;
use std::sync::{LazyLock, Mutex};

use color_eyre::eyre::{self, eyre};
use leafkvm_common::proto::{self, request::Req, response::Resp};
use log::{error, warn};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::Source;
use crate::api;
use crate::main_ui::{update_usb_status, AppWindow, UsbMediaFile};
use crate::main_ui::{UsbMediaForm, UsbMediaStatus};
use leafkvm_common::utils::format_bytes;

/// The store directory holding virtual-media images (files.proto).
const MEDIA_DIR: &str = "media";

fn store_path(name: &str) -> String {
    format!("{MEDIA_DIR}/{name}")
}

pub(super) struct Onboard;

/// What the list is built from; each part arrives on its own.
#[derive(Default)]
struct Cache {
    files: proto::ListFilesResponse,
    space: proto::FileStoreSpace,
    /// Store path of the selected image, left out of the list.
    selected: String,
    /// The drive holds a medium (from any source).
    loaded: bool,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

impl Source for Onboard {
    fn init(&self, ui: &AppWindow) {
        let form = ui.global::<UsbMediaForm>();
        form.on_mount_media(|name| mount(store_path(&name)));
        form.on_delete_media(|name| delete(store_path(&name)));
    }

    fn refresh(&self) {
        list_files();
    }

    fn reset(&self) {
        *CACHE.lock().unwrap() = Cache::default();
    }

    fn medium_changed(&self, media: &proto::VirtualMediaState) {
        use proto::virtual_media_state::Source;
        let selected = match &media.source {
            Some(Source::Path(path)) => path.clone(),
            _ => String::new(),
        };
        let mut cache = CACHE.lock().unwrap();
        cache.selected = selected;
        cache.loaded = media.source.is_some();
        drop(cache);
        rebuild();
    }

    fn space_changed(&self, space: proto::FileStoreSpace) {
        CACHE.lock().unwrap().space = space;
        rebuild();
    }

    fn files_changed(&self) {
        list_files();
    }
}

/// Inserts the image; one already in the drive is ejected first (the
/// server refuses a mount while a medium is inserted), so picking
/// another image replaces it.
fn mount(path: String) {
    let loaded = CACHE.lock().unwrap().loaded;
    tokio::spawn(async move {
        if loaded && super::eject().await.is_err() {
            return;
        }
        let req = Req::MountStorageMedia(proto::MountStorageMediaRequest {
            path,
            mode: Default::default(),
        });
        if let Err(e) = api::request(req).await {
            error!("mount_storage_media: {e}");
        }
    });
}

fn delete(path: String) {
    api::act(
        "delete_storage_file",
        Req::DeleteFile(proto::DeleteFileRequest {
            path,
            recursive: false,
            partial_upload: false,
        }),
    );
}

fn list_files() {
    tokio::spawn(async {
        match list(MEDIA_DIR.into()).await {
            Ok(files) => {
                slint::invoke_from_event_loop(move || {
                    CACHE.lock().unwrap().files = files;
                    rebuild();
                })
                .unwrap();
            }
            Err(e) => warn!("list_files: {e}"),
        }
    });
}

async fn list(path: String) -> eyre::Result<proto::ListFilesResponse> {
    match api::request(Req::ListFiles(proto::ListFilesRequest { path })).await? {
        Some(Resp::ListFiles(files)) => Ok(files),
        Some(_) => Err(eyre!("unexpected list_files response")),
        None => Err(eyre!("list_files returned no response")),
    }
}

/// Rebuilds the list and the usage bar from the cache, whichever part
/// arrived last.
fn rebuild() {
    let (media_files, media_status) = {
        let cache = CACHE.lock().unwrap();
        let files: Vec<UsbMediaFile> = cache
            .files
            .entries
            .iter()
            .filter(|x| x.kind == proto::FileKind::Regular as i32)
            .filter(|x| store_path(&x.name) != cache.selected)
            .map(|f| UsbMediaFile {
                name: SharedString::from(&f.name),
                size: format_bytes(f.size).into(),
                create_time: SharedString::from(format_unix_ms(f.modified_at_unix_ms)),
            })
            .collect();
        let space = cache.space;
        let bytes_total = space.bytes_free + space.bytes_used;
        let status = UsbMediaStatus {
            disk_usage: space.bytes_used as f32 / bytes_total.max(1) as f32,
            disk_used: format_bytes(space.bytes_used).into(),
            disk_total: format_bytes(bytes_total).into(),
        };
        (files, status)
    };
    update_usb_status(move |state| {
        state.media_files = ModelRc::from(Rc::new(VecModel::from(media_files)));
        state.media_status = media_status;
    });
}

/// "YYYY-MM-DD HH:MM" (UTC) from unix milliseconds, for the file list.
/// Civil-from-days per Howard Hinnant's algorithm — not worth a chrono
/// dependency.
pub fn format_unix_ms(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        tod / 3600,
        tod % 3600 / 60
    )
}
