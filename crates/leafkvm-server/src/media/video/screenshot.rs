// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! One-shot JPEG screenshots via an ad-hoc KMPP MJPEG channel.
//!
//! A screenshot is just another capture consumer: it attaches, gets exactly
//! one raw frame, hands its DMA-BUF to a freshly created MJPEG encoder
//! channel, and detaches. The channel lives only for the one frame — the
//! stream encoder (H.26x) is untouched, and the VEPU511 interleaves the
//! single JPEG frame between stream frames.
//!
//! PNG is the lossless alternative and takes a CPU path: the consumer
//! copies the raw frame out of its capture buffer, and a blocking task
//! converts it to RGB and encodes it.

use std::os::fd::AsRawFd as _;
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{self, WrapErr as _};
use rk_kmpp::types::{Coding, FrameFormat, RcMode};
use rk_kmpp::venc::{FrameDesc, Venc, VencInit};
use rk_kmpp::Kmpp;
use tokio::io::unix::AsyncFd;
use tokio::sync::oneshot;
use tracing::warn;

use leafkvm_common::pixel_format::PixelFormat;

use super::yuv::YuvMatrix;
use crate::media::video::source::{self, BufferHold, Frame, FrameConsumer, SourceParams, Verdict};
use leafkvm_common::{ColorInfo, ColorRange};
use rk_dma_buf_mem::MappedDmaBuffer;

/// Default JPEG quality factor (`jpeg:q_factor`, 1-99) when the request
/// doesn't pick one. 90 is visually lossless for desktop content while
/// staying well under a raw frame's size.
const DEFAULT_Q_FACTOR: u8 = 90;

/// End-to-end budget: attach + next captured frame + hardware encode. The
/// capture source runs at frame rate once attached, so anything beyond a
/// few frame times means the pipeline is stuck.
const TIMEOUT: Duration = Duration::from_millis(1500);

/// Grab the current video input as a JPEG. `quality` = `jpeg:q_factor`
/// (1..=99, validated by the dispatcher); None = [`DEFAULT_Q_FACTOR`].
pub async fn capture_jpeg(quality: Option<u8>) -> eyre::Result<Vec<u8>> {
    let state = source::input_state();
    if !state.ready {
        eyre::bail!("video input not ready");
    }

    let (tx, rx) = oneshot::channel();
    source::attach(Box::new(OneShotJpeg {
        tx: Some(tx),
        venc: None,
        q_factor: quality.unwrap_or(DEFAULT_Q_FACTOR),
        raw: None,
    }))?;

    tokio::time::timeout(TIMEOUT, async {
        // The hold keeps the capture buffer as it is until the encode is done.
        let (venc, _hold) = rx
            .await
            .map_err(|_| eyre::eyre!("screenshot consumer dropped (encoder setup failed?)"))?;
        drain_one_packet(&venc).await
    })
    .await
    .map_err(|_| eyre::eyre!("timed out waiting for screenshot frame"))?
}

async fn drain_one_packet(venc: &AsyncFd<Venc>) -> eyre::Result<Vec<u8>> {
    loop {
        let mut guard = venc.readable().await?;
        match venc.get_ref().get_packet() {
            Ok(Some(packet)) => return Ok(packet.data().to_vec()),
            Ok(None) => {
                guard.clear_ready();
                continue;
            }
            Err(e) => return Err(eyre::eyre!("get_packet: {e}")),
        }
    }
}

/// The one-shot consumer: builds the MJPEG channel on `start`, submits the
/// first frame it sees, hands the channel (and the hold on the frame's
/// buffer) back to the requester, detaches.
struct OneShotJpeg {
    tx: Option<oneshot::Sender<(Arc<AsyncFd<Venc>>, BufferHold)>>,
    venc: Option<Arc<AsyncFd<Venc>>>,
    q_factor: u8,
    /// Also copies the frame out, for [`capture_jpeg_and_rgb`].
    raw: Option<oneshot::Sender<eyre::Result<RawFrame>>>,
}

impl FrameConsumer for OneShotJpeg {
    fn label(&self) -> &'static str {
        "screenshot"
    }

    fn start(&mut self, params: &SourceParams) -> eyre::Result<()> {
        if self.raw.is_some() {
            check_rgb_convertible(params.format)?;
        }
        let kmpp = Kmpp::open()?;
        let venc = Venc::create(
            &kmpp,
            &VencInit::new(Coding::Mjpeg, params.width, params.encoder_height()),
        )?;

        let fmt: FrameFormat = params
            .format
            .try_into()
            .map_err(|e| eyre::eyre!("capture format not JPEG-encodable: {e:?}"))?;
        let cfg = venc.new_cfg()?;
        cfg.set_s32("codec:type", Coding::Mjpeg as i32)?;
        cfg.set_s32("prep:width", params.width as i32)?;
        cfg.set_s32("prep:height", params.encoder_height() as i32)?;
        cfg.set_s32("prep:hor_stride", params.stride as i32)?;
        cfg.set_s32("prep:ver_stride", params.height as i32)?;
        cfg.set_s32("prep:format", fmt as i32)?;
        // JPEG carries no VUI: JFIF decoders assume full-range samples, so
        // limited-range captures must be expanded at encode time instead of
        // signalled. Setting the input range (with `prep:range_out` left at
        // its full-range default) makes the VEPU511 range transform expand
        // limited input; full-range input passes through untouched. The
        // 601-vs-709 matrix difference is not converted — the hardware has
        // no YUV-to-YUV matrix stage — but that error is subtle next to a
        // range mismatch.
        let range = match params.color.range {
            ColorRange::Limited => rk_kmpp::types::ColorRange::Limited,
            ColorRange::Full => rk_kmpp::types::ColorRange::Full,
        };
        cfg.set_s32("prep:colorrange", range as i32)?;
        // Fixed-QP with an explicit q_factor: the kernel's `proc_jpeg_cfg`
        // takes the "fix qfactor" path when rc mode is FIXQP, which is
        // exactly right for a single frame — no rate-control state to warm.
        cfg.set_s32("rc:mode", RcMode::FixQp as i32)?;
        cfg.set_s32("jpeg:q_factor", self.q_factor as i32)?;
        venc.set_cfg(&cfg).wrap_err("MPP_ENC_SET_CFG (mjpeg)")?;

        self.venc = Some(Arc::new(AsyncFd::new(venc)?));
        Ok(())
    }

    fn frame(&mut self, params: &SourceParams, frame: &Frame<'_>) -> Verdict {
        let Some(venc) = self.venc.take() else {
            return Verdict::Detach; // second frame after a submit race; done
        };
        if let Some(raw) = self.raw.take() {
            let _ = raw.send(copy_frame(params, frame));
        }
        let desc = FrameDesc::new(
            params.width,
            params.encoder_height(),
            params.stride,
            params.height,
            params.format.try_into().unwrap(), // proven in start()
            frame.fd.as_raw_fd(),
        );
        if let Err(e) = venc.get_ref().put_frame(&desc) {
            warn!("screenshot put_frame failed: {e}");
            return Verdict::Detach; // requester times out; error logged here
        }
        if let Some(tx) = self.tx.take() {
            let _ = tx.send((venc, frame.hold()));
        }
        Verdict::Detach
    }
}

// ---- PNG ---------------------------------------------------------------------

/// Grab the current video input as a PNG: the next raw frame, converted to
/// 8-bit RGB (YCbCr per the source's signalled matrix and range; RGB as
/// captured) and encoded on a blocking thread.
pub async fn capture_png() -> eyre::Result<Vec<u8>> {
    let raw = capture_raw().await?;
    tokio::task::spawn_blocking(move || encode_png(&raw))
        .await
        .wrap_err("png encode task")?
}

/// The next raw frame, copied out of its capture buffer.
async fn capture_raw() -> eyre::Result<RawFrame> {
    let state = source::input_state();
    if !state.ready {
        eyre::bail!("video input not ready");
    }

    let (tx, rx) = oneshot::channel();
    source::attach(Box::new(OneShotRaw { tx: Some(tx) }))?;
    tokio::time::timeout(TIMEOUT, rx)
        .await
        .map_err(|_| eyre::eyre!("timed out waiting for screenshot frame"))?
        .map_err(|_| eyre::eyre!("screenshot consumer dropped"))?
}

struct RawFrame {
    data: Vec<u8>,
    ts_us: i64,
    width: u32,
    height: u32,
    stride: u32,
    format: PixelFormat,
    color: ColorInfo,
}

/// The one-shot raw consumer: copies the first frame it sees, detaches.
/// The copy happens in the callback because the buffer is requeued right
/// after it (see [`Frame`]).
struct OneShotRaw {
    tx: Option<oneshot::Sender<eyre::Result<RawFrame>>>,
}

impl FrameConsumer for OneShotRaw {
    fn label(&self) -> &'static str {
        "screenshot-png"
    }

    fn start(&mut self, params: &SourceParams) -> eyre::Result<()> {
        check_rgb_convertible(params.format)
    }

    fn frame(&mut self, params: &SourceParams, frame: &Frame<'_>) -> Verdict {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(copy_frame(params, frame));
        }
        Verdict::Detach
    }
}

fn check_rgb_convertible(format: PixelFormat) -> eyre::Result<()> {
    match format {
        PixelFormat::RGB888 | PixelFormat::YUV444 | PixelFormat::NV16 | PixelFormat::NV12 => Ok(()),
        other => Err(eyre::eyre!("capture format {other} not RGB-convertible")),
    }
}

/// One frame as JPEG and as RGB.
pub(super) struct CapturedFrame {
    pub jpeg: Vec<u8>,
    /// Capture time, CLOCK_MONOTONIC microseconds: the frame's id in the
    /// encoded stream (its pts, and its RTP timestamp on the 90 kHz clock).
    pub ts_us: i64,
    pub width: u32,
    pub height: u32,
    /// Tightly packed R,G,B rows.
    pub rgb: Vec<u8>,
}

/// The next frame both as a hardware JPEG (`quality` as for
/// [`capture_jpeg`]) and as RGB (as for [`capture_png`]): OCR snapshots, so
/// that the client shows exactly the frame that is read.
pub(super) async fn capture_jpeg_and_rgb(quality: Option<u8>) -> eyre::Result<CapturedFrame> {
    let state = source::input_state();
    if !state.ready {
        eyre::bail!("video input not ready");
    }

    let (tx, rx) = oneshot::channel();
    let (raw_tx, raw_rx) = oneshot::channel();
    source::attach(Box::new(OneShotJpeg {
        tx: Some(tx),
        venc: None,
        q_factor: quality.unwrap_or(DEFAULT_Q_FACTOR),
        raw: Some(raw_tx),
    }))?;

    let (jpeg, raw) = tokio::time::timeout(TIMEOUT, async {
        // The frame is copied out before the encoder gets it.
        let raw = raw_rx.await.map_err(|_| {
            eyre::eyre!("snapshot consumer dropped (unsupported capture format?)")
        })??;
        let (venc, _hold) = rx
            .await
            .map_err(|_| eyre::eyre!("snapshot consumer dropped (encoder setup failed?)"))?;
        Ok::<_, eyre::Report>((drain_one_packet(&venc).await?, raw))
    })
    .await
    .map_err(|_| eyre::eyre!("timed out waiting for the snapshot frame"))??;

    tokio::task::spawn_blocking(move || CapturedFrame {
        jpeg,
        ts_us: raw.ts_us,
        width: raw.width,
        height: raw.height,
        rgb: to_rgb(&raw),
    })
    .await
    .wrap_err("snapshot RGB conversion task")
}

fn copy_frame(params: &SourceParams, frame: &Frame<'_>) -> eyre::Result<RawFrame> {
    let len = params.format.buffer_size(params.stride, params.height) as usize;
    eyre::ensure!(
        len <= frame.len,
        "capture buffer {} bytes, layout needs {len}",
        frame.len
    );
    let map = MappedDmaBuffer::map_read_only(frame.fd, frame.len)
        .wrap_err("map screenshot capture dma-buf")?;
    let data = map.read()[..len].to_vec();
    Ok(RawFrame {
        data,
        ts_us: frame.ts_us,
        width: params.width,
        height: params.height,
        stride: params.stride,
        format: params.format,
        color: params.color,
    })
}

fn encode_png(raw: &RawFrame) -> eyre::Result<Vec<u8>> {
    let rgb = to_rgb(raw);
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, raw.width, raw.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    // fdeflate-backed: fast, and desktop content still compresses well.
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&rgb)?;
    writer.finish()?;
    Ok(out)
}

/// Tightly packed R,G,B rows.
fn to_rgb(raw: &RawFrame) -> Vec<u8> {
    let (w, h, stride) = (raw.width as usize, raw.height as usize, raw.stride as usize);
    let mut rgb = Vec::with_capacity(w * h * 3);
    if raw.format == PixelFormat::RGB888 {
        // VICAP's RGB888 is B,G,R in memory (see source.rs).
        for row in raw.data.chunks(stride).take(h) {
            for px in row[..w * 3].chunks_exact(3) {
                rgb.extend_from_slice(&[px[2], px[1], px[0]]);
            }
        }
        return rgb;
    }
    let m = YuvMatrix::new(raw.color);
    let chroma = &raw.data[stride * h..];
    for y in 0..h {
        let luma_row = &raw.data[y * stride..];
        for x in 0..w {
            let (luma, cb, cr) = match raw.format {
                PixelFormat::YUV444 => {
                    let p = &luma_row[x * 3..];
                    (p[0], p[1], p[2])
                }
                // Semi-planar: UV pairs follow the luma plane, one pair
                // per two pixels; NV12 also shares each chroma row
                // between two luma rows.
                _ => {
                    let cy = if raw.format == PixelFormat::NV12 {
                        y / 2
                    } else {
                        y
                    };
                    let c = &chroma[cy * stride + (x & !1)..];
                    (luma_row[x], c[0], c[1])
                }
            };
            rgb.extend_from_slice(&m.rgb(luma, cb, cr));
        }
    }
    rgb
}
