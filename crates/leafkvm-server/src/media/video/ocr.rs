// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Text recognition (OCR) of snapshots of the video input and of images
//! clients send, on the NPU with leafnn's PP-OCRv6_small models.
//!
//! OCR is optional: its models are files under `/userdata/ocr` (the
//! `--ocr-models` directory). Without them, or when they do not load, the
//! requests fail with the reason; nothing else is affected.
//!
//! One thread owns the models. It loads them when a job comes and unloads
//! them when none came for the idle time, so their NPU memory (about 65 MiB)
//! is only taken while OCR is in use. A snapshot loads them while the frame
//! is captured, so they are ready by the time the user has picked a region,
//! and a model that does not load fails the snapshot already. A panic in
//! loading or reading fails that request and drops the models; the thread
//! goes on.
//!
//! A region goes to the smallest detector that holds it at its own size;
//! larger ones (a whole 1080p screen) are scaled down into the 1440x832 one.

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, WrapErr as _};
use leafkvm_common::proto;
use leafnn_ppocr::{Ocr, RgbImage};
use leafnn_types::{OcrConfig, OcrModels, OcrOutput, Rect};
use tokio::sync::oneshot;
use tracing::{info, warn};

use super::{OcrError, OcrSettings as Settings};

/// Model files in the models directory: the detectors (each picked by
/// input size), the recognizer and its dictionary. Each .rknn has its
/// manifest next to it (.json).
pub(super) const DETECTORS: [&str; 2] = [
    "PP-OCRv6_small_det_640x640.rknn",
    "PP-OCRv6_small_det_1440x832.rknn",
];
pub(super) const RECOGNIZER: &str = "PP-OCRv6_small_rec_960.rknn";
pub(super) const DICTIONARY: &str = "PP-OCRv6_small_dict.txt";

/// How long a snapshot can be read after it was taken.
const SNAPSHOT_LIFETIME: Duration = Duration::from_secs(300);

/// Largest image a client can send, in pixels (as RGB: 25 MB).
const MAX_PIXELS: u64 = 3840 * 2160;

enum Job {
    /// Load the models unless loaded, and say how that went.
    Load(oneshot::Sender<eyre::Result<()>>),
    /// Drop the models: their files are about to change or go.
    Unload,
    Read {
        image: Arc<RgbImage>,
        region: Rect,
        reply: oneshot::Sender<eyre::Result<OcrOutput>>,
    },
}

static JOBS: OnceLock<mpsc::Sender<Job>> = OnceLock::new();

/// The models directory (`--ocr-models`).
static MODELS: OnceLock<PathBuf> = OnceLock::new();

struct Snapshot {
    id: String,
    taken: Instant,
    image: Arc<RgbImage>,
    /// The same frame as JPEG, for clients that cannot show it otherwise.
    jpeg: Arc<Vec<u8>>,
}

/// The latest snapshot; a new one replaces it.
static SNAPSHOT: Mutex<Option<Snapshot>> = Mutex::new(None);

/// Starts the model thread; the models themselves load on first use.
pub fn init(settings: Settings) {
    let _ = MODELS.set(settings.models.clone());
    super::ocr_install::init(&settings.models);
    let (sender, jobs) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("ocr".to_owned())
        .spawn(move || run(settings, jobs));
    match spawned {
        Ok(_) => {
            let _ = JOBS.set(sender);
        }
        Err(e) => warn!("OCR unavailable: cannot start its thread: {e}"),
    }
}

fn queue(job: Job) -> eyre::Result<()> {
    let jobs = JOBS
        .get()
        .ok_or_else(|| eyre::eyre!("OCR is not running"))?;
    jobs.send(job)
        .map_err(|_| eyre::eyre!("the OCR thread stopped"))
}

/// The model thread: loads the models for a job if they are not loaded,
/// and unloads them after `idle_unload` without one.
fn run(settings: Settings, jobs: mpsc::Receiver<Job>) {
    let mut loaded: Option<Loaded> = None;
    loop {
        let job = if loaded.is_some() {
            match jobs.recv_timeout(settings.idle_unload) {
                Ok(job) => job,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    loaded = None;
                    info!(idle = ?settings.idle_unload, "unloaded the OCR models");
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match jobs.recv() {
                Ok(job) => job,
                Err(_) => return,
            }
        };
        if let Job::Unload = job {
            if loaded.take().is_some() {
                info!("unloaded the OCR models");
            }
            continue;
        }
        let models = match loaded.take() {
            Some(models) => models,
            None => {
                let start = Instant::now();
                match guarded("loading the OCR models", || Loaded::load(&settings.models)) {
                    Ok(models) => {
                        info!(elapsed = ?start.elapsed(), "loaded the OCR models");
                        models
                    }
                    Err(e) => {
                        warn!("{e:#}");
                        match job {
                            Job::Load(reply) => drop(reply.send(Err(e))),
                            Job::Read { reply, .. } => drop(reply.send(Err(e))),
                            Job::Unload => {}
                        }
                        continue;
                    }
                }
            }
        };
        let mut models = Some(models);
        match job {
            Job::Load(reply) => drop(reply.send(Ok(()))),
            Job::Unload => {}
            Job::Read {
                image,
                region,
                reply,
            } => {
                let ocr = &mut models.as_mut().expect("just loaded").ocr;
                let output = guarded("text recognition", || {
                    ocr.recognize_region(&image, region)
                        .map_err(eyre::Report::from)
                });
                if output.is_err() {
                    // After a panic the models may be in any state.
                    models = None;
                }
                let _ = reply.send(output.wrap_err("text recognition"));
            }
        }
        loaded = models;
    }
}

/// Runs `f`, turning a panic into an error, so that a bad model file or a
/// bug fails the request rather than the OCR thread.
fn guarded<T>(what: &str, f: impl FnOnce() -> eyre::Result<T>) -> eyre::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|panic| {
        let message = panic
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        Err(eyre::eyre!("{what} panicked: {message}"))
    })
}

/// The model files that `dir` lacks.
pub(super) fn missing_files(dir: &Path) -> Vec<String> {
    DETECTORS
        .iter()
        .chain([&RECOGNIZER])
        .flat_map(|model| [model.to_string(), model.replace(".rknn", ".json")])
        .chain([DICTIONARY.to_owned()])
        .filter(|name| !dir.join(name).is_file())
        .collect()
}

/// Drops the loaded models, if any (their files are changing).
pub(super) fn unload() {
    let _ = queue(Job::Unload);
}

/// Fails with [`OcrError::Installing`] while an install runs, and with
/// [`OcrError::NotInstalled`] unless every model file is there.
fn check_installed() -> Result<(), OcrError> {
    if super::ocr_install::installing() {
        return Err(OcrError::Installing);
    }
    let dir = MODELS
        .get()
        .ok_or_else(|| eyre::eyre!("OCR is not running"))?;
    let missing = missing_files(dir);
    if missing.is_empty() {
        return Ok(());
    }
    let required = DETECTORS.len() * 2 + 3;
    Err(OcrError::NotInstalled(if missing.len() == required {
        format!("no OCR models in {}", dir.display())
    } else {
        format!("{} lacks {}", dir.display(), missing.join(", "))
    }))
}

struct Loaded {
    // Declared first, so dropped before the runtime its models came from.
    ocr: Ocr,
    _runtime: leafnn_rt::Runtime,
}

impl Loaded {
    fn load(dir: &Path) -> eyre::Result<Self> {
        let runtime = leafnn_rt::Runtime::open().wrap_err("opening the NPU")?;
        let models = OcrModels {
            det: DETECTORS.iter().map(|name| dir.join(name)).collect(),
            rec: vec![dir.join(RECOGNIZER)],
            dict: dir.join(DICTIONARY),
            rec_instances: 2,
        };
        let ocr = Ocr::load(&runtime, &models, OcrConfig::default())
            .wrap_err_with(|| format!("loading the OCR models from {}", dir.display()))?;
        Ok(Self {
            ocr,
            _runtime: runtime,
        })
    }
}

/// Captures the current frame for OCR and keeps it, loading the models
/// meanwhile, so they are ready when the user has picked a region.
pub async fn snapshot(quality: Option<u8>) -> Result<proto::OcrSnapshotResponse, OcrError> {
    check_installed()?;
    let (reply, load) = oneshot::channel();
    queue(Job::Load(reply))?;
    let frame = super::screenshot::capture_jpeg_and_rgb(quality).await?;
    load.await
        .map_err(|_| eyre::eyre!("the OCR thread stopped"))??;
    let image = RgbImage::new(frame.width as usize, frame.height as usize, frame.rgb)
        .wrap_err("snapshot image")?;
    let id = format!("{:032x}", rand::random::<u128>());
    *SNAPSHOT.lock().unwrap() = Some(Snapshot {
        id: id.clone(),
        taken: Instant::now(),
        image: Arc::new(image),
        jpeg: Arc::new(frame.jpeg),
    });
    // Free the frame when it can no longer be read, unless replaced already.
    let expiring = id.clone();
    tokio::spawn(async move {
        tokio::time::sleep(SNAPSHOT_LIFETIME).await;
        let mut snapshot = SNAPSHOT.lock().unwrap();
        if snapshot.as_ref().is_some_and(|s| s.id == expiring) {
            *snapshot = None;
        }
    });
    Ok(proto::OcrSnapshotResponse {
        snapshot_id: id,
        frame_id: frame.ts_us,
        width: frame.width,
        height: frame.height,
    })
}

/// The snapshot's frame as JPEG.
pub fn snapshot_image(id: &str) -> Result<Vec<u8>, OcrError> {
    current_snapshot(id, |s| s.jpeg.to_vec())
}

/// `read` applied to the snapshot `id`, unless it expired or was replaced.
fn current_snapshot<T>(id: &str, read: impl FnOnce(&Snapshot) -> T) -> Result<T, OcrError> {
    SNAPSHOT
        .lock()
        .unwrap()
        .as_ref()
        .filter(|s| s.id == id && s.taken.elapsed() < SNAPSHOT_LIFETIME)
        .map(read)
        .ok_or_else(|| {
            OcrError::Invalid("the snapshot expired or was replaced; take a new one".to_owned())
        })
}

/// Reads the text of a region of a snapshot or of a client's image.
pub async fn read(request: proto::OcrRequest) -> Result<proto::OcrResponse, OcrError> {
    let start = Instant::now();
    check_installed()?;
    let image = match request.image {
        Some(proto::ocr_request::Image::SnapshotId(id)) => {
            current_snapshot(&id, |s| s.image.clone())?
        }
        Some(proto::ocr_request::Image::Encoded(bytes)) => {
            tokio::task::spawn_blocking(move || decode(&bytes))
                .await
                .wrap_err("image decode task")?
                .map(Arc::new)
                .map_err(|e| OcrError::Invalid(format!("{e:#}")))?
        }
        None => return Err(OcrError::Invalid("no image".to_owned())),
    };
    let region = clip(request.region, image.width, image.height)
        .ok_or_else(|| OcrError::Invalid("the region does not overlap the image".to_owned()))?;
    let (width, height) = (image.width as u32, image.height as u32);
    let (reply, output) = oneshot::channel();
    queue(Job::Read {
        image,
        region,
        reply,
    })?;
    let output = output
        .await
        .map_err(|_| eyre::eyre!("the OCR thread stopped"))??;
    Ok(proto::OcrResponse {
        lines: output
            .lines
            .into_iter()
            .map(|line| proto::OcrLine {
                text: line.text,
                quad: line
                    .quad
                    .points
                    .iter()
                    .map(|p| proto::OcrPoint { x: p.x, y: p.y })
                    .collect(),
            })
            .collect(),
        width,
        height,
        elapsed_ms: start.elapsed().as_millis().try_into().unwrap_or(u32::MAX),
    })
}

/// `region` clipped to a `width` x `height` image (all of it when unset);
/// None when nothing is left.
fn clip(region: Option<proto::OcrRect>, width: usize, height: usize) -> Option<Rect> {
    let Some(r) = region else {
        return Some(Rect {
            x0: 0,
            y0: 0,
            x1: width,
            y1: height,
        });
    };
    let (x0, y0) = (r.x as usize, r.y as usize);
    let rect = Rect {
        x0,
        y0,
        x1: x0.saturating_add(r.width as usize).min(width),
        y1: y0.saturating_add(r.height as usize).min(height),
    };
    (rect.x0 < rect.x1 && rect.y0 < rect.y1).then_some(rect)
}

/// A PNG or JPEG image as RGB.
fn decode(bytes: &[u8]) -> eyre::Result<RgbImage> {
    let (width, height, rgb) = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        decode_png(bytes)?
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        decode_jpeg(bytes)?
    } else {
        eyre::bail!("the image is neither PNG nor JPEG");
    };
    Ok(RgbImage::new(width as usize, height as usize, rgb)?)
}

fn check_size(width: u32, height: u32) -> eyre::Result<()> {
    eyre::ensure!(
        u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "the image is {width}x{height}; at most {MAX_PIXELS} pixels (3840x2160) are read"
    );
    Ok(())
}

fn decode_png(bytes: &[u8]) -> eyre::Result<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    // 8 bits per channel, palettes expanded.
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().wrap_err("PNG header")?;
    let (width, height) = (reader.info().width, reader.info().height);
    check_size(width, height)?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| eyre::eyre!("the PNG is too large"))?;
    let mut pixels = vec![0; size];
    let info = reader.next_frame(&mut pixels).wrap_err("PNG data")?;
    pixels.truncate(info.buffer_size());
    let channels = match info.color_type {
        png::ColorType::Rgb => return Ok((width, height, pixels)),
        png::ColorType::Rgba => 4,
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Indexed => eyre::bail!("unexpected palette PNG output"),
    };
    let rgb = pixels
        .chunks_exact(channels)
        .flat_map(|px| match channels {
            1 | 2 => [px[0]; 3],
            _ => [px[0], px[1], px[2]],
        })
        .collect();
    Ok((width, height, rgb))
}

fn decode_jpeg(bytes: &[u8]) -> eyre::Result<(u32, u32, Vec<u8>)> {
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;

    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder
        .decode_headers()
        .map_err(|e| eyre::eyre!("JPEG header: {e:?}"))?;
    let (width, height) = decoder
        .dimensions()
        .ok_or_else(|| eyre::eyre!("JPEG without dimensions"))?;
    check_size(width as u32, height as u32)?;
    let rgb = decoder
        .decode()
        .map_err(|e| eyre::eyre!("JPEG data: {e:?}"))?;
    Ok((width as u32, height as u32, rgb))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: u32, y: u32, width: u32, height: u32) -> Option<proto::OcrRect> {
        Some(proto::OcrRect {
            x,
            y,
            width,
            height,
        })
    }

    #[test]
    fn clips_regions_to_the_image() {
        let whole = Rect {
            x0: 0,
            y0: 0,
            x1: 1920,
            y1: 1080,
        };
        assert_eq!(clip(None, 1920, 1080), Some(whole));
        assert_eq!(
            clip(rect(1800, 1000, 400, 400), 1920, 1080),
            Some(Rect {
                x0: 1800,
                y0: 1000,
                x1: 1920,
                y1: 1080
            })
        );
        assert_eq!(clip(rect(1920, 0, 10, 10), 1920, 1080), None);
        assert_eq!(clip(rect(10, 10, 0, 10), 1920, 1080), None);
        assert_eq!(clip(rect(u32::MAX, 0, u32::MAX, 1), 1920, 1080), None);
    }

    #[test]
    fn lists_missing_model_files() -> eyre::Result<()> {
        let dir = tempfile::tempdir()?;
        assert_eq!(missing_files(dir.path()).len(), 7);
        for name in [
            "PP-OCRv6_small_det_640x640.rknn",
            "PP-OCRv6_small_det_640x640.json",
            DICTIONARY,
        ] {
            std::fs::write(dir.path().join(name), b"")?;
        }
        assert_eq!(
            missing_files(dir.path()),
            [
                "PP-OCRv6_small_det_1440x832.rknn",
                "PP-OCRv6_small_det_1440x832.json",
                "PP-OCRv6_small_rec_960.rknn",
                "PP-OCRv6_small_rec_960.json",
            ]
        );
        Ok(())
    }

    #[test]
    fn decodes_png_and_jpeg() -> eyre::Result<()> {
        let mut png_bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut png_bytes, 2, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&[255, 0, 0, 255, 0, 0, 255, 128])?;
        writer.finish()?;
        let image = decode(&png_bytes)?;
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(image.data, [255, 0, 0, 0, 0, 255]);

        assert!(decode(b"GIF89a").is_err());
        assert!(decode(&[0xff, 0xd8, 0xff]).is_err());
        Ok(())
    }
}
