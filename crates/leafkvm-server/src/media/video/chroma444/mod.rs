// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! One progressive double-width NV12 carrier for 4:4:4 video.
//! The left half stores Y and averaged chroma; the right stores Haar detail.
//! A worker packs only captured rows, ends CPU access, then publishes those
//! rows to VEPU. Capture holds survive until packing ends; carrier buffers
//! remain reserved until the encoder returns their terminal record.

mod roi;
pub(super) mod split;
pub(super) use roi::configure as configure_roi;

use std::collections::HashMap;
use std::os::fd::{AsRawFd as _, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Condvar, Mutex};

use color_eyre::eyre::{self, WrapErr as _};
use leafkvm_common::pixel_format::PixelFormat;
use rk_dma_buf_mem::{DmaBuffer, MappedDmaBuffer};
use rk_kmpp::types::FrameFormat;
use rk_kmpp::venc::{FrameDesc, InputMode};
use tracing::{info, warn};

use super::encoder::Channel;
use super::source::{BufferHold, Frame, SourceParams};
use leafkvm_common::{ColorInfo, ColorRange, ColorSpace};
use split::InFormat;

// Source-pixel budget covering 1080p65 and 1920x1200p61 (140.544 Mpix/s) with encoder headroom.
const MAX_PIXEL_RATE: u64 = 141_000_000;
const SETS: usize = 3;

/// The split's view of a capture format (PixelFormat is in DRM notation,
/// the split names byte order); None = not a 4:4:4 format.
fn input_format(format: PixelFormat) -> Option<InFormat> {
    match format {
        PixelFormat::RGB888 => Some(InFormat::Bgr24), // V4L2 BGR3
        PixelFormat::BGR888 => Some(InFormat::Rgb24), // V4L2 RGB3
        PixelFormat::YUV444 => Some(InFormat::Yuv24), // V4L2 YUV3
        _ => None,
    }
}

/// Whether this capture session can run Chroma444: a 4:4:4 source (HDMI RGB
/// or YCbCr 4:4:4), at most 141 million source pixels per second, and a
/// width the NV12 outputs can use as their stride unpadded.
pub(super) fn eligible(params: &SourceParams) -> bool {
    let rate =
        u64::from(params.width) * u64::from(params.height) * params.fps.0 / params.fps.1.max(1);
    input_format(params.format).is_some()
        && params.width % 16 == 0
        && params.height >= 2
        && params.width >= 16
        // Keep the double-width carrier within the 4K width envelope.
        && params.width <= 2048
        && params.height % 2 == 0
        && rate <= MAX_PIXEL_RATE
}

/// Colorimetry of the carrier VUI. RGB is
/// converted BT.709 full range by the split; YCbCr passes through as
/// captured.
pub(super) fn output_color(params: &SourceParams) -> ColorInfo {
    match params.format {
        PixelFormat::YUV444 => params.color,
        _ => ColorInfo {
            range: ColorRange::Full,
            space: ColorSpace::Bt709,
        },
    }
}

pub(super) const OUTPUT_FORMAT: FrameFormat = FrameFormat::Yuv420Sp;

/// Packet `dts` of a Chroma444 frame: the source sequence number with the
/// output set in the low bits, so the drain can release the set.
pub(super) fn tag_dts(seq: u32, set: usize) -> i64 {
    (i64::from(seq) << 2) | set as i64
}

/// Inverse of [`tag_dts`]: (source sequence, output set).
pub(super) fn untag_dts(dts: i64) -> (u64, usize) {
    let dts = dts.max(0) as u64;
    (dts >> 2, (dts & 3) as usize)
}

/// Carrier buffers remain owned by the encoder until a terminal record.
pub(super) type SetBusy = [AtomicBool; SETS];

pub(super) fn release_set(busy: &SetBusy, set: usize) {
    if let Some(buffer) = busy.get(set) {
        buffer.store(false, Ordering::Release);
    }
}

#[derive(Default)]
struct Progress {
    rows: u32,
    done: bool,
    aborted: bool,
}

#[derive(Default)]
struct Ready {
    state: Mutex<Progress>,
    wake: Condvar,
}

struct Job {
    map: Arc<MappedDmaBuffer>,
    _hold: BufferHold,
    seq: u32,
    ts_us: i64,
    idr: bool,
    ready: Arc<Ready>,
}

pub(super) struct Engine {
    jobs: Option<SyncSender<Job>>,
    worker: Option<std::thread::JoinHandle<()>>,
    maps: HashMap<RawFd, Arc<MappedDmaBuffer>>,
    active: Option<(u32, Arc<Ready>)>,
}

impl Engine {
    pub fn new(
        params: &SourceParams,
        venc: Arc<Channel>,
        busy: Arc<SetBusy>,
    ) -> eyre::Result<Self> {
        let fmt = input_format(params.format).ok_or_else(|| eyre::eyre!("invalid 444 format"))?;
        let (w, h) = (params.width as usize, params.height as usize);
        let sets = (0..SETS)
            .map(|_| DmaBuffer::new(split::nv12_size(2 * w, h)))
            .collect::<Result<Vec<_>, _>>()?;
        let (tx, rx) = mpsc::sync_channel::<Job>(1);
        let stride = params.stride as usize;
        let packer = split::ParallelPacker::new(w).wrap_err("spawn Chroma444 compute workers")?;
        let handle = std::thread::Builder::new()
            .name("chroma444-pack".into())
            .spawn(move || {
                let mut worker = Worker {
                    fmt,
                    w,
                    h,
                    stride,
                    packer,
                    sets,
                    busy,
                    venc,
                };
                while let Ok(job) = rx.recv() {
                    if let Err(e) = worker.frame(job) {
                        warn!("Chroma444 packing: {e:#}");
                    }
                }
            })
            .wrap_err("spawn Chroma444 worker")?;
        info!("Chroma444 carrier: {}x{h}, two packing workers", 2 * w);
        Ok(Self {
            jobs: Some(tx),
            worker: Some(handle),
            maps: HashMap::new(),
            active: None,
        })
    }

    /// First callback admits a frame; subsequent callbacks coalesce readiness.
    /// One next capture may wait while the worker finishes the previous tail.
    /// The bounded channel drops further frames rather than accumulating latency.
    pub fn submit(&mut self, frame: &Frame<'_>, idr: bool, done: bool) -> bool {
        if self
            .active
            .as_ref()
            .is_some_and(|(seq, _)| *seq != frame.seq)
        {
            self.cancel();
        }
        if self.active.is_none() {
            let map = match self.maps.entry(frame.fd.as_raw_fd()) {
                std::collections::hash_map::Entry::Occupied(e) => e.get().clone(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    match MappedDmaBuffer::map_read_only(frame.fd, frame.len) {
                        Ok(map) => e.insert(Arc::new(map)).clone(),
                        Err(e) => {
                            warn!("Chroma444 map: {e}");
                            return false;
                        }
                    }
                }
            };
            let ready = Arc::new(Ready::default());
            let job = Job {
                map,
                _hold: frame.hold(),
                seq: frame.seq,
                ts_us: frame.ts_us,
                idr,
                ready: ready.clone(),
            };
            if self.jobs.as_ref().unwrap().try_send(job).is_err() {
                return false;
            }
            self.active = Some((frame.seq, ready));
        }
        let ready = &self.active.as_ref().unwrap().1;
        {
            let mut state = ready.state.lock().unwrap();
            state.rows = state.rows.max(frame.rows);
            state.done |= done;
        }
        ready.wake.notify_one();
        // Keep the final handle until the next admission/teardown so teardown
        // can cancel even a terminal update not yet consumed by the worker.
        true
    }

    pub fn aborted(&mut self, seq: u32) {
        if self.active.as_ref().is_some_and(|(s, _)| *s == seq) {
            self.cancel();
        }
    }

    fn cancel(&mut self) {
        if let Some((_, ready)) = self.active.take() {
            let mut state = ready.state.lock().unwrap();
            if !state.done {
                state.aborted = true;
            }
            ready.wake.notify_one();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.cancel();
        self.jobs = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Worker {
    fmt: InFormat,
    w: usize,
    h: usize,
    stride: usize,
    packer: split::ParallelPacker,
    sets: Vec<DmaBuffer>,
    busy: Arc<SetBusy>,
    venc: Arc<Channel>,
}

impl Worker {
    fn frame(&mut self, job: Job) -> eyre::Result<()> {
        // Never reclaim by elapsed time: a late device read could corrupt a
        // newer frame. Only terminal records release a carrier.
        let Some(set) = (0..SETS).find(|&s| {
            self.busy[s]
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        }) else {
            if job.idr {
                super::encoder::request_packed_keyframe();
            }
            return Ok(());
        };
        let dts = tag_dts(job.seq, set);
        let mut submitted = false;
        let result = self.pack(&job, set, dts, &mut submitted);
        if !matches!(result, Ok(true)) {
            if job.idr || result.is_err() {
                super::encoder::request_packed_keyframe();
            }
            if submitted {
                // Device ownership ends only at the terminal record.
                let _ = self.venc.get_ref().abort(dts);
            } else {
                release_set(&self.busy, set);
            }
        }
        result.map(|_| ())
    }

    /// Ok(true): the whole frame went to the encoder. Ok(false): the capture
    /// was aborted or ended short. The caller cleans up after anything else
    /// than Ok(true).
    fn pack(
        &mut self,
        job: &Job,
        set: usize,
        dts: i64,
        submitted: &mut bool,
    ) -> eyre::Result<bool> {
        eyre::ensure!(
            job.map.size() >= self.stride * (self.h - 1) + 3 * self.w,
            "short capture buffer"
        );
        let mut rows = 0;
        loop {
            let mut state = job.ready.state.lock().unwrap();
            while !state.aborted && !state.done && (state.rows as usize & !1) <= rows {
                state = job.ready.wake.wait(state).unwrap();
            }
            let (ready, done, aborted) = (
                (state.rows as usize).min(self.h) & !1,
                state.done,
                state.aborted,
            );
            drop(state);
            if aborted {
                return Ok(false);
            }
            if ready > rows {
                {
                    let source = job
                        .map
                        .read_ranges([rows * self.stride..(ready - 1) * self.stride + 3 * self.w]);
                    let [data] = source.slices();
                    let out_stride = 2 * self.w;
                    let uv_base = out_stride * self.h;
                    let mut output = self.sets[set].write_ranges([
                        rows * out_stride..ready * out_stride,
                        uv_base + rows / 2 * out_stride..uv_base + ready / 2 * out_stride,
                    ]);
                    let src = split::Src {
                        data,
                        fmt: self.fmt,
                        w: self.w,
                        h: ready - rows,
                        stride: self.stride,
                    };
                    let [y, uv] = output.slices();
                    self.packer.pack_band(&src, y, uv);
                } // END flushes the written rows before publishing readiness.
                rows = ready;
            }
            if *submitted {
                self.venc
                    .get_ref()
                    .progress(dts, rows as u32)
                    .wrap_err("Chroma444 progress")?;
            } else if rows > 0 {
                if job.idr {
                    self.venc.get_ref().request_idr()?;
                }
                let mut desc = FrameDesc::new(
                    (2 * self.w) as u32,
                    self.h as u32,
                    (2 * self.w) as u32,
                    self.h as u32,
                    OUTPUT_FORMAT,
                    self.sets[set].as_raw_fd(),
                );
                desc.pts = job.ts_us;
                desc.dts = dts;
                desc.input = InputMode::Progressive {
                    ready_rows: rows as u32,
                };
                self.venc.get_ref().put_frame(&desc)?;
                *submitted = true;
            }
            if done {
                if rows != self.h {
                    return Ok(false);
                }
                self.venc
                    .get_ref()
                    .complete(dts)
                    .wrap_err("Chroma444 complete")?;
                return Ok(true);
            }
        }
    }
}
