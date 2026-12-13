// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Installing the OCR models by download, behind `ocr_install_state`.
//!
//! The files of leafnn's PP-OCRv6_small recipe output (its models/ folder)
//! are fetched one by one into a staging folder next to the models folder.
//! Each model is checked against its manifest's SHA-256, and only then is
//! the staging folder renamed over the models folder, so a cancelled or
//! failed install leaves the models installed before it as they were. One
//! install at a time; a second start while one runs is refused.
//!
//! Progress is the `ocr_install_state` property: the installer writes the
//! watch channel here and [`run`] mirrors it onto the bus.

use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

use color_eyre::eyre::{self, bail, WrapErr as _};
use leafkvm_common::proto::{self, property::Prop, OcrInstallPhase};
use reqwest::header::CONTENT_LENGTH;
use sha2::{Digest as _, Sha256};
use tokio::sync::{watch, Mutex};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::ocr::{DETECTORS, DICTIONARY, RECOGNIZER};
use super::OcrError;
use crate::properties::{Bus, PropertySource};
use crate::utils::download::{self, FileSink};

/// Where an install with no URL downloads from: the models in leafnn's
/// repository at a fixed release.
pub const DEFAULT_URL: &str =
    "https://raw.githubusercontent.com/leafkvm/leafnn/v0.2.0/recipes/PP-OCRv6_small/models";

/// The licenses that go with the models (AGPL-3.0 for them, Apache-2.0 for
/// the upstream models they derive from), fetched with them.
const LICENSES: [&str; 3] = ["LICENSE", "NOTICE", "LICENSE-APACHE"];

/// Written into the models folder: the URL the models came from, as asked
/// (empty for the default).
const SOURCE_FILE: &str = "SOURCE";

pub static STATE: LazyLock<watch::Sender<proto::OcrInstallState>> =
    LazyLock::new(|| watch::channel(proto::OcrInstallState::default()).0);

/// The models folder (`--ocr-models`).
static MODELS: OnceLock<PathBuf> = OnceLock::new();

struct Running {
    task: JoinHandle<()>,
    cancel: CancellationToken,
}

/// The single install slot; also serializes start, cancel and remove.
static RUNNING: Mutex<Option<Running>> = Mutex::const_new(None);

/// The files to fetch, in order: each model's manifest before the model,
/// which is checked against it.
fn files() -> Vec<String> {
    DETECTORS
        .iter()
        .chain([&RECOGNIZER])
        .flat_map(|model| [model.replace(".rknn", ".json"), model.to_string()])
        .chain([DICTIONARY.to_owned()])
        .chain(LICENSES.iter().map(|name| name.to_string()))
        .collect()
}

fn staging_dir(models: &Path) -> PathBuf {
    models.with_extension("download")
}

fn old_dir(models: &Path) -> PathBuf {
    models.with_extension("old")
}

/// Records the models folder, clears what an interrupted install left, and
/// sets the initial state from what the folder holds.
pub fn init(models: &Path) {
    let _ = MODELS.set(models.to_path_buf());
    for leftover in [staging_dir(models), old_dir(models)] {
        if leftover.exists() {
            if let Err(e) = std::fs::remove_dir_all(&leftover) {
                warn!("cannot remove {}: {e}", leftover.display());
            }
        }
    }
    let installed = super::ocr::missing_files(models).is_empty();
    STATE.send_replace(proto::OcrInstallState {
        phase: if installed {
            OcrInstallPhase::Installed
        } else {
            OcrInstallPhase::NotInstalled
        } as i32,
        source_url: std::fs::read_to_string(models.join(SOURCE_FILE))
            .map(|s| s.trim().to_owned())
            .unwrap_or_default(),
        default_url: DEFAULT_URL.to_owned(),
        ..Default::default()
    });
}

/// Whether an install is running now.
pub fn installing() -> bool {
    STATE.borrow().phase == OcrInstallPhase::Downloading as i32
}

/// The URL the files are fetched under, `<folder>/<file name>`: `input`
/// without a trailing slash, or [`DEFAULT_URL`] when it is empty.
fn folder_url(input: &str) -> Result<String, String> {
    let input = input.trim();
    let input = if input.is_empty() { DEFAULT_URL } else { input };
    let url = reqwest::Url::parse(input).map_err(|e| format!("invalid URL: {e}"))?;
    if !matches!(url.scheme(), "https" | "http") {
        return Err("the URL must be http:// or https://".to_owned());
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// Starts an install from `base_url` (see [`folder_url`]). The answer is
/// immediate; progress is the property.
pub async fn start(base_url: &str) -> Result<(), OcrError> {
    let models = MODELS
        .get()
        .ok_or_else(|| eyre::eyre!("OCR is not running"))?
        .clone();
    let folder = folder_url(base_url).map_err(OcrError::Invalid)?;
    let mut slot = RUNNING.lock().await;
    if slot.as_ref().is_some_and(|r| !r.task.is_finished()) {
        return Err(OcrError::Busy(
            "an installation is already running".to_owned(),
        ));
    }
    let files = files();
    let source = base_url.trim().to_owned();
    STATE.send_modify(|s| {
        *s = proto::OcrInstallState {
            phase: OcrInstallPhase::Downloading as i32,
            download: Some(proto::TransferProgress::default()),
            file_count: files.len() as u32,
            source_url: source.clone(),
            default_url: DEFAULT_URL.to_owned(),
            ..Default::default()
        }
    });
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            info!("OCR models: installing from {folder}");
            match install(&folder, &source, &files, &models, &cancel).await {
                Ok(()) => info!("OCR models: installed"),
                Err(e) => {
                    let _ = tokio::fs::remove_dir_all(staging_dir(&models)).await;
                    if cancel.is_cancelled() {
                        info!("OCR models: install cancelled");
                        reset_state(&models);
                    } else {
                        warn!("OCR models: install failed: {e:#}");
                        STATE.send_modify(|s| {
                            s.phase = OcrInstallPhase::Failed as i32;
                            s.error = Some(format!("{e:#}"));
                        });
                    }
                }
            }
        }
    });
    *slot = Some(Running { task, cancel });
    Ok(())
}

/// Cancels a running install and waits for it to unwind (no-op if idle).
pub async fn cancel() {
    let mut slot = RUNNING.lock().await;
    if let Some(running) = slot.take() {
        running.cancel.cancel();
        let _ = running.task.await;
    }
}

/// Cancels a running install and deletes the installed models.
pub async fn remove() -> eyre::Result<()> {
    cancel().await;
    let models = MODELS
        .get()
        .ok_or_else(|| eyre::eyre!("OCR is not running"))?;
    super::ocr::unload();
    for dir in [models.clone(), staging_dir(models), old_dir(models)] {
        match tokio::fs::remove_dir_all(&dir).await {
            Ok(()) => info!("removed {}", dir.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).wrap_err_with(|| format!("cannot remove {}", dir.display())),
        }
    }
    reset_state(models);
    Ok(())
}

/// The state after an install that did not complete, or a removal: what
/// the models folder holds says installed or not.
fn reset_state(models: &Path) {
    let installed = super::ocr::missing_files(models).is_empty();
    let source_url = std::fs::read_to_string(models.join(SOURCE_FILE))
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    STATE.send_modify(|s| {
        *s = proto::OcrInstallState {
            phase: if installed {
                OcrInstallPhase::Installed
            } else {
                OcrInstallPhase::NotInstalled
            } as i32,
            source_url,
            default_url: DEFAULT_URL.to_owned(),
            ..Default::default()
        }
    });
}

async fn install(
    folder: &str,
    source: &str,
    files: &[String],
    models: &Path,
    cancel: &CancellationToken,
) -> eyre::Result<()> {
    let staging = staging_dir(models);
    let _ = tokio::fs::remove_dir_all(&staging).await;
    tokio::fs::create_dir_all(&staging)
        .await
        .wrap_err_with(|| format!("cannot create {}", staging.display()))?;
    let client = download::client()?;
    let urls = files
        .iter()
        .map(|name| reqwest::Url::parse(&format!("{folder}/{name}")))
        .collect::<Result<Vec<_>, _>>()
        .wrap_err("invalid download URL")?;

    // Every size first, for one progress over all files.
    let mut sizes = Vec::new();
    for url in &urls {
        let head = tokio::select! {
            _ = cancel.cancelled() => bail!("cancelled"),
            head = client.head(url.clone()).send() => head.wrap_err_with(|| format!("cannot reach {url}"))?,
        };
        if !head.status().is_success() {
            bail!("{url}: HTTP {}", head.status());
        }
        sizes.push(
            head.headers()
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok()),
        );
    }
    let total = sizes.iter().copied().sum::<Option<u64>>();

    let mut done = 0;
    for (index, (name, url)) in files.iter().zip(&urls).enumerate() {
        STATE.send_modify(|s| {
            s.file_index = index as u32 + 1;
            s.file_name = name.clone();
        });
        let (mut sink, _, _) = FileSink::resume(&staging.join(name))
            .await
            .wrap_err_with(|| format!("cannot write {name}"))?;
        let fetch = download::Fetch {
            client: &client,
            url,
            cookie: None,
            received: 0,
            validator: None,
            size: sizes[index],
        };
        done += download::run(fetch, &mut sink, cancel, |p| {
            let progress = proto::TransferProgress {
                received: done + p.received,
                total,
                bytes_per_second: p.bytes_per_second,
                retrying: p.retrying.clone(),
            };
            STATE.send_if_modified(|s| {
                if s.download.as_ref() == Some(&progress) {
                    return false;
                }
                s.download = Some(progress);
                true
            });
        })
        .await
        .wrap_err_with(|| format!("downloading {name}"))?;
    }
    if cancel.is_cancelled() {
        bail!("cancelled");
    }

    tokio::task::spawn_blocking({
        let staging = staging.clone();
        move || check(&staging)
    })
    .await
    .wrap_err("check task")??;
    tokio::fs::write(staging.join(SOURCE_FILE), source)
        .await
        .wrap_err("cannot record the models' source")?;

    // Past here the install is no longer interruptible.
    let old = old_dir(models);
    let _ = tokio::fs::remove_dir_all(&old).await;
    let had_models = tokio::fs::try_exists(models).await.unwrap_or(false);
    if had_models {
        tokio::fs::rename(models, &old)
            .await
            .wrap_err_with(|| format!("cannot move {} aside", models.display()))?;
    }
    if let Err(e) = tokio::fs::rename(&staging, models).await {
        if had_models {
            let _ = tokio::fs::rename(&old, models).await;
        }
        return Err(e).wrap_err_with(|| format!("cannot install into {}", models.display()));
    }
    // Models loaded from the files replaced load afresh on next use.
    super::ocr::unload();
    let _ = tokio::fs::remove_dir_all(&old).await;
    STATE.send_modify(|s| {
        s.phase = OcrInstallPhase::Installed as i32;
        s.download = None;
        s.file_index = 0;
        s.file_name.clear();
        s.error = None;
    });
    Ok(())
}

/// Checks the downloaded files: every manifest parses as one, every model
/// has the SHA-256 its manifest names, the dictionary is not empty.
fn check(staging: &Path) -> eyre::Result<()> {
    for model in DETECTORS.iter().chain([&RECOGNIZER]) {
        let manifest_name = model.replace(".rknn", ".json");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(staging.join(&manifest_name))?)
                .wrap_err_with(|| format!("{manifest_name} is not JSON"))?;
        serde_json::from_value::<leafnn_types::ModelManifest>(manifest.clone())
            .wrap_err_with(|| format!("{manifest_name} is not a model manifest"))?;
        let want = manifest["sha256"]
            .as_str()
            .ok_or_else(|| eyre::eyre!("{manifest_name} names no sha256"))?;
        let got = hex::encode(Sha256::digest(std::fs::read(staging.join(model))?));
        eyre::ensure!(
            got.eq_ignore_ascii_case(want),
            "{model} does not match its manifest: SHA-256 {got}, expected {want}"
        );
    }
    eyre::ensure!(
        std::fs::metadata(staging.join(DICTIONARY))?.len() > 0,
        "{DICTIONARY} is empty"
    );
    Ok(())
}

pub struct InstallStateSource;

impl PropertySource for InstallStateSource {
    fn number(&self) -> u32 {
        Prop::OcrInstallState(Default::default()).number()
    }
    fn current(&self) -> Option<Prop> {
        Some(Prop::OcrInstallState(STATE.borrow().clone()))
    }
}

/// Mirrors the install state onto the bus.
pub async fn run(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
    let mut rx = STATE.subscribe();
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            changed = rx.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                let state = rx.borrow_and_update().clone();
                bus.property(Prop::OcrInstallState(state));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_urls() {
        assert_eq!(folder_url(" ").as_deref(), Ok(DEFAULT_URL));
        assert_eq!(
            folder_url(" https://example.com/ocr/models/ ").as_deref(),
            Ok("https://example.com/ocr/models")
        );
        assert!(folder_url("ftp://example.com/models").is_err());
        assert!(folder_url("not a url").is_err());
    }

    #[test]
    fn fetches_manifests_before_models_and_the_licenses() {
        let files = files();
        assert_eq!(files.len(), 10);
        for model in DETECTORS.iter().chain([&RECOGNIZER]) {
            let manifest = files
                .iter()
                .position(|f| *f == model.replace(".rknn", ".json"));
            let model = files.iter().position(|f| f == model);
            assert!(manifest.unwrap() < model.unwrap());
        }
        assert!(LICENSES.iter().all(|l| files.iter().any(|f| f == l)));
    }
}
