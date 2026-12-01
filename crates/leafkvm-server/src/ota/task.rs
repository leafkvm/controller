// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The update task behind `ota_state`: resolve the source, download with
//! progress and BLAKE3 verification, hand the image to ota-util, and the
//! ota-util slot queries. Producers write [`super::STATE`]; `super::run`
//! mirrors it onto the bus.

use std::path::{Path, PathBuf};
use std::time::Duration;

use color_eyre::eyre::{self, bail, eyre, WrapErr as _};
use leafkvm_common::proto;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio_util::sync::CancellationToken;
use tracing::info;

use super::STATE;
use crate::utils::download::{self, FileSink};

const OTA_UTIL: &str = "/usr/bin/ota-util";
/// Where a downloaded image lands. Kept on failure — /userdata has the
/// room, and the next attempt simply overwrites it.
const DOWNLOAD_PATH: &str = "/userdata/ota.bin";

#[derive(Debug)]
pub enum Source {
    /// An image already on the device, written as-is. Resolved from a
    /// file-store path at parse time.
    File(PathBuf),
    /// Prod-server update id; resolved into a URL + hash via the
    /// device-key challenge.
    UpdateId(String),
}

impl Source {
    /// Wire -> task source. Clients never name a download URL: an update
    /// is either a prod-server id or a file inside the device file store
    /// — the manual path shares the files API's grammar and containment,
    /// so nothing outside the store is reachable.
    pub fn parse(source: Option<proto::start_ota_request::Source>) -> eyre::Result<Self> {
        use proto::start_ota_request::Source as Wire;
        match source {
            None => {
                bail!("missing OTA source");
            }
            Some(Wire::UpdateId(id)) => Ok(Source::UpdateId(id)),
            Some(Wire::Path(path)) => {
                let (resolved, _size) = crate::files::resolve_for_kernel(&path)
                    .map_err(|e| eyre!("{}: {}", e.message, e.detail))?;
                Ok(Source::File(resolved))
            }
        }
    }
}

/// The whole update: source to flipped slot. Progress goes out on the
/// property; the error return lands in `ota_state.error` (see
/// [`super::start`]).
pub async fn update(
    source: Source,
    no_switch_ab: bool,
    cancel: &CancellationToken,
) -> eyre::Result<()> {
    let path = match source {
        Source::File(path) => path,
        Source::UpdateId(id) => {
            // running = true with neither download nor write set is the
            // "resolving the URL" phase the UI shows as plain busy.
            info!("resolving the download URL for update {id}");
            let resolved = cancel
                .run_until_cancelled(crate::prod::firmware_download_url(id))
                .await
                .ok_or_else(|| eyre!("cancelled"))?
                .wrap_err("failed to get the firmware download URL")?;
            download(&resolved.url, resolved.hash.as_deref(), cancel).await?
        }
    };
    write_image(&path, no_switch_ab, cancel).await
}

// ---- Download ----------------------------------------------------------------

/// Fetch the prod-server-granted URL. The URL stays out of the progress
/// property on purpose: it embeds the challenge grant, and clients have
/// no business with it.
async fn download(
    url: &str,
    expected_hash: Option<&str>,
    cancel: &CancellationToken,
) -> eyre::Result<PathBuf> {
    STATE.send_modify(|s| s.download = Some(proto::OtaDownloadProgress::default()));

    let url = reqwest::Url::parse(url).wrap_err("invalid download URL")?;
    let client = download::client()?;
    let path = PathBuf::from(DOWNLOAD_PATH);
    let mut sink = FileSink::create(&path)
        .await
        .wrap_err("failed to create the image file")?;
    let fetch = download::Fetch {
        client: &client,
        url: &url,
        cookie: None,
        received: 0,
        validator: None,
        size: None,
    };
    download::run(fetch, &mut sink, cancel, |progress| {
        STATE.send_modify(|s| {
            if let Some(d) = &mut s.download {
                d.progress = Some(progress.clone());
            }
        })
    })
    .await?;
    drop(sink);

    // Nothing is written to flash unless the whole image checks out.
    if let Some(expected) = expected_hash {
        let expected = hex::decode(expected).wrap_err("expected hash is not hex")?;
        let hash = tokio::task::spawn_blocking(|| {
            let mut hasher = blake3::Hasher::new();
            std::io::copy(&mut std::fs::File::open(DOWNLOAD_PATH)?, &mut hasher)?;
            Ok::<_, std::io::Error>(hasher.finalize())
        })
        .await?
        .wrap_err("failed to read the downloaded image")?;
        if hash.as_bytes() != expected.as_slice() {
            bail!("downloaded image does not match the expected hash");
        }
    }

    STATE.send_modify(|s| {
        if let Some(d) = &mut s.download {
            d.done = true;
        }
    });
    Ok(path)
}

// ---- ota-util ------------------------------------------------------------------

async fn write_image(
    path: &Path,
    no_switch_ab: bool,
    cancel: &CancellationToken,
) -> eyre::Result<()> {
    STATE.send_modify(|s| s.write = Some(proto::OtaWriteProgress::default()));

    let mut child = tokio::process::Command::new(OTA_UTIL)
        .arg("write")
        .arg(path)
        .env("NO_SWITCH_AB", if no_switch_ab { "1" } else { "0" })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .wrap_err("failed to spawn ota-util")?;

    let readers = [
        tokio::spawn(pump_lines(child.stdout.take().expect("stdout piped"))),
        tokio::spawn(pump_lines(child.stderr.take().expect("stderr piped"))),
    ];

    let status = tokio::select! {
        status = child.wait() => status.wrap_err("failed to wait for ota-util")?,
        _ = cancel.cancelled() => {
            terminate(&mut child).await;
            for reader in readers {
                let _ = reader.await;
            }
            finish_write(false);
            bail!("cancelled");
        }
    };
    for reader in readers {
        let _ = reader.await;
    }

    finish_write(status.success());
    if !status.success() {
        bail!("ota-util failed with exit code {:?}", status.code());
    }
    Ok(())
}

async fn pump_lines<R: tokio::io::AsyncRead + Unpin>(reader: R) {
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        // "!"-prefixed lines are machine-readable attributes (see
        // update_applied), not progress output.
        if line.is_empty() || line.starts_with('!') {
            continue;
        }
        STATE.send_modify(|s| {
            if let Some(w) = &mut s.write {
                w.messages.push_str(&line);
                w.messages.push('\n');
            }
        });
    }
}

fn finish_write(successful: bool) {
    STATE.send_modify(|s| {
        if let Some(w) = &mut s.write {
            w.done = true;
            w.successful = successful;
        }
    });
}

/// SIGTERM, a grace period, then SIGKILL — ota-util traps SIGTERM to
/// leave the slot attributes consistent.
async fn terminate(child: &mut tokio::process::Child) {
    let Some(pid) = child.id() else {
        return; // already exited and reaped
    };
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    if matches!(child.try_wait(), Ok(None)) {
        let _ = child.start_kill();
    }
    let _ = child.wait().await;
}

/// ota-util with no arguments prints the slot attributes. The current
/// rootfs having lost LegacyBIOSBootable means an update was applied and
/// the A/B flip is pending a reboot.
pub async fn update_applied() -> eyre::Result<bool> {
    let output = tokio::process::Command::new(OTA_UTIL)
        .output()
        .await
        .wrap_err("failed to run ota-util")?;
    if !output.status.success() {
        bail!(
            "ota-util failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        if let Some(attrs) = line.strip_prefix("!ATTRS_CUR=") {
            return Ok(!attrs.contains("LegacyBIOSBootable"));
        }
    }
    bail!("no ATTRS_CUR in ota-util output");
}

/// Revert a pending A/B flip. A no-op exit when there is nothing to
/// revert; a failure surfaces to the cancelling client.
pub async fn cancel_applied_update() -> eyre::Result<()> {
    let output = tokio::process::Command::new(OTA_UTIL)
        .arg("cancel")
        .output()
        .await
        .wrap_err("failed to run ota-util cancel")?;
    if !output.status.success() {
        bail!(
            "ota-util cancel failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}
