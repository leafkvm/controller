// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The tarball installer behind `vpn_install_state`: download (resumable)
//! -> extract -> swap the binaries in while the service is stopped.
//!
//! Generic on purpose — [`InstallConfig`] names the URL, the binaries to
//! look for and the unit to bounce — but only Tailscale uses it today, so
//! there is one global install slot: a second [`start`] while one is
//! running is refused rather than queued.
//!
//! Progress is the `vpn_install_state` property. Producers write the
//! watch channel here; [`super::run`] mirrors it onto the bus, so an
//! install started by one client is visible to all of them.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use color_eyre::eyre::{self, bail, WrapErr as _};
use leafkvm_common::proto::{self, VpnInstallPhase};
use reqwest::header::{CONTENT_DISPOSITION, CONTENT_LENGTH};
use tokio::sync::{watch, Mutex};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::utils::download::{self, FileSink, Sink as _};

pub struct InstallConfig {
    /// Used in log lines only.
    pub display_name: &'static str,
    pub download_url: String,
    /// Reported in the property so the UI can name what is landing;
    /// None when the client supplied its own URL.
    pub version: Option<String>,
    pub install_dir: PathBuf,
    /// Scratch space for the (resumable) tarball and the extraction tree.
    pub work_dir: PathBuf,
    /// Every one of these must turn up somewhere in the archive, or the
    /// install fails before anything is swapped.
    pub expected_files: &'static [&'static str],
    /// Stopped before the swap, restarted after.
    pub service: Option<&'static str>,
    /// Disable-marker file removed unconditionally before restarting `service`.
    pub clear_marker: Option<&'static str>,
}

/// Current wire state. Default = phase IDLE, not running, which is what a
/// device that has never installed anything reports.
pub static STATE: LazyLock<watch::Sender<proto::VpnInstallState>> =
    LazyLock::new(|| watch::channel(proto::VpnInstallState::default()).0);

struct Running {
    task: JoinHandle<()>,
    cancel: CancellationToken,
}

/// The single install slot. Also serializes start against cancel.
static RUNNING: Mutex<Option<Running>> = Mutex::const_new(None);

/// Start an install. Errors if one is already running; on success the
/// caller gets the ack immediately and follows progress on the property.
pub async fn start(config: InstallConfig) -> eyre::Result<()> {
    let mut slot = RUNNING.lock().await;
    if slot.as_ref().is_some_and(|r| !r.task.is_finished()) {
        bail!("an installation is already running");
    }

    STATE.send_replace(proto::VpnInstallState {
        phase: VpnInstallPhase::Downloading as i32,
        version: config.version.clone(),
        ..Default::default()
    });

    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            let name = config.display_name;
            info!("{name}: installation started");
            let result = install(config, &cancel).await;
            match &result {
                Ok(()) => info!("{name}: installation completed"),
                Err(e) => {
                    warn!("{name}: installation failed: {e:#}");
                    STATE.send_modify(|s| {
                        s.phase = VpnInstallPhase::Failed as i32;
                        s.error = Some(format!("{e:#}"));
                    });
                }
            }
        }
    });

    *slot = Some(Running { task, cancel });
    Ok(())
}

/// Cancel a running install and wait for it to unwind (no-op if idle).
pub async fn cancel() -> eyre::Result<()> {
    let mut slot = RUNNING.lock().await;
    // The task never takes this lock, so awaiting it while holding it is
    // safe.
    if let Some(running) = slot.take() {
        info!("cancelling installation");
        running.cancel.cancel();
        let _ = running.task.await;
    }
    Ok(())
}

// ---- Phases ----------------------------------------------------------------

fn set_phase(phase: VpnInstallPhase) {
    STATE.send_if_modified(|s| {
        if s.phase == phase as i32 {
            return false;
        }
        s.phase = phase as i32;
        true
    });
}

fn set_download_progress(progress: &proto::TransferProgress) {
    STATE.send_if_modified(|s| {
        let phase = VpnInstallPhase::Downloading as i32;
        if s.phase == phase && s.download.as_ref() == Some(progress) {
            return false;
        }
        s.phase = phase;
        s.download = Some(progress.clone());
        true
    });
}

async fn install(config: InstallConfig, cancel: &CancellationToken) -> eyre::Result<()> {
    let name = config.display_name;

    tokio::fs::create_dir_all(&config.work_dir)
        .await
        .wrap_err("failed to create the work directory")?;

    info!("{name}: downloading {}", config.download_url);
    let archive = download(&config.download_url, &config.work_dir, cancel).await?;

    set_phase(VpnInstallPhase::Extracting);
    if cancel.is_cancelled() {
        bail!("cancelled");
    }

    // Extracting into the work dir keeps the final move a rename inside
    // one filesystem.
    let temp =
        tempfile::tempdir_in(&config.work_dir).wrap_err("failed to create a temp directory")?;
    extract(&archive, temp.path(), cancel).await?;

    let found = find_expected(temp.path(), config.expected_files).await?;

    // ---- Past here the install is no longer interruptible --------------
    set_phase(VpnInstallPhase::Installing);

    if let Err(e) = tokio::fs::remove_file(&archive).await {
        warn!("{name}: failed to remove the downloaded archive: {e}");
    }

    if let Some(service) = config.service {
        info!("{name}: stopping {service}");
        if let Err(e) = crate::sys::dbus::stop_service(service).await {
            // Also the "never installed yet" path: no unit to stop.
            warn!("{name}: failed to stop {service} (may not be running): {e:#}");
        }
    }

    tokio::fs::create_dir_all(&config.install_dir)
        .await
        .wrap_err("failed to create the install directory")?;

    use std::os::unix::fs::PermissionsExt as _;
    for (basename, source) in &found {
        let target = config.install_dir.join(basename);
        // rename() over a running binary fails with ETXTBSY on some
        // kernels; unlinking first leaves the old inode to the process
        // still holding it.
        let _ = tokio::fs::remove_file(&target).await;
        tokio::fs::rename(source, &target)
            .await
            .wrap_err_with(|| format!("failed to install {basename} to {}", target.display()))?;
        tokio::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
            .await
            .wrap_err_with(|| format!("failed to set permissions on {basename}"))?;
    }

    drop(temp);

    // Clear before restarting so the unit's condition does not keep it stopped (best-effort).
    if let Some(marker) = config.clear_marker {
        match tokio::fs::remove_file(marker).await {
            Ok(()) => info!("{name}: cleared {marker}"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => warn!("{name}: failed to remove {marker}: {e}"),
        }
    }

    if let Some(service) = config.service {
        info!("{name}: restarting {service}");
        if let Err(e) = crate::sys::dbus::restart_service(service).await {
            warn!("{name}: failed to restart {service}: {e:#}");
        }
    }

    set_phase(VpnInstallPhase::Completed);
    Ok(())
}

// ---- Download --------------------------------------------------------------

/// Fetch `url` into `work_dir`, resuming a partial file from a previous
/// attempt. A cancelled or failed
/// download keeps its partial file on purpose — the next attempt
/// continues from there.
async fn download(url: &str, work_dir: &Path, cancel: &CancellationToken) -> eyre::Result<PathBuf> {
    let url = reqwest::Url::parse(url).wrap_err("invalid download URL")?;
    let client = download::client()?;
    let head = client
        .head(url.clone())
        .send()
        .await
        .wrap_err("failed to query the download URL")?;
    let size = head
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&size| size > 0 && head.status().is_success());

    let path = work_dir.join(format!(
        "dl_{}",
        sanitize_filename::sanitize(filename_of(&head, url.as_str()))
    ));
    let (mut sink, mut have, mut validator) = FileSink::resume(&path)
        .await
        .wrap_err("failed to open the download file")?;
    match size {
        // Already complete from an earlier attempt (only knowable when
        // the server told us the size).
        Some(size) if have == size => {
            info!("already downloaded, skipping");
            set_download_progress(&proto::TransferProgress {
                received: size,
                total: Some(size),
                ..Default::default()
            });
            return Ok(path);
        }
        Some(size) if have > size => {
            sink.restart()
                .await
                .wrap_err("failed to reset the download file")?;
            have = 0;
            validator = None;
        }
        _ => {}
    }

    let fetch = download::Fetch {
        client: &client,
        url: &url,
        cookie: None,
        received: have,
        validator,
        size,
    };
    download::run(fetch, &mut sink, cancel, set_download_progress).await?;
    Ok(path)
}

fn filename_of(response: &reqwest::Response, url: &str) -> String {
    if let Some(value) = response
        .headers()
        .get(CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(rest) = value.split_once("filename=").map(|(_, rest)| rest) {
            let name = match rest.strip_prefix('"') {
                Some(quoted) => quoted.split('"').next().unwrap_or(""),
                None => rest.split(';').next().unwrap_or("").trim(),
            };
            if !name.is_empty() {
                return name.to_string();
            }
        }
    }
    url.rsplit('/')
        .next()
        .unwrap_or("")
        .split('?')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("download.tgz")
        .to_string()
}

// ---- Extraction ------------------------------------------------------------

/// `tar -xzf`, spawned without a shell so the archive's (server-chosen)
/// filename is never interpreted.
async fn extract(archive: &Path, dest: &Path, cancel: &CancellationToken) -> eyre::Result<()> {
    let mut child = tokio::process::Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(dest)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .wrap_err("failed to spawn the extraction")?;

    let status = tokio::select! {
        status = child.wait() => status.wrap_err("failed to wait for the extraction")?,
        _ = cancel.cancelled() => {
            // start_kill leaves the reaping to the dropped child handle.
            let _ = child.start_kill();
            bail!("cancelled");
        }
    };
    if !status.success() {
        bail!("extraction failed with exit code {:?}", status.code());
    }
    Ok(())
}

/// Locate every expected basename anywhere under `root` (tarballs put the
/// binaries in a versioned directory). Errors unless all are found.
async fn find_expected(
    root: &Path,
    expected: &'static [&'static str],
) -> eyre::Result<Vec<(&'static str, PathBuf)>> {
    let mut found: Vec<(&'static str, PathBuf)> = Vec::new();
    let mut pending = vec![root.to_path_buf()];

    while let Some(dir) = pending.pop() {
        let mut entries = tokio::fs::read_dir(&dir)
            .await
            .wrap_err_with(|| format!("failed to read {}", dir.display()))?;
        while let Some(entry) = entries.next_entry().await? {
            // Symlinks are not followed: a tarball must not be able to
            // point the installer at a file outside its own tree.
            let file_type = entry.file_type().await?;
            if file_type.is_dir() {
                pending.push(entry.path());
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let name = entry.file_name();
            let want = expected.iter().copied().find(|want| {
                std::ffi::OsStr::new(want) == name && !found.iter().any(|(f, _)| f == want)
            });
            if let Some(want) = want {
                found.push((want, entry.path()));
            }
        }
    }

    if let Some(missing) = expected
        .iter()
        .find(|w| !found.iter().any(|(f, _)| f == *w))
    {
        bail!("the archive does not contain {missing}");
    }
    Ok(found)
}
