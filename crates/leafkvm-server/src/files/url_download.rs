// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Downloads run by the device itself (start_url_download, files.proto):
//! an upload session fed by `utils::download`, so the partial, its
//! preallocation, finalizing and files_changed are the upload's. One at a
//! time, and never alongside a client upload.
//!
//! The source URL is kept on the partial as an xattr, so the listing can
//! offer to resume it after a failure or a reboot; the engine keeps the
//! validator next to it, so a resume never appends to a file that changed
//! on the server.

use std::ffi::CStr;
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use color_eyre::eyre::{self, eyre, WrapErr as _};
use leafkvm_common::proto::{self, property::Prop};
use reqwest::header::HeaderValue;
use reqwest::Url;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::upload::{self, Opened, Session};
use super::{dir, fail, store, Error};
use crate::properties::PropertySource;
use crate::utils::download::{self, FileSink, Sink};

const RESOLVE_TIMEOUT: Duration = Duration::from_secs(30);

const URL_XATTR: &CStr = c"user.leafkvm.download_url";

static STATE: Mutex<proto::UrlDownloadState> =
    Mutex::new(proto::UrlDownloadState { download: None });

/// The running download's destination: what uploads, renames and
/// deletes check.
static ACTIVE: Mutex<Option<String>> = Mutex::new(None);

struct Running {
    task: JoinHandle<()>,
    cancel: CancellationToken,
}

/// The download task. Also serializes start against cancel.
static RUNNING: tokio::sync::Mutex<Option<Running>> = tokio::sync::Mutex::const_new(None);

pub fn active_path() -> Option<String> {
    ACTIVE.lock().unwrap().clone()
}

pub(super) fn busy(path: &str) -> Option<String> {
    active_path()
        .filter(|p| p == path || p.strip_prefix(path).is_some_and(|r| r.starts_with('/')))
        .map(|p| format!("{p} is downloading; cancel the download first"))
}

fn publish(update: impl FnOnce(&mut proto::UrlDownloadState)) {
    let state = {
        let mut state = STATE.lock().unwrap();
        update(&mut state);
        state.clone()
    };
    store().bus.property(Prop::UrlDownloadState(state));
}

fn update_download(update: impl FnOnce(&mut proto::UrlDownload)) {
    publish(|state| {
        if let Some(download) = &mut state.download {
            update(download);
        }
    });
}

pub(super) struct StateSource;

impl PropertySource for StateSource {
    fn number(&self) -> u32 {
        Prop::UrlDownloadState(Default::default()).number()
    }
    fn current(&self) -> Option<Prop> {
        Some(Prop::UrlDownloadState(STATE.lock().unwrap().clone()))
    }
}

/// Start a download. The ack comes once the URL answered with a size and
/// the space is reserved; the rest is reported on url_download_state.
pub async fn start(req: proto::StartUrlDownloadRequest) -> Result<(), Error> {
    let url = Url::parse(&req.url).map_err(|e| fail("invalid URL", e))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(fail("invalid URL", "only http and https are supported"));
    }
    super::validate(&req.path)?;

    let mut slot = RUNNING.lock().await;
    if let Some(path) = active_path() {
        return Err(fail(
            "a download is in progress",
            format!("{path} is downloading; wait for it or cancel it"),
        ));
    }
    if upload::writing() {
        return Err(fail("an upload is in progress", "wait for it to finish"));
    }

    let client = download::client().map_err(|e| fail("cannot download", format!("{e:#}")))?;
    let (size, cookie) =
        match tokio::time::timeout(RESOLVE_TIMEOUT, crate::storage::resolve_http(&client, &url))
            .await
        {
            // A share page's session cookie (see `resolve_http`).
            Ok(Ok((size, target))) => (size, target.cookie_for(&url)),
            Ok(Err(e)) => return Err(fail("cannot download", format!("{e:#}"))),
            Err(_) => return Err(fail("cannot download", "the server did not answer")),
        };
    if size == 0 {
        return Err(fail("cannot download", "the remote file is empty"));
    }

    // Resume only a partial of this very download: one from another URL,
    // or a client upload, merely shares the name and size.
    let partial = upload::partial_path(&req.path, size);
    if let Ok(file) = dir().open(&partial) {
        if download::get_xattr(&file, URL_XATTR).as_deref() != Some(url.as_str()) {
            drop(file);
            let _ = dir().remove_file(&partial);
        }
    }

    *ACTIVE.lock().unwrap() = Some(req.path.clone());
    let (session, offset) = match upload::open(&req.path, size, req.overwrite) {
        Ok(Opened::Session(session, offset)) => (session, offset),
        Ok(Opened::Complete) => {
            *ACTIVE.lock().unwrap() = None;
            publish(|state| state.download = None);
            return Ok(());
        }
        Err(e) => {
            *ACTIVE.lock().unwrap() = None;
            return Err(e);
        }
    };
    if let Ok(file) = dir().open(&session.partial) {
        if let Err(e) = download::set_xattr(&file, URL_XATTR, url.as_str()) {
            warn!("{}: cannot record the download URL: {e}", session.partial);
        }
    }

    info!(
        "downloading {url} to {} ({size} bytes, from {offset})",
        req.path
    );
    publish(|state| {
        state.download = Some(proto::UrlDownload {
            url: req.url,
            path: req.path.clone(),
            progress: Some(proto::TransferProgress {
                received: offset,
                total: Some(size),
                ..Default::default()
            }),
            error: None,
        })
    });

    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            let result = run(&client, &url, cookie, size, &session, &cancel).await;
            upload::invalidate(&session.rel_path);
            *ACTIVE.lock().unwrap() = None;
            match result {
                Ok(()) => {
                    info!("downloaded {}", session.rel_path);
                    publish(|state| state.download = None);
                }
                Err(_) if cancel.is_cancelled() => {}
                Err(e) => {
                    warn!("download of {url} failed: {e:#}");
                    update_download(|d| {
                        d.error = Some(format!("{e:#}"));
                        if let Some(p) = &mut d.progress {
                            p.bytes_per_second = 0;
                            p.retrying = None;
                        }
                    });
                    // The partial's size changed; listers re-read it.
                    super::notify(vec![session.rel_path.clone()]);
                }
            }
        }
    });
    *slot = Some(Running { task, cancel });
    Ok(())
}

/// Stop the download (waiting for it to let go of the file), or dismiss
/// a failed one; deletes the partial unless `keep_partial`.
pub async fn cancel(keep_partial: bool) -> Result<(), Error> {
    let mut slot = RUNNING.lock().await;
    if let Some(running) = slot.take() {
        running.cancel.cancel();
        let _ = running.task.await;
    }
    let download = STATE.lock().unwrap().download.take();
    publish(|_| {});
    match download {
        Some(d) if !keep_partial => {
            info!("download of {} cancelled", d.path);
            match super::delete(&d.path, false, true) {
                Err(e) if e.message != "no partial upload at path" => Err(e),
                _ => Ok(()),
            }
        }
        Some(d) => {
            // What the task wrote last is on disk now; show it.
            super::notify(vec![d.path]);
            Ok(())
        }
        None => Ok(()),
    }
}

async fn run(
    client: &reqwest::Client,
    url: &Url,
    cookie: Option<HeaderValue>,
    size: u64,
    session: &Arc<Session>,
    cancel: &CancellationToken,
) -> eyre::Result<()> {
    let Ok(_writer) = session.writer.try_lock() else {
        return Err(eyre!("another writer holds this upload"));
    };
    let file = upload::open_append(session).wrap_err("cannot open the partial")?;
    let validator = download::get_xattr(&file, download::VALIDATOR_XATTR);
    let received = upload::committed(session).map_err(|e| eyre!("{}: {}", e.message, e.detail))?;
    let mut sink = PartialSink {
        file: FileSink::new(tokio::fs::File::from_std(file)),
        partial: &session.partial,
        size,
    };
    let fetch = download::Fetch {
        client,
        url,
        cookie,
        received,
        validator,
        size: Some(size),
    };
    download::run(fetch, &mut sink, cancel, |progress| {
        update_download(|d| d.progress = Some(progress.clone()))
    })
    .await?;
    // The fsync of a whole image: off the async workers.
    let finished = session.clone();
    tokio::task::spawn_blocking(move || upload::finalize(&finished))
        .await?
        .map_err(|e| eyre!("{}: {}", e.message, e.detail))
}

/// A partial: a file sink that, starting over, reserves the space again
/// (the truncate gave it back).
struct PartialSink<'a> {
    file: FileSink,
    partial: &'a str,
    size: u64,
}

impl Sink for PartialSink<'_> {
    async fn write(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        self.file.write(chunk).await
    }

    async fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush().await
    }

    async fn restart(&mut self) -> std::io::Result<()> {
        self.file.restart().await?;
        upload::preallocate(self.partial, self.size)
            .map_err(|e| std::io::Error::other(format!("{}: {}", e.message, e.detail)))
    }

    fn set_validator(&mut self, validator: Option<&str>) {
        self.file.set_validator(validator);
    }
}

// ---- Source xattrs ----------------------------------------------------------

/// The URL a partial is being downloaded from (`FileEntry.download_url`).
pub(super) fn source_url(file: &impl AsRawFd) -> Option<String> {
    download::get_xattr(file, URL_XATTR)
}

pub(super) fn forget_source(file: &impl AsRawFd) {
    download::remove_xattr(file, URL_XATTR);
    download::remove_xattr(file, download::VALIDATOR_XATTR);
}
