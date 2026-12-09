// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The video capture source: one supervised task owning the MIPI CSI-2
//! receiver (`/dev/vicap`, the rk-vicap driver) and its capture buffers,
//! negotiating each stream with the HDMI bridge daemon ([`super::bridge`])
//! and fanning frames out to attached [`FrameConsumer`]s.
//!
//! The receiver does not know the transmitter: the bridge's `Video` report
//! says what it sends (size, CSI-2 data type, lane rate). For each report a
//! capture session sets the receiver up, starts it, and only then
//! acknowledges the report ([`super::bridge::set_streaming`]); the bridge
//! sends nothing for an unacknowledged report, so the receiver always runs
//! before the transmitter. A new report or a new bridge instance ends the
//! session.
//!
//! Capture is demand-driven: the receiver streams only while at least one
//! consumer is attached (the H.26x encoder while stream clients exist, a
//! one-shot encoder during a screenshot, the GUI preview while its socket is
//! set). With no consumers the task idles on bridge changes, so an
//! unattended device pays no capture DDR bandwidth.
//!
//! The capture is progressive: besides the complete frame, consumers see
//! the rows of a frame as they arrive ([`FrameConsumer::progress`]), which
//! lets the encoder run behind the capture (rolling encoding). A buffer goes
//! back to the receiver once its frame ended and every [`BufferHold`] taken
//! on it is dropped.
//!
//! With HDMI pixel repetition (N > 1), [`repeat`] shrinks incoming rows into
//! native-width buffers before delivery.
//!
//! Consumers are synchronous and must be quick — a callback runs on the
//! capture task. Submitting the DMA-BUF fd to another kernel device (KMPP
//! encoder), a non-blocking sendmsg, or a short memcpy are all fine;
//! anything that awaits is not.

use std::cell::Cell;
use std::os::fd::{AsFd as _, BorrowedFd};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, WrapErr as _};
use leafkvm_common::pixel_format::PixelFormat;
use leafkvm_common::proto;
use leafkvm_common::{ColorInfo, ColorRange, ColorSpace};
use leafkvm_vicap::{dt, fourcc, Caps, Format, Record, RecordKind, Vicap};
use rk_dma_buf_mem::DmaBuffer;
use tokio::io::unix::AsyncFd;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::media::video::bridge::{self, StreamingError};
use crate::media::video::repeat::{self, Repeat};
use crate::properties::{Bus, PropertySource};

/// Buffers in rotation. A buffer stays out of the rotation while a consumer
/// holds it (the encoder until its record for the frame, about one frame
/// time with progressive input); the GUI preview reads its buffers without
/// a hold and gets ~`BUF_COUNT - 1` frame times.
const BUF_COUNT: u32 = 5;
/// A progress record every this many rows: 17 per 1080p frame, about one
/// per millisecond at 60 Hz.
const PROGRESS_STEP: u32 = 64;
/// After a failed session or a stale report: retry on the next bridge
/// change, at the latest after this long.
const RETRY: Duration = Duration::from_secs(1);

// ---- Consumer interface ----------------------------------------------------

/// Fixed per capture session; consumers size their downstream (encoder
/// geometry, preview headers) from this.
#[derive(Debug, Clone, Copy)]
pub struct SourceParams {
    pub width: u32,
    pub height: u32,
    /// The receiver's real line stride, which is NOT necessarily
    /// `align(width, n)`. See `EncoderGeometry` in encoder.rs for why this
    /// must be derived exactly once. Semi-planar formats have their UV plane
    /// at `stride * height`.
    pub stride: u32,
    pub format: PixelFormat,
    pub fps: (u64, u64),
    pub color: ColorInfo,
}

impl SourceParams {
    /// The height the hardware encoders (H.264, H.265, JPEG) take: rounded
    /// down to even. An odd height of packed RGB / YUV444 input hangs the
    /// encoder (rkvenc task timeout, failed reset, the watchdog reboots;
    /// measured with 1366x767); NV16 survives it but takes the same rule.
    pub fn encoder_height(&self) -> u32 {
        self.height & !1
    }
}

/// One capture buffer during a callback. A complete frame stays as it is
/// until the buffer is requeued: right after the callback, unless a consumer
/// took a [`BufferHold`].
pub struct Frame<'a> {
    pub fd: BorrowedFd<'a>,
    pub len: usize,
    /// Frame start, CLOCK_MONOTONIC microseconds.
    pub ts_us: i64,
    /// Time of the event behind this callback (complete: the end of the
    /// frame's DMA), CLOCK_MONOTONIC microseconds.
    pub event_us: i64,
    /// Frame number of the capture session (a gap = dropped frames).
    pub seq: u32,
    /// Rows in memory, counted from row 0; the height once complete.
    pub rows: u32,
    hold: HoldSource<'a>,
}

struct HoldSource<'a> {
    count: &'a Cell<u32>,
    session: u32,
    index: u32,
    release: &'a mpsc::UnboundedSender<(u32, u32)>,
}

impl Frame<'_> {
    /// Keep this buffer out of the capture rotation until the hold is
    /// dropped (e.g. while the encoder still reads it).
    pub fn hold(&self) -> BufferHold {
        let h = &self.hold;
        h.count.set(h.count.get() + 1);
        BufferHold {
            session: h.session,
            index: h.index,
            release: h.release.clone(),
        }
    }
}

/// See [`Frame::hold`]. Dropping it may requeue the buffer.
pub struct BufferHold {
    session: u32,
    index: u32,
    release: mpsc::UnboundedSender<(u32, u32)>,
}

impl Drop for BufferHold {
    fn drop(&mut self) {
        // Err: the source task is gone, and the buffer with it.
        let _ = self.release.send((self.session, self.index));
    }
}

pub enum Verdict {
    Continue,
    /// Unregister this consumer; [`FrameConsumer::stop`] is called.
    Detach,
}

pub trait FrameConsumer: Send {
    fn label(&self) -> &'static str;

    /// A capture session (re)starts — called on attach if one is already
    /// running, and again after every source change. An error detaches the
    /// consumer.
    fn start(&mut self, params: &SourceParams) -> eyre::Result<()>;

    /// A frame is being captured; `frame.rows` rows are in memory. Called at
    /// the start of a frame and then every few rows (only the latest count
    /// when the task runs late); a frame may also go straight to
    /// [`Self::frame`] or [`Self::aborted`] without any call here.
    fn progress(&mut self, _params: &SourceParams, _frame: &Frame<'_>) -> Verdict {
        Verdict::Continue
    }

    /// One complete frame. See [`Frame`] for the validity window.
    fn frame(&mut self, params: &SourceParams, frame: &Frame<'_>) -> Verdict;

    /// A frame that had [`Self::progress`] calls failed; it never completes.
    fn aborted(&mut self, _frame: &Frame<'_>) {}

    /// Capture is stopping: source change, signal loss, detach, or
    /// shutdown. `start` is called again if a new session begins.
    fn stop(&mut self) {}
}

// ---- Attach channel & input state ------------------------------------------

static ATTACH: OnceLock<mpsc::Sender<Box<dyn FrameConsumer>>> = OnceLock::new();
static ATTACH_RX: std::sync::Mutex<Option<mpsc::Receiver<Box<dyn FrameConsumer>>>> =
    std::sync::Mutex::new(None);

/// Latest reported state of the HDMI/VGA input.
static INPUT_STATE: LazyLock<watch::Sender<proto::VideoInputState>> =
    LazyLock::new(|| watch::channel(proto::VideoInputState::default()).0);

/// Create the attach channel. Called once at boot, before the source task
/// is spawned.
pub fn init() {
    let (tx, rx) = mpsc::channel(8);
    ATTACH
        .set(tx)
        .unwrap_or_else(|_| panic!("video::source::init called twice"));
    *ATTACH_RX.lock().unwrap() = Some(rx);
}

/// Register a consumer with the running capture source. It starts receiving
/// frames with the next session (immediately if one is running).
pub fn attach(consumer: Box<dyn FrameConsumer>) -> eyre::Result<()> {
    let tx = ATTACH
        .get()
        .ok_or_else(|| eyre::eyre!("video source is not initialized"))?;
    tx.try_send(consumer)
        .map_err(|_| eyre::eyre!("video source is not accepting consumers"))
}

pub fn input_state() -> proto::VideoInputState {
    INPUT_STATE.borrow().clone()
}

pub fn subscribe_input_state() -> watch::Receiver<proto::VideoInputState> {
    INPUT_STATE.subscribe()
}

/// `video_input_state` for the property registry (read-only, runtime).
pub struct InputStateSource;

impl PropertySource for InputStateSource {
    fn number(&self) -> u32 {
        proto::property::Prop::VideoInputState(Default::default()).number()
    }
    fn current(&self) -> Option<proto::property::Prop> {
        Some(proto::property::Prop::VideoInputState(input_state()))
    }
}

// ---- What the bridge sends -> what the receiver captures --------------------

#[derive(Debug, Clone)]
struct Plan {
    instance: u64,
    sequence: u32,
    /// Input fields of SET_FORMAT.
    format: Format,
    pixel_format: PixelFormat,
    fps: (u64, u64),
    color: ColorInfo,
    /// Pixel repetition factor N (1: none); `format` is the wire's size.
    repetition: u32,
}

/// The source's own timing behind `v`, a report with pixel repetition: the
/// horizontal values and the clock divided by the factor.
fn native(v: &bridge::Video) -> bridge::Video {
    let n = v.pixel_repetition.max(1);
    bridge::Video {
        width: v.width / n,
        pixel_clock: v.pixel_clock / u64::from(n),
        h_total: v.h_total / n,
        h_front_porch: v.h_front_porch / n,
        h_sync: v.h_sync / n,
        h_back_porch: v.h_back_porch / n,
        ..v.clone()
    }
}

/// The receiver's memory format for what the bridge sends.
fn capture_format(video: &bridge::Video) -> Option<(u32, PixelFormat)> {
    Some(match (video.data_type, video.encoding.as_str()) {
        // RGB888 carrier: B,G,R bytes keep the VICAP's native order (DRM
        // RGB888); YCbCr 4:4:4 travels on the same carrier.
        (dt::RGB888, "yuv444") => (fourcc::YUV24, PixelFormat::YUV444),
        (dt::RGB888, "rgb") => (fourcc::BGR24, PixelFormat::RGB888),
        (dt::YUV422_8, "yuv422") => (fourcc::NV16, PixelFormat::NV16),
        (dt::YUV420_8_LEGACY, "yuv420") => (fourcc::NV12, PixelFormat::NV12),
        _ => return None,
    })
}

/// The session for the bridge's current report, or why there is none
/// (`Ok(None)`: no signal).
fn plan(state: &bridge::State, caps: &Caps) -> eyre::Result<Option<Plan>> {
    let v = &state.video;
    if !state.present || !v.present {
        return Ok(None);
    }
    eyre::ensure!(!v.interlaced, "interlaced input is unsupported");
    eyre::ensure!(
        v.width > 0 && v.height > 0 && v.h_total > 0 && v.v_total > 0 && v.pixel_clock > 0,
        "incomplete video report {v:?}"
    );
    eyre::ensure!(v.lane_rate > 0, "no lane rate in the video report");
    let repetition = v.pixel_repetition.max(1);
    eyre::ensure!(
        repetition <= 10 && v.width / repetition > 0,
        "pixel repetition {repetition} of a {} wide picture",
        v.width
    );
    let (fourcc, pixel_format) = capture_format(v).ok_or_else(|| {
        eyre::eyre!(
            "unsupported HD Video payload {} on CSI-2 data type {:#x}",
            v.encoding,
            v.data_type
        )
    })?;
    eyre::ensure!(
        caps.supports(fourcc, v.data_type),
        "the receiver cannot store data type {:#x} as {}",
        v.data_type,
        fourcc::name(fourcc)
    );
    let fps = (v.pixel_clock, u64::from(v.h_total) * u64::from(v.v_total));
    let mut format = Format::new(
        v.width,
        v.height,
        fourcc,
        v.data_type,
        v.lane_rate,
        PROGRESS_STEP,
    );
    format.lanes = v.lanes;
    format.virtual_channel = v.virtual_channel;
    if let (Ok(num), Ok(den)) = (u32::try_from(fps.0), u32::try_from(fps.1)) {
        (format.fps_num, format.fps_den) = (num, den);
    }
    Ok(Some(Plan {
        instance: state.instance,
        sequence: v.sequence,
        format,
        pixel_format,
        fps,
        color: decode_color(v.quantization, v.colorspace, pixel_format.is_rgb())?,
        repetition,
    }))
}

/// SDR colorimetry supported by the encoder and preview (V4L2 quantization
/// and colorspace values, as the bridge reports them). Refuse HDR and
/// constant-luminance 2020 rather than silently labelling them as SDR NCL.
fn decode_color(range: u32, space: u32, rgb: bool) -> eyre::Result<ColorInfo> {
    let space = match space {
        0 | 3 => ColorSpace::Bt709,
        1 => ColorSpace::Bt601_525,
        6 => ColorSpace::Bt601_625,
        10 => ColorSpace::Bt2020Ncl,
        _ => {
            eyre::bail!("unsupported color space {space}");
        }
    };
    let range = match range {
        0 if rgb => ColorRange::Full,
        0 | 2 => ColorRange::Limited,
        1 => ColorRange::Full,
        _ => {
            eyre::bail!("unsupported quantization {range}");
        }
    };
    Ok(ColorInfo { range, space })
}

fn ready_state(v: &bridge::Video, fps: (u64, u64)) -> proto::VideoInputState {
    let encoding = match v.encoding.as_str() {
        "rgb" => proto::VideoSourceEncoding::Rgb,
        "yuv444" => proto::VideoSourceEncoding::Yuv444,
        "yuv422" => proto::VideoSourceEncoding::Yuv422,
        "yuv420" => proto::VideoSourceEncoding::Yuv420,
        _ => proto::VideoSourceEncoding::Unspecified,
    };
    let range = match v.quantization {
        1 => proto::VideoSourceRange::Full,
        2 => proto::VideoSourceRange::Limited,
        _ => proto::VideoSourceRange::Unspecified,
    };
    let space = match v.colorspace {
        1 => proto::VideoSourceColorSpace::Bt601525,
        6 => proto::VideoSourceColorSpace::Bt601625,
        3 => proto::VideoSourceColorSpace::Bt709,
        10 => proto::VideoSourceColorSpace::Bt2020Ncl,
        _ => proto::VideoSourceColorSpace::Unspecified,
    };
    proto::VideoInputState {
        ready: true,
        error: proto::VideoInputError::None as i32,
        width: v.width,
        height: v.height,
        frames_per_second: fps.0 as f64 / fps.1 as f64,
        timings: Some(proto::VideoSourceTimings {
            pixel_clock_hz: v.pixel_clock,
            horizontal_active: v.width,
            horizontal_total: v.h_total,
            horizontal_front_porch: v.h_front_porch,
            horizontal_sync_width: v.h_sync,
            horizontal_back_porch: v.h_back_porch,
            vertical_active: v.height,
            vertical_total: v.v_total,
            vertical_front_porch: v.v_front_porch,
            vertical_sync_width: v.v_sync,
            vertical_back_porch: v.v_back_porch,
            horizontal_sync_positive: v.h_sync_positive,
            vertical_sync_positive: v.v_sync_positive,
            interlaced: v.interlaced,
            frame_rate_numerator: fps.0,
            frame_rate_denominator: fps.1,
        }),
        color: Some(proto::VideoSourceColor {
            encoding: encoding as i32,
            bits_per_component: 8,
            range: range as i32,
            space: space as i32,
        }),
        // Filled in by with_status.
        ..Default::default()
    }
}

// `HDMI_CSI_*` values the bridge reports.
const RX_WAIT_CLOCK: u32 = 4;
const RX_LOCKED: u32 = 8;
const ERR_CLOCK_LOST: u32 = 1;
const ERR_BAD_TIMING: u32 = 6;
const ERR_FORMAT: u32 = 7;

/// Why an input is not ready. `published` says whether the bridge reports
/// video the server could not use.
fn input_error(s: &bridge::Status, published: bool) -> proto::VideoInputError {
    use proto::VideoInputError as E;
    if published {
        return E::OutOfRange;
    }
    match s.stage {
        RX_LOCKED
            if s.failure_count > 0 && matches!(s.last_failure, ERR_BAD_TIMING | ERR_FORMAT) =>
        {
            E::OutOfRange
        }
        // A link clock arrived: something is sending, but it does not lock.
        stage if stage > RX_WAIT_CLOCK => E::NoLock,
        // Each retry passes through here; only a lost clock means the source
        // stopped sending.
        RX_WAIT_CLOCK if s.failure_count > 0 && s.last_failure != ERR_CLOCK_LOST => E::NoLock,
        _ => E::NoSignal,
    }
}

/// Add the bridge's progress, which it reports in the proto's terms.
fn with_status(state: proto::VideoInputState, s: &bridge::Status) -> proto::VideoInputState {
    proto::VideoInputState {
        stage: s.stage as i32,
        last_failure: s.last_failure as i32,
        failure_count: s.failure_count,
        ..state
    }
}

fn not_ready_state(error: proto::VideoInputError) -> proto::VideoInputState {
    proto::VideoInputState {
        ready: false,
        error: error as i32,
        ..Default::default()
    }
}

fn input_state_of(
    state: &bridge::State,
    plan: &eyre::Result<Option<Plan>>,
) -> proto::VideoInputState {
    let base = match plan {
        Ok(Some(p)) if p.repetition == 1 => ready_state(&state.video, p.fps),
        // The frame rate is the wire's (exact); the sizes the source's.
        Ok(Some(p)) => ready_state(&native(&state.video), p.fps),
        _ => {
            let published = state.present && state.video.present;
            not_ready_state(input_error(&state.status, published))
        }
    };
    proto::VideoInputState {
        audio_sample_rate_hz: if state.audio.present {
            state.audio.sample_rate
        } else {
            0
        },
        ..with_status(base, &state.status)
    }
}

fn publish_state(bus: &Bus, state: proto::VideoInputState) {
    let changed = INPUT_STATE.send_if_modified(|current| {
        if *current == state {
            return false;
        }
        *current = state.clone();
        true
    });
    if changed {
        bus.property(proto::property::Prop::VideoInputState(state));
    }
}

// ---- The source task -------------------------------------------------------

struct Source {
    vicap: AsyncFd<Vicap>,
    consumers: Vec<Box<dyn FrameConsumer>>,
    attach_rx: mpsc::Receiver<Box<dyn FrameConsumer>>,
    bridge_rx: watch::Receiver<bridge::State>,
    release_tx: mpsc::UnboundedSender<(u32, u32)>,
    release_rx: mpsc::UnboundedReceiver<(u32, u32)>,
    /// Successful STARTs since the device was opened = the driver's
    /// generation of the running stream.
    starts: u32,
}

pub async fn run(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
    let attach_rx = ATTACH_RX
        .lock()
        .unwrap()
        .take()
        .ok_or_else(|| eyre::eyre!("video::source::init not called"))?;

    let vicap =
        Vicap::open().wrap_err_with(|| format!("failed to open {}", leafkvm_vicap::DEVICE))?;
    let caps = vicap.caps().wrap_err("rk-vicap GET_CAPS")?;
    info!(
        "capture receiver: {} lanes, {}..{} Mbit/s per lane, {} formats",
        caps.lanes,
        caps.min_lane_rate / 1_000_000,
        caps.max_lane_rate / 1_000_000,
        caps.num_formats
    );
    bridge::set_receiver(caps.lanes, caps.max_lane_rate);
    // A bridge that outlived an earlier server may still send the stream
    // that one acknowledged: stop it, the receiver starts first.
    if let Err(e) = bridge::set_streaming(false, 0).await {
        debug!("bridge SetStreaming(false) at start: {e:?}");
    }

    let (release_tx, release_rx) = mpsc::unbounded_channel();
    let mut src = Source {
        vicap: AsyncFd::new(vicap)?,
        consumers: Vec::new(),
        attach_rx,
        bridge_rx: bridge::subscribe(),
        release_tx,
        release_rx,
        starts: 0,
    };
    // After a failed session or a stale report: no new session before this
    // (or the next bridge change).
    let mut hold_off: Option<Instant> = None;
    let mut last_plan: Option<(u64, u32)> = None;

    loop {
        let state = src.bridge_rx.borrow_and_update().clone();
        let plan = plan(&state, &caps);
        match &plan {
            Ok(Some(p)) if last_plan != Some((p.instance, p.sequence)) => {
                info!(
                    "video input (bridge report {}): {}x{} {} fps={}/{} color={:?}, {} lanes at {} Mbit/s{}",
                    p.sequence,
                    p.format.width,
                    p.format.height,
                    p.pixel_format,
                    p.fps.0,
                    p.fps.1,
                    p.color,
                    state.video.lanes,
                    state.video.lane_rate / 1_000_000,
                    if p.repetition > 1 {
                        format!(
                            ", pixel repetition {}: {}x{} to the consumers",
                            p.repetition,
                            p.format.width / p.repetition,
                            p.format.height
                        )
                    } else {
                        String::new()
                    }
                );
                last_plan = Some((p.instance, p.sequence));
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => {
                let new = input_state_of(&state, &plan);
                // While the bridge retries, every stage change wakes this
                // loop; only a new kind of error is worth a line.
                let why = match &plan {
                    Err(e) => format!("{e:#}"),
                    _ => "no signal".into(),
                };
                if input_state().error != new.error {
                    info!("video input not ready ({:?}): {why}", new.error());
                } else {
                    debug!("video input not ready ({:?}): {why}", new.error());
                }
                last_plan = None;
            }
        }
        publish_state(&bus, input_state_of(&state, &plan));

        let plan = match plan {
            Ok(Some(p)) if !src.consumers.is_empty() && hold_off.is_none() => p,
            _ => {
                // Idle until the bridge changes. Consumers may still attach
                // (encoder/preview wait for signal; screenshot checks
                // input_state first). Any wakeup loops back to re-plan.
                let until = hold_off.map(tokio::time::Instant::from_std);
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    changed = src.bridge_rx.changed() => {
                        changed?;
                        hold_off = None;
                    }
                    Some(consumer) = src.attach_rx.recv() => {
                        info!("video consumer {:?} attached", consumer.label());
                        src.consumers.push(consumer);
                    }
                    _ = async { tokio::time::sleep_until(until.unwrap()).await }, if until.is_some() => {
                        hold_off = None;
                    }
                    // Holds of an ended session.
                    Some(_) = src.release_rx.recv() => {}
                }
                continue;
            }
        };

        let end = src.session(&bus, &plan, &shutdown).await;
        for consumer in &mut src.consumers {
            consumer.stop();
        }
        match end {
            Ok(SessionEnd::Shutdown) => break,
            Ok(SessionEnd::SourceEvent) => debug!("capture restarting on a bridge change"),
            Ok(SessionEnd::Idle) => debug!("capture stopped: no consumers left"),
            Ok(SessionEnd::Stale) => {
                debug!(
                    "bridge report {} is stale; waiting for the next",
                    plan.sequence
                );
                hold_off = Some(Instant::now() + RETRY);
            }
            Err(e) => {
                // The source may be mid-change; requery and retry — repeated
                // failures back off, while bridge changes wake us at once.
                warn!("capture session failed: {e:#}");
                hold_off = Some(Instant::now() + RETRY);
            }
        }
    }
    Ok(())
}

enum SessionEnd {
    /// A new report or a new bridge instance.
    SourceEvent,
    /// The report was replaced before it could be acknowledged.
    Stale,
    Idle,
    Shutdown,
}

struct Slot {
    buf: DmaBuffer,
    /// With the receiver (queued, or its frame not ended yet).
    queued: Cell<bool>,
    /// A record of the buffer's current frame was delivered.
    started: Cell<bool>,
    holds: Cell<u32>,
}

impl Source {
    /// One capture session for `plan`: the receiver set up, started and
    /// acknowledged, frames delivered until the bridge changes, the
    /// consumers leave, or shutdown. Tears the receiver down again.
    async fn session(
        &mut self,
        bus: &Bus,
        plan: &Plan,
        shutdown: &CancellationToken,
    ) -> eyre::Result<SessionEnd> {
        let mut format = plan.format;
        self.vicap
            .get_ref()
            .set_format(&mut format)
            .wrap_err_with(|| format!("rk-vicap SET_FORMAT {format:?}"))?;
        eyre::ensure!(
            format.planes == 1 || format.uv_offset == format.stride * format.height,
            "unexpected plane layout {format:?}"
        );
        let mut slots: Vec<Slot> = Vec::new();
        let result = self
            .run_session(bus, plan, &format, &mut slots, shutdown)
            .await;
        // The transmitter stops before the receiver. Unneeded but harmless
        // after a bridge change.
        if matches!(result, Ok(SessionEnd::Idle | SessionEnd::Shutdown) | Err(_)) {
            if let Err(e) = bridge::set_streaming(false, 0).await {
                debug!("bridge SetStreaming(false): {e:?}");
            }
        }
        // STOP returns every buffer and drops pending records.
        let vicap = self.vicap.get_ref();
        if let Err(e) = vicap.stop() {
            warn!("rk-vicap STOP: {e}");
        }
        for i in 0..slots.len() {
            if let Err(e) = vicap.remove_buffer(i as u32) {
                warn!("rk-vicap BUF_DEL {i}: {e}");
            }
        }
        result
    }

    async fn run_session(
        &mut self,
        bus: &Bus,
        plan: &Plan,
        format: &Format,
        slots: &mut Vec<Slot>,
        shutdown: &CancellationToken,
    ) -> eyre::Result<SessionEnd> {
        let mut params = SourceParams {
            width: format.width,
            height: format.height,
            stride: format.stride,
            format: plan.pixel_format,
            fps: plan.fps,
            color: plan.color,
        };
        let mut repeat = None;
        if plan.repetition > 1 {
            let r = Repeat::new(format, &params, plan.repetition)?;
            params = *r.params();
            repeat = Some(r);
        }
        for i in 0..BUF_COUNT {
            let buf = DmaBuffer::new(format.size as usize)
                .map_err(|e| eyre::eyre!("capture buffer allocation: {e}"))?;
            self.vicap
                .get_ref()
                .add_buffer(i, buf.as_fd())
                .wrap_err("rk-vicap BUF_ADD")?;
            slots.push(Slot {
                buf,
                queued: Cell::new(false),
                started: Cell::new(false),
                holds: Cell::new(0),
            });
        }
        debug!(
            "capture session: {}x{} format={} stride={} size={} color={:?} consumers={:?} (capture {}x{} stride {})",
            params.width,
            params.height,
            params.format,
            params.stride,
            format.size,
            params.color,
            self.consumers.iter().map(|c| c.label()).collect::<Vec<_>>(),
            format.width,
            format.height,
            format.stride
        );
        start_retain(&mut self.consumers, &params);
        if self.consumers.is_empty() {
            return Ok(SessionEnd::Idle);
        }
        for (i, slot) in slots.iter().enumerate() {
            self.vicap.get_ref().queue(i as u32)?;
            slot.queued.set(true);
        }
        self.vicap.get_ref().start().wrap_err("rk-vicap START")?;
        self.starts += 1;
        let session = self.starts;
        match bridge::set_streaming(true, plan.sequence).await {
            Ok(()) => {}
            Err(StreamingError::Stale) => return Ok(SessionEnd::Stale),
            Err(StreamingError::Failed(e)) => {
                return Err(e).wrap_err_with(|| format!("bridge SetStreaming({})", plan.sequence))
            }
        }

        let mut records: Vec<Record> = Vec::with_capacity(32);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => return Ok(SessionEnd::Shutdown),
                ready = self.vicap.readable() => {
                    let mut guard = ready?;
                    records.clear();
                    let read = guard.get_inner().read_records(&mut records);
                    // read_records drains the queue; a later record is a new
                    // readiness event.
                    guard.clear_ready();
                    match read {
                        Ok(_) => {}
                        Err(e) if e.raw_os_error() == Some(libc::EPIPE) => {
                            return Err(eyre::eyre!("the receiver stopped streaming"));
                        }
                        Err(e) => return Err(e).wrap_err("rk-vicap read"),
                    }
                    for r in &records {
                        self.on_record(&params, slots, session, r, repeat.as_mut())?;
                    }
                    if self.consumers.is_empty() {
                        return Ok(SessionEnd::Idle);
                    }
                }
                Some((s, index)) = self.release_rx.recv() => {
                    if s == session {
                        if let Some(slot) = slots.get(index as usize) {
                            slot.holds.set(slot.holds.get().saturating_sub(1));
                            self.requeue(slots, index as usize)?;
                        } else if let Some(repeat) = &repeat {
                            repeat.release(index);
                        }
                    }
                }
                changed = self.bridge_rx.changed() => {
                    changed?;
                    let state = self.bridge_rx.borrow_and_update().clone();
                    if state.instance != plan.instance
                        || !state.present
                        || state.video.sequence != plan.sequence
                    {
                        return Ok(SessionEnd::SourceEvent);
                    }
                    // Audio or status only.
                    publish_state(bus, input_state_of(&state, &Ok(Some(plan.clone()))));
                }
                Some(consumer) = self.attach_rx.recv() => {
                    let mut fresh = vec![consumer];
                    start_retain(&mut fresh, &params);
                    if let Some(consumer) = fresh.pop() {
                        info!("video consumer {:?} joined running capture", consumer.label());
                        self.consumers.push(consumer);
                    }
                }
            }
        }
    }

    fn on_record(
        &mut self,
        params: &SourceParams,
        slots: &[Slot],
        session: u32,
        r: &Record,
        repeat: Option<&mut Repeat>,
    ) -> eyre::Result<()> {
        let i = r.index as usize;
        let Some(slot) = slots.get(i).filter(|s| s.queued.get()) else {
            warn!("capture record for a buffer not with the receiver: {r:?}");
            return Ok(());
        };
        if r.generation != session {
            warn!("capture record of an earlier stream: {r:?}");
            return Ok(());
        }
        let first = !slot.started.replace(true);
        let terminal = r.is_terminal();
        if terminal {
            slot.queued.set(false);
            slot.started.set(false);
        }
        let mut frame = Frame {
            fd: slot.buf.as_fd(),
            len: slot.buf.size(),
            ts_us: (r.ts_start / 1000) as i64,
            event_us: (r.ts / 1000) as i64,
            seq: r.sequence,
            rows: r.rows,
            hold: HoldSource {
                count: &slot.holds,
                session,
                index: r.index,
                release: &self.release_tx,
            },
        };
        // Pixel repetition only (None for the whole session otherwise): the
        // record's rows shrunk into an output buffer, which then stands in
        // for the capture buffer. Nobody holds the capture buffer, so it
        // goes back to the receiver as soon as its frame ends.
        if let Some(repeat) = repeat {
            let Some((o, rows)) = repeat
                .translate(i, &slot.buf, r)
                .wrap_err("pixel repetition: RGA shrink")?
            else {
                if terminal {
                    self.requeue(slots, i)?;
                }
                return Ok(());
            };
            let out = repeat.slot(o);
            frame.fd = out.buf.as_fd();
            frame.len = out.buf.size();
            frame.rows = rows;
            frame.hold = HoldSource {
                count: &out.holds,
                session,
                index: repeat::INDEX_BASE + o as u32,
                release: &self.release_tx,
            };
        }
        match r.kind() {
            RecordKind::Capturing => {
                deliver(&mut self.consumers, |c| c.progress(params, &frame));
            }
            RecordKind::Done => {
                deliver(&mut self.consumers, |c| c.frame(params, &frame));
            }
            RecordKind::Aborted => {
                debug!(
                    "capture aborted: buffer {} seq {} rows {} flags {:#x}",
                    r.index, r.sequence, r.rows, r.flags
                );
                if !first {
                    for consumer in &mut self.consumers {
                        consumer.aborted(&frame);
                    }
                }
            }
            RecordKind::Unknown(kind) => warn!("unknown capture record kind {kind}"),
        }
        if terminal {
            self.requeue(slots, i)?;
        }
        Ok(())
    }

    fn requeue(&self, slots: &[Slot], i: usize) -> eyre::Result<()> {
        let slot = &slots[i];
        if slot.queued.get() || slot.holds.get() > 0 {
            return Ok(());
        }
        self.vicap
            .get_ref()
            .queue(i as u32)
            .wrap_err("rk-vicap QUEUE")?;
        slot.queued.set(true);
        Ok(())
    }
}

fn start_retain(consumers: &mut Vec<Box<dyn FrameConsumer>>, params: &SourceParams) {
    consumers.retain_mut(|consumer| match consumer.start(params) {
        Ok(()) => true,
        Err(e) => {
            warn!(
                "video consumer {:?} failed to start: {e:#}",
                consumer.label()
            );
            consumer.stop();
            false
        }
    });
}

fn deliver(
    consumers: &mut Vec<Box<dyn FrameConsumer>>,
    mut call: impl FnMut(&mut dyn FrameConsumer) -> Verdict,
) {
    consumers.retain_mut(|consumer| match call(consumer.as_mut()) {
        Verdict::Continue => true,
        Verdict::Detach => {
            info!("video consumer {:?} detached", consumer.label());
            consumer.stop();
            false
        }
    });
}
