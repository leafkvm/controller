// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Soak test: rk-vicap progressive capture -> KMPP progressive encoder input,
//! the pipeline the server will run, in one single-threaded poll loop, with
//! the stream negotiated with the bridge daemon over D-Bus (hd2csi built with
//! the `dbus` feature, `org.leafkvm.Bridge`).
//!
//! ```text
//! vicap_soak --edid FILE [--secs N] [--codec h264|h265] [--bufs N] [--step ROWS]
//!            [--bps N] [--out DIR] [--seg-every S] [--seg-secs S] [--report S] [--rt]
//! ```
//!
//! Negotiation (prototype of the server's): whenever the bridge (re)appears
//! on the bus it gets the EDID and the receiver configuration (lanes, maximum
//! lane rate from GET_CAPS). For each `Video` report that is present: STOP,
//! SET_FORMAT from the report, buffers, START, then `SetStreaming(true, seq)`
//! (the receiver is up before the transmitter starts). A new report or a new
//! bridge instance ends the generation; the bridge stops its output by itself
//! until a report is acknowledged again.
//!
//! Flow per capture generation (one START): the first CAPTURING record of a
//! buffer submits it as a progressive frame (`dts` = own counter), later ones
//! advance it, DONE completes it, ABORTED aborts it. A buffer is requeued once
//! its capture record was terminal and its encoder record was read. A report
//! change aborts everything, tears down the encoder channel and the buffers,
//! and starts again with the new report.
//!
//! Checked invariants (each failure is printed and counted as a violation;
//! the exit status is 1 if there was any):
//! * exactly one encoder record per submitted frame, none for unknown dts;
//! * no ENCODED record for a frame whose capture was aborted or not finished;
//! * every submitted frame gets its record within 1 s of its capture end;
//! * records belong to the current generation; buffers come back.
//!
//! Output in `--out` (default /tmp/soak): `seg-<n>.<h264|h265>`, a few seconds
//! of stream starting at an IDR, at every (re)start and every `--seg-every` s,
//! and `seg-<n>.raw`, the captured buffer of one frame of that segment
//! (its index is in the log line), for a PSNR check on the host.

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dbus::arg::{prop_cast, PropMap};
use dbus::blocking::stdintf::org_freedesktop_dbus::Properties as _;
use dbus::blocking::{Connection, Proxy};
use leafkvm_vicap::{dt, fourcc, Caps, Format, Record, RecordKind, Vicap};
use rk_dma_buf_mem::DmaBuffer;
use rk_kmpp::types::{Coding, FrameFormat, HeaderMode, RcMode};
use rk_kmpp::venc::{FrameDesc, InputMode, InputStatus, Venc, VencInit};
use rk_kmpp::Kmpp;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

// ---- options -----------------------------------------------------------------

struct Opts {
    edid: String,
    secs: u64,
    codec: Coding,
    bufs: u32,
    step: u32,
    bps: i32,
    out: String,
    seg_every: u64,
    seg_secs: u64,
    report: u64,
    rt: bool,
}

fn parse_opts() -> Opts {
    let mut o = Opts {
        edid: String::new(),
        secs: 3600,
        codec: Coding::Hevc,
        bufs: 5,
        step: 64,
        bps: 8_000_000,
        out: "/tmp/soak".into(),
        seg_every: 900,
        seg_secs: 4,
        report: 60,
        rt: false,
    };
    let mut a = std::env::args().skip(1);
    while let Some(k) = a.next() {
        let mut v = || a.next().unwrap_or_else(|| panic!("{k} needs a value"));
        match k.as_str() {
            "--edid" => o.edid = v(),
            "--secs" => o.secs = v().parse().unwrap(),
            "--codec" => {
                o.codec = match v().as_str() {
                    "h264" => Coding::Avc,
                    "h265" => Coding::Hevc,
                    c => panic!("codec {c}"),
                }
            }
            "--bufs" => o.bufs = v().parse().unwrap(),
            "--step" => o.step = v().parse().unwrap(),
            "--bps" => o.bps = v().parse().unwrap(),
            "--out" => o.out = v(),
            "--seg-every" => o.seg_every = v().parse().unwrap(),
            "--seg-secs" => o.seg_secs = v().parse().unwrap(),
            "--report" => o.report = v().parse().unwrap(),
            "--rt" => o.rt = true,
            _ => panic!("unknown option {k}; see the source header for usage"),
        }
    }
    if o.edid.is_empty() {
        panic!("--edid FILE is required; see the source header for usage");
    }
    o
}

// ---- small helpers -----------------------------------------------------------

fn mono_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

// ---- the bridge (org.leafkvm.Bridge1) -------------------------------------------

const BRIDGE: &str = "org.leafkvm.Bridge";
const BRIDGE_IFACE: &str = "org.leafkvm.Bridge1";
const DBUS_TIMEOUT: Duration = Duration::from_secs(2);

/// The bridge's `Video` report (the fields this test uses).
#[derive(Debug, Clone, Default, PartialEq)]
struct Video {
    sequence: u32,
    present: bool,
    width: u32,
    height: u32,
    pixel_clock: u64,
    h_total: u32,
    v_total: u32,
    interlaced: bool,
    encoding: String,
    data_type: u32,
    virtual_channel: u32,
    lanes: u32,
    lane_rate: u64,
    quantization: u32,
    colorspace: u32,
}

impl Video {
    fn from_map(m: &PropMap) -> Video {
        fn get<T: Default + Clone + 'static>(m: &PropMap, k: &str) -> T {
            prop_cast::<T>(m, k).cloned().unwrap_or_default()
        }
        Video {
            sequence: get(m, "sequence"),
            present: get(m, "present"),
            width: get(m, "width"),
            height: get(m, "height"),
            pixel_clock: get(m, "pixel_clock"),
            h_total: get(m, "h_total"),
            v_total: get(m, "v_total"),
            interlaced: get(m, "interlaced"),
            encoding: get(m, "encoding"),
            data_type: get(m, "data_type"),
            virtual_channel: get(m, "virtual_channel"),
            lanes: get(m, "lanes"),
            lane_rate: get(m, "lane_rate"),
            quantization: get(m, "quantization"),
            colorspace: get(m, "colorspace"),
        }
    }

    /// A progressive signal that can be captured.
    fn is_capturable(&self) -> bool {
        self.present && self.width > 0 && self.height > 0 && self.lane_rate > 0 && !self.interlaced
    }

    /// Frame rate as a fraction (pixel clock over the total frame size).
    fn fps(&self) -> (u32, u32) {
        let den = self.h_total as u64 * self.v_total as u64;
        if self.pixel_clock == 0
            || den == 0
            || self.pixel_clock > u32::MAX as u64
            || den > u32::MAX as u64
        {
            return (0, 0);
        }
        (self.pixel_clock as u32, den as u32)
    }
}

/// The D-Bus side of the negotiation; every call is short and blocking.
struct Bridge {
    conn: Connection,
    edid: Vec<u8>,
    caps: Caps,
    /// Unique name of the bridge instance that got the EDID and the configuration.
    owner: Option<String>,
    restarts: u32,
}

impl Bridge {
    fn new(edid: Vec<u8>, caps: Caps) -> Result<Bridge, dbus::Error> {
        Ok(Bridge {
            conn: Connection::new_system()?,
            edid,
            caps,
            owner: None,
            restarts: 0,
        })
    }

    fn proxy(&self) -> Proxy<'_, &Connection> {
        self.conn
            .with_proxy(BRIDGE, "/org/leafkvm/Bridge", DBUS_TIMEOUT)
    }

    fn call<A: dbus::arg::AppendAll>(&self, method: &str, args: A) -> Result<(), dbus::Error> {
        self.proxy().method_call(BRIDGE_IFACE, method, args)
    }

    fn current_owner(&self) -> Option<String> {
        self.conn
            .with_proxy(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                DBUS_TIMEOUT,
            )
            .method_call("org.freedesktop.DBus", "GetNameOwner", (BRIDGE,))
            .ok()
            .map(|(name,): (String,)| name)
    }

    /// Check the bridge instance; a new one gets the EDID and the receiver
    /// configuration. Returns false while there is none (or setting it up
    /// failed: retried on the next call).
    fn sync(&mut self, log: &dyn Fn(String)) -> bool {
        let owner = self.current_owner();
        if owner.is_none() || owner == self.owner {
            return owner.is_some();
        }
        let set = self
            .call("SetEdid", (self.edid.as_slice(),))
            .and_then(|()| self.call("Configure", (self.caps.lanes, self.caps.max_lane_rate)));
        match set {
            Ok(()) => {
                if self.owner.is_some() {
                    self.restarts += 1;
                }
                log(format!(
                    "bridge {} (instance {}): EDID {} bytes, {} lanes, max {} bit/s",
                    owner.as_deref().unwrap_or("?"),
                    self.restarts + 1,
                    self.edid.len(),
                    self.caps.lanes,
                    self.caps.max_lane_rate
                ));
                self.owner = owner;
                true
            }
            Err(e) => {
                log(format!("bridge setup: {e}"));
                false
            }
        }
    }

    fn video(&self) -> Result<Video, dbus::Error> {
        let m: PropMap = self.proxy().get(BRIDGE_IFACE, "Video")?;
        Ok(Video::from_map(&m))
    }

    fn set_streaming(&self, on: bool, sequence: u32) -> Result<(), dbus::Error> {
        self.call("SetStreaming", (on, sequence))
    }
}

/// Capture memory format and the matching encoder input format.
fn pick_format(v: &Video) -> Option<(u32, FrameFormat)> {
    Some(match (v.data_type, v.encoding.as_str()) {
        (dt::RGB888, "yuv444") => (fourcc::YUV24, FrameFormat::Yuv444Packed),
        (dt::RGB888, _) => (fourcc::BGR24, FrameFormat::Bgr888),
        (dt::YUV422_8, _) => (fourcc::NV16, FrameFormat::Yuv422Sp),
        (dt::YUV420_8_LEGACY, _) => (fourcc::NV12, FrameFormat::Yuv420Sp),
        _ => return None,
    })
}

fn rss_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
        })
        .unwrap_or(0)
}

fn fd_count() -> usize {
    std::fs::read_dir("/proc/self/fd")
        .map(|d| d.count())
        .unwrap_or(0)
}

fn mem_available_mb() -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("MemAvailable:"))
                .and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
        })
        .unwrap_or(0)
        / 1024
}

/// Percentiles of a sample set in ms, "p50/p99/max".
fn pct(v: &mut [u32]) -> String {
    if v.is_empty() {
        return "-".into();
    }
    v.sort_unstable();
    let p = |q: f64| v[((v.len() - 1) as f64 * q) as usize] as f64 / 1000.0;
    format!("{:.2}/{:.2}/{:.2}", p(0.5), p(0.99), p(1.0))
}

// ---- counters ----------------------------------------------------------------

#[derive(Default, Clone)]
struct Counts {
    cap_frames: u64,
    cap_done: u64,
    cap_aborted: u64,
    cap_seq_drops: u64,
    submitted: u64,
    queue_full: u64,
    rejected: u64,
    rec_encoded: u64,
    rec_aborted: u64,
    rec_stalled: u64,
    rec_dropped: u64,
    rec_hw_error: u64,
    rec_other: u64,
    late_progress: u64,
    late_abort: u64,
    bytes: u64,
    changes: u64,
    violations: u64,
}

impl Counts {
    fn line(&self) -> String {
        format!(
            "cap {} done {} abort {} seqdrop {} | sub {} qfull {} | rec ok {} abort {} stall {} drop {} hwerr {} other {} | late prog {} abort {} | changes {} viol {}",
            self.cap_frames,
            self.cap_done,
            self.cap_aborted,
            self.cap_seq_drops,
            self.submitted,
            self.queue_full,
            self.rec_encoded,
            self.rec_aborted,
            self.rec_stalled,
            self.rec_dropped,
            self.rec_hw_error,
            self.rec_other,
            self.late_progress,
            self.late_abort,
            self.changes,
            self.violations
        )
    }
}

/// Per-report-window samples (us).
#[derive(Default)]
struct Window {
    end_to_pkt: Vec<u32>,
    start_to_pkt: Vec<u32>,
    tail: Vec<u32>,
    gated: u64,
    encoded: u64,
    bytes: u64,
}

// ---- per-buffer state ----------------------------------------------------------

struct Slot {
    buf: DmaBuffer,
    /// With the capture (queued, or its frame not ended yet).
    queued: bool,
    /// A CAPTURING record of the current frame was read.
    started: bool,
    /// Submitted to the encoder, record pending.
    dts: Option<i64>,
    cap_ended: bool,
    cap_aborted: bool,
    ts_start: u64,
    ts_end: u64,
    /// Read-time of the terminal capture record (missing-record check).
    ended_at: Option<Instant>,
}

struct Segment {
    n: u32,
    file: File,
    until: Instant,
    /// Waiting for the first intra packet (after request_idr).
    wait_idr: bool,
    written: u32,
    /// Dump the raw frame of the first encoded packet at or after this time.
    raw_at: Instant,
    raw_done: bool,
}

struct Stream {
    gen: u32,
    /// The bridge report this generation was set up for.
    video: Video,
    fmt: Format,
    enc_fmt: FrameFormat,
    venc: Venc,
    slots: Vec<Slot>,
    by_dts: HashMap<i64, usize>,
    last_seq: Option<u32>,
    started_at: Instant,
}

struct Soak {
    o: Opts,
    kmpp: Kmpp,
    vicap: Vicap,
    bridge: Bridge,
    last_bridge_check: Instant,
    next_dts: i64,
    total: Counts,
    win_counts: Counts,
    win: Window,
    seg: Option<Segment>,
    seg_n: u32,
    next_seg: Instant,
    t0: Instant,
    /// Successful STARTs = the driver's generation of the running stream.
    starts: u32,
}

macro_rules! viol {
    ($s:expr, $($arg:tt)*) => {{
        $s.total.violations += 1;
        $s.win_counts.violations += 1;
        if $s.total.violations <= 200 {
            println!("{:8.3} VIOLATION {}", $s.t0.elapsed().as_secs_f64(), format!($($arg)*));
        }
    }};
}

macro_rules! count {
    ($s:expr, $f:ident) => {{
        $s.total.$f += 1;
        $s.win_counts.$f += 1;
    }};
    ($s:expr, $f:ident, $n:expr) => {{
        $s.total.$f += $n;
        $s.win_counts.$f += $n;
    }};
}

impl Soak {
    fn log(&self, msg: impl AsRef<str>) {
        println!("{:8.3} {}", self.t0.elapsed().as_secs_f64(), msg.as_ref());
    }

    fn done(&self) -> bool {
        STOP.load(Ordering::Relaxed) || self.t0.elapsed() >= Duration::from_secs(self.o.secs)
    }

    // ---- stream setup / teardown ----

    /// Wait for a capturable source and start a generation. None: stopping.
    fn start_stream(&mut self) -> Option<Stream> {
        let mut last_err = String::new();
        loop {
            if self.done() {
                return None;
            }
            match self.try_start() {
                Ok(s) => return Some(s),
                Err(e) => {
                    if e != last_err {
                        self.log(format!("start: {e} (retrying)"));
                        last_err = e;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        }
    }

    fn try_start(&mut self) -> Result<Stream, String> {
        let t0 = self.t0;
        let log = move |m: String| println!("{:8.3} {m}", t0.elapsed().as_secs_f64());
        if !self.bridge.sync(&log) {
            return Err("no bridge on the bus".into());
        }
        let video = self
            .bridge
            .video()
            .map_err(|e| format!("Video report: {e}"))?;
        if !video.is_capturable() {
            return Err(format!(
                "no capturable video (report {}: present {} {}x{} lane rate {})",
                video.sequence, video.present, video.width, video.height, video.lane_rate
            ));
        }
        let (fcc, enc_fmt) = pick_format(&video).ok_or(format!(
            "data type {:#x} {}",
            video.data_type, video.encoding
        ))?;
        let mut fmt = Format::new(
            video.width,
            video.height,
            fcc,
            video.data_type,
            video.lane_rate,
            self.o.step,
        );
        fmt.lanes = video.lanes;
        fmt.virtual_channel = video.virtual_channel;
        (fmt.fps_num, fmt.fps_den) = video.fps();
        self.vicap
            .set_format(&mut fmt)
            .map_err(|e| format!("SET_FORMAT {e}"))?;

        let mut slots = Vec::new();
        for i in 0..self.o.bufs {
            let added = DmaBuffer::new(fmt.size as usize)
                .map_err(|e| format!("dma alloc {e}"))
                .and_then(|b| match self.vicap.add_buffer(i, b.as_fd()) {
                    Ok(()) => Ok(b),
                    Err(e) => Err(format!("BUF_ADD {e}")),
                });
            let buf = match added {
                Ok(b) => b,
                Err(e) => {
                    self.remove_buffers(slots.len());
                    return Err(e);
                }
            };
            slots.push(Slot {
                buf,
                queued: false,
                started: false,
                dts: None,
                cap_ended: false,
                cap_aborted: false,
                ts_start: 0,
                ts_end: 0,
                ended_at: None,
            });
        }
        let venc = self.create_venc(&fmt, enc_fmt).map_err(|e| {
            self.remove_buffers(slots.len());
            format!("encoder: {e}")
        })?;
        for (i, s) in slots.iter_mut().enumerate() {
            if let Err(e) = self.vicap.queue(i as u32) {
                self.remove_buffers(slots.len());
                return Err(format!("QUEUE {e}"));
            }
            s.queued = true;
        }
        if let Err(e) = self.vicap.start() {
            self.remove_buffers(slots.len());
            return Err(format!("START {e}"));
        }
        self.starts += 1;
        let gen = self.starts;
        // the receiver is up: now the transmitter may start
        if let Err(e) = self.bridge.set_streaming(true, video.sequence) {
            // a newer report (stale) or the bridge went away: start over
            let _ = self.vicap.stop();
            self.remove_buffers(slots.len());
            return Err(format!("SetStreaming {}: {e}", video.sequence));
        }
        let (fps_num, fps_den) = (fmt.fps_num, fmt.fps_den);
        self.log(format!(
            "stream gen {gen}: report {} {}x{} {} dt {:#x} {} lanes at {} Mbit/s, stride {} size {} fps {:.3} cs {} q {} step {} bufs {}",
            video.sequence,
            fmt.width,
            fmt.height,
            fourcc::name(fmt.fourcc),
            fmt.data_type,
            fmt.lanes,
            fmt.lane_rate / 1_000_000,
            fmt.stride,
            fmt.size,
            if fps_den > 0 { fps_num as f64 / fps_den as f64 } else { 0.0 },
            video.colorspace,
            video.quantization,
            fmt.progress_step,
            self.o.bufs
        ));
        let now = Instant::now();
        let st = Stream {
            gen,
            video,
            fmt,
            enc_fmt,
            venc,
            slots,
            by_dts: HashMap::new(),
            last_seq: None,
            started_at: now,
        };
        // A segment at every start: covers the first frames after a change.
        self.open_segment(&st, false);
        Ok(st)
    }

    fn remove_buffers(&self, n: usize) {
        for i in 0..n {
            if let Err(e) = self.vicap.remove_buffer(i as u32) {
                println!("BUF_DEL {i}: {e}");
            }
        }
    }

    fn create_venc(&self, fmt: &Format, enc_fmt: FrameFormat) -> rk_kmpp::Result<Venc> {
        let (w, h) = (fmt.width, fmt.height);
        let init = VencInit {
            buf_size: w * h * 3 / 2,
            ..VencInit::new(self.o.codec, w, h)
        };
        let venc = Venc::create(&self.kmpp, &init)?;
        let ver_stride = if fmt.planes == 2 {
            fmt.uv_offset / fmt.stride
        } else {
            h
        };
        let cfg = venc.new_cfg()?;
        cfg.set_s32("codec:type", self.o.codec as i32)?;
        cfg.set_s32("prep:width", w as i32)?;
        cfg.set_s32("prep:height", h as i32)?;
        cfg.set_s32("prep:hor_stride", fmt.stride as i32)?;
        cfg.set_s32("prep:ver_stride", ver_stride as i32)?;
        cfg.set_s32("prep:format", enc_fmt as i32)?;
        cfg.set_s32("rc:fps_in_flex", 0)?;
        cfg.set_s32("rc:fps_in_num", 60)?;
        cfg.set_s32("rc:fps_in_denom", 1)?;
        cfg.set_s32("rc:fps_out_flex", 0)?;
        cfg.set_s32("rc:fps_out_num", 60)?;
        cfg.set_s32("rc:fps_out_denom", 1)?;
        cfg.set_s32("rc:gop", 0)?;
        cfg.set_s32("rc:mode", RcMode::Cbr as i32)?;
        cfg.set_s32("rc:bps_target", self.o.bps)?;
        cfg.set_s32("rc:bps_max", self.o.bps / 16 * 17)?;
        cfg.set_s32("rc:bps_min", self.o.bps / 16 * 15)?;
        cfg.set_s32("rc:qp_init", -1)?;
        cfg.set_u32("rc:max_reenc_times", 0)?;
        cfg.set_u32("rc:drop_mode", 0)?;
        if self.o.codec == Coding::Avc {
            cfg.set_s32("h264:profile", 100)?;
            cfg.set_s32("h264:level", 42)?;
            cfg.set_s32("h264:cabac_en", 1)?;
            cfg.set_s32("h264:trans8x8", 1)?;
        }
        venc.set_cfg(&cfg)?;
        venc.set_header_mode(HeaderMode::EachIdr)?;
        if !venc.supports_progressive() {
            panic!("kmpp.ko without progressive input");
        }
        Ok(venc)
    }

    /// Abort every submitted frame, wait for their records, drop the channel
    /// and the buffers. Every buffer must be back from the capture already
    /// (after a halt or STOP).
    fn end_stream(&mut self, mut st: Stream, why: &str) {
        for (&dts, _) in st.by_dts.iter() {
            // Ok(false): already decided, its record is on the way
            if let Err(e) = st.venc.abort(dts) {
                viol!(self, "teardown abort dts {dts}: {e}");
            }
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        while !st.by_dts.is_empty() && Instant::now() < deadline {
            self.wait(&st, false, 20);
            self.drain_packets(&mut st);
        }
        if !st.by_dts.is_empty() {
            let left: Vec<_> = st.by_dts.keys().copied().collect();
            viol!(
                self,
                "gen {}: no record within 1 s of the teardown for dts {:?}",
                st.gen,
                left
            );
        }
        if let Some(seg) = self.seg.take() {
            self.log(format!(
                "segment {} closed by the stream end: {} frames",
                seg.n, seg.written
            ));
        }
        let lived = st.started_at.elapsed().as_secs_f64();
        self.log(format!(
            "stream gen {} ended ({why}) after {lived:.1} s",
            st.gen
        ));
        let n = st.slots.len();
        drop(st.venc);
        for i in 0..n {
            if let Err(e) = self.vicap.remove_buffer(i as u32) {
                viol!(self, "BUF_DEL {i} after the stream end: {e}");
            }
        }
    }

    // ---- segments ----

    fn open_segment(&mut self, st: &Stream, need_idr: bool) {
        self.seg_n += 1;
        let ext = if self.o.codec == Coding::Avc {
            "h264"
        } else {
            "h265"
        };
        let path = format!("{}/seg-{}.{ext}", self.o.out, self.seg_n);
        let file = File::create(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        if need_idr {
            st.venc.request_idr().expect("request_idr");
        }
        let now = Instant::now();
        self.seg = Some(Segment {
            n: self.seg_n,
            file,
            until: now + Duration::from_secs(self.o.seg_secs),
            wait_idr: true,
            written: 0,
            raw_at: now + Duration::from_secs(self.o.seg_secs) / 2,
            raw_done: false,
        });
        self.next_seg = now + Duration::from_secs(self.o.seg_every);
        self.log(format!(
            "segment {} opened: gen {} {}x{} {} enc {:?}",
            self.seg_n,
            st.gen,
            st.fmt.width,
            st.fmt.height,
            fourcc::name(st.fmt.fourcc),
            st.enc_fmt
        ));
    }

    // ---- event loop ----

    /// poll() on the capture (when `capture`) and the encoder fd.
    fn wait(&self, st: &Stream, capture: bool, ms: i32) {
        let mut p = [
            libc::pollfd {
                fd: st.venc.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.vicap.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let n = if capture { 2 } else { 1 };
        unsafe { libc::poll(p.as_mut_ptr(), n, ms) };
    }

    /// Run one generation until a halt or the end. Returns why it ended.
    fn run_stream(&mut self, st: &mut Stream) -> &'static str {
        let mut recs = Vec::with_capacity(64);
        let mut last_report = Instant::now();
        let mut last_done = Instant::now();
        loop {
            if self.done() {
                return "end of run";
            }
            self.wait(st, true, 50);
            recs.clear();
            match self.vicap.read_records(&mut recs) {
                Ok(_) => {}
                Err(e) if e.raw_os_error() == Some(libc::EPIPE) => {
                    viol!(self, "gen {}: capture not streaming", st.gen);
                    return "capture stopped";
                }
                Err(e) => panic!("read records: {e}"),
            }
            for r in &recs {
                if r.kind() == RecordKind::Done {
                    last_done = Instant::now();
                }
                self.on_record(st, r);
            }
            self.drain_packets(st);
            if let Some(why) = self.bridge_changed(st) {
                count!(self, changes);
                return why;
            }
            self.check_overdue(st);
            if let Some(seg) = &self.seg {
                if Instant::now() >= seg.until {
                    let seg = self.seg.take().unwrap();
                    self.log(format!("segment {} closed: {} frames", seg.n, seg.written));
                }
            } else if Instant::now() >= self.next_seg {
                self.open_segment(st, true);
            }
            if last_done.elapsed() > Duration::from_secs(3) {
                self.log(format!(
                    "no DONE record for 3 s (source silent?), stats {:?}",
                    self.vicap.stats().ok()
                ));
                last_done = Instant::now();
            }
            if last_report.elapsed() >= Duration::from_secs(self.o.report) {
                self.report(st);
                last_report = Instant::now();
            }
        }
    }

    /// Every 100 ms: a new bridge instance or a new video report ends the
    /// generation.
    fn bridge_changed(&mut self, st: &Stream) -> Option<&'static str> {
        // VICAP_SOAK_POLL_MS: test switch for the polling interval
        let poll_ms = std::env::var("VICAP_SOAK_POLL_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(100);
        if self.last_bridge_check.elapsed() < Duration::from_millis(poll_ms) {
            return None;
        }
        self.last_bridge_check = Instant::now();
        let owner = self.bridge.current_owner();
        if owner != self.bridge.owner {
            self.log(format!(
                "bridge instance changed ({:?} -> {:?})",
                self.bridge.owner, owner
            ));
            return Some("bridge restart");
        }
        match self.bridge.video() {
            Ok(v) if v.sequence == st.video.sequence => None,
            Ok(v) => {
                self.log(format!(
                    "video report {} -> {}: present {} {}x{} dt {:#x} {} lane rate {}",
                    st.video.sequence,
                    v.sequence,
                    v.present,
                    v.width,
                    v.height,
                    v.data_type,
                    v.encoding,
                    v.lane_rate
                ));
                Some("source change")
            }
            Err(e) => {
                self.log(format!("Video report: {e}"));
                Some("bridge lost")
            }
        }
    }

    fn on_record(&mut self, st: &mut Stream, r: &Record) {
        if r.generation != st.gen {
            viol!(
                self,
                "record of gen {} in gen {}: {:?}",
                r.generation,
                st.gen,
                r
            );
            st.gen = r.generation; // resync our count to the driver's
        }
        let i = r.index as usize;
        if i >= st.slots.len() || !st.slots[i].queued {
            viol!(
                self,
                "record for buffer {} not with the capture: {:?}",
                r.index,
                r
            );
            return;
        }
        let first = !st.slots[i].started;
        if first {
            st.slots[i].started = true;
            st.slots[i].ts_start = r.ts_start;
            count!(self, cap_frames);
            if let Some(last) = st.last_seq {
                let gap = r.sequence.wrapping_sub(last).wrapping_sub(1);
                if gap > 0 && gap < 1_000_000 {
                    count!(self, cap_seq_drops, gap as u64);
                }
            }
            st.last_seq = Some(r.sequence);
        }
        match r.kind() {
            RecordKind::Capturing => {
                if first {
                    self.submit(st, i, InputMode::Progressive { ready_rows: r.rows });
                } else if let Some(dts) = st.slots[i].dts {
                    match st.venc.progress(dts, r.rows) {
                        Ok(true) => {}
                        Ok(false) => count!(self, late_progress),
                        Err(e) => viol!(self, "progress dts {dts}: {e}"),
                    }
                }
            }
            RecordKind::Done => {
                count!(self, cap_done);
                if first {
                    // the CAPTURING record was merged into DONE
                    self.submit(st, i, InputMode::Tracked);
                } else if let Some(dts) = st.slots[i].dts {
                    match st.venc.complete(dts) {
                        Ok(true) => {}
                        Ok(false) => count!(self, late_progress),
                        Err(e) => viol!(self, "complete dts {dts}: {e}"),
                    }
                }
                self.cap_end(st, i, r, false);
            }
            RecordKind::Aborted => {
                count!(self, cap_aborted);
                self.log(format!(
                    "capture ABORTED buffer {} seq {} rows {} flags {:#x}",
                    r.index, r.sequence, r.rows, r.flags
                ));
                if let Some(dts) = st.slots[i].dts {
                    match st.venc.abort(dts) {
                        Ok(true) => {}
                        Ok(false) => count!(self, late_abort),
                        Err(e) => viol!(self, "abort dts {dts}: {e}"),
                    }
                }
                self.cap_end(st, i, r, true);
            }
            k => viol!(self, "unknown record kind {k:?}"),
        }
    }

    fn submit(&mut self, st: &mut Stream, i: usize, input: InputMode) {
        let (w, h) = (st.fmt.width, st.fmt.height);
        let ver_stride = if st.fmt.planes == 2 {
            st.fmt.uv_offset / st.fmt.stride
        } else {
            h
        };
        let dts = self.next_dts;
        let mut d = FrameDesc::new(
            w,
            h,
            st.fmt.stride,
            ver_stride,
            st.enc_fmt,
            st.slots[i].buf.as_raw_fd(),
        );
        d.dts = dts;
        d.pts = dts;
        d.input = input;
        match st.venc.put_frame(&d) {
            Ok(()) => {
                self.next_dts += 1;
                count!(self, submitted);
                st.slots[i].dts = Some(dts);
                st.by_dts.insert(dts, i);
            }
            Err(rk_kmpp::Error::QueueFull) => count!(self, queue_full),
            Err(rk_kmpp::Error::InputRejected) => {
                count!(self, rejected);
                viol!(self, "put_frame rejected ({input:?})");
            }
            Err(e) => viol!(self, "put_frame: {e}"),
        }
    }

    fn cap_end(&mut self, st: &mut Stream, i: usize, r: &Record, aborted: bool) {
        let s = &mut st.slots[i];
        s.queued = false;
        s.cap_ended = true;
        s.cap_aborted = aborted;
        s.ts_end = r.ts;
        s.ended_at = Some(Instant::now());
        self.release(st, i);
    }

    /// Requeue a buffer once both sides let go of it.
    fn release(&mut self, st: &mut Stream, i: usize) {
        let s = &mut st.slots[i];
        if s.queued || s.dts.is_some() || !s.cap_ended {
            return;
        }
        s.started = false;
        s.cap_ended = false;
        s.cap_aborted = false;
        s.ended_at = None;
        // Also fine after a halt: queueing works while stopped, and the
        // teardown's BUF_DEL takes queued buffers back.
        match self.vicap.queue(i as u32) {
            Ok(()) => s.queued = true,
            Err(e) => viol!(self, "QUEUE {i}: {e}"),
        }
    }

    fn drain_packets(&mut self, st: &mut Stream) {
        loop {
            let p = match st.venc.get_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return,
                Err(e) => {
                    viol!(self, "get_packet: {e}");
                    return;
                }
            };
            let now = mono_ns();
            let dts = p.dts();
            let Some(i) = st.by_dts.remove(&dts) else {
                viol!(
                    self,
                    "record for unknown or finished dts {dts} (flag {:#x})",
                    p.flag()
                );
                continue;
            };
            let status = p.input_status().unwrap_or(InputStatus::Unknown(99));
            let timing = p.input_timing();
            if p.is_discarded() != (status != InputStatus::Encoded) {
                viol!(
                    self,
                    "dts {dts}: discard flag {} with status {status:?}",
                    p.is_discarded()
                );
            }
            let slot = &st.slots[i];
            match status {
                InputStatus::Encoded => {
                    count!(self, rec_encoded);
                    count!(self, bytes, p.len() as u64);
                    if slot.cap_aborted {
                        viol!(self, "dts {dts}: ENCODED although its capture was aborted");
                    } else if !slot.cap_ended {
                        viol!(self, "dts {dts}: ENCODED before its capture ended");
                    } else {
                        self.win
                            .end_to_pkt
                            .push(((now.saturating_sub(slot.ts_end)) / 1000) as u32);
                        self.win
                            .start_to_pkt
                            .push(((now.saturating_sub(slot.ts_start)) / 1000) as u32);
                    }
                    if let Some(t) = timing {
                        self.win.tail.push(t.tail_us);
                        if t.rows_start < st.fmt.height {
                            self.win.gated += 1;
                        }
                    }
                    self.win.encoded += 1;
                    self.win.bytes += p.len() as u64;
                    self.write_segment(st, i, &p);
                }
                InputStatus::Aborted => count!(self, rec_aborted),
                InputStatus::Stalled => {
                    count!(self, rec_stalled);
                    self.log(format!("encoder record STALLED dts {dts} (buffer {i})"));
                }
                InputStatus::Dropped => {
                    count!(self, rec_dropped);
                    self.log(format!("encoder record DROPPED dts {dts}"));
                }
                InputStatus::HwError => {
                    count!(self, rec_hw_error);
                    self.log(format!("encoder record HW_ERROR dts {dts}"));
                }
                InputStatus::Unknown(n) => {
                    count!(self, rec_other);
                    viol!(self, "dts {dts}: unknown input status {n}");
                }
            }
            st.slots[i].dts = None;
            self.release(st, i);
        }
    }

    fn write_segment(&mut self, st: &Stream, i: usize, p: &rk_kmpp::venc::Packet) {
        let Some(seg) = self.seg.as_mut() else { return };
        if seg.wait_idr {
            if !p.is_intra() {
                return;
            }
            seg.wait_idr = false;
        }
        seg.file.write_all(p.data()).expect("write segment");
        if !seg.raw_done && Instant::now() >= seg.raw_at {
            seg.raw_done = true;
            let path = format!("{}/seg-{}.raw", self.o.out, seg.n);
            let data = st.slots[i].buf.read();
            std::fs::write(&path, &data[..st.fmt.size as usize]).expect("write raw");
            drop(data);
            let (n, idx) = (seg.n, seg.written);
            self.log(format!(
                "segment {n} raw frame index {idx}: {}x{} {} stride {} uv_offset {}",
                st.fmt.width,
                st.fmt.height,
                fourcc::name(st.fmt.fourcc),
                st.fmt.stride,
                st.fmt.uv_offset
            ));
        }
        if let Some(seg) = self.seg.as_mut() {
            seg.written += 1;
        }
    }

    /// Submitted frames whose capture ended more than 1 s ago without a record.
    fn check_overdue(&mut self, st: &mut Stream) {
        let mut late = Vec::new();
        for (i, s) in st.slots.iter().enumerate() {
            if let (Some(dts), Some(at)) = (s.dts, s.ended_at) {
                if at.elapsed() > Duration::from_secs(1) {
                    late.push((i, dts));
                }
            }
        }
        for (i, dts) in late {
            viol!(self, "dts {dts} (buffer {i}): no encoder record 1 s after its capture ended; aborting it");
            let _ = st.venc.abort(dts);
            st.slots[i].ended_at = None; // report once
        }
    }

    fn report(&mut self, st: &Stream) {
        let w = std::mem::take(&mut self.win);
        let c = std::mem::take(&mut self.win_counts);
        let mut w = w;
        let vs = self.vicap.stats().unwrap_or_default();
        let held = st.slots.iter().filter(|s| !s.queued).count();
        let gated = if w.encoded > 0 {
            100.0 * w.gated as f64 / w.encoded as f64
        } else {
            0.0
        };
        let mbps = w.bytes as f64 * 8.0 / self.o.report as f64 / 1e6;
        self.log(format!(
            "REPORT gen {} {}x{} {} | {} | {mbps:.2} Mbit/s gated {gated:.1}% | end->pkt ms {} | start->pkt ms {} | tail ms {} | held bufs {held} | vicap frames {} done {} drop {} abort {} recyc {} recov {} linkerr {} | rss {} kB fds {} memavail {} MB",
            st.gen,
            st.fmt.width,
            st.fmt.height,
            fourcc::name(st.fmt.fourcc),
            c.line(),
            pct(&mut w.end_to_pkt),
            pct(&mut w.start_to_pkt),
            pct(&mut w.tail),
            vs.frames,
            vs.done,
            vs.dropped,
            vs.aborted,
            vs.recycled,
            vs.recoveries,
            vs.link_errs,
            rss_kb(),
            fd_count(),
            mem_available_mb()
        ));
    }
}

fn main() {
    let o = parse_opts();
    std::fs::create_dir_all(&o.out).expect("create out dir");
    unsafe {
        libc::signal(
            libc::SIGINT,
            on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t,
        );
    }
    if o.rt {
        let p = libc::sched_param { sched_priority: 50 };
        if unsafe { libc::sched_setscheduler(0, libc::SCHED_FIFO, &p) } != 0 {
            println!("SCHED_FIFO: {}", std::io::Error::last_os_error());
        }
    }
    let kmpp = Kmpp::open().expect("open kmpp");
    let vicap = Vicap::open().expect("open /dev/vicap");
    let caps = vicap.caps().expect("GET_CAPS");
    let edid = std::fs::read(&o.edid).unwrap_or_else(|e| panic!("{}: {e}", o.edid));
    let bridge = Bridge::new(edid, caps).expect("D-Bus system bus");
    let now = Instant::now();
    let mut s = Soak {
        o,
        kmpp,
        vicap,
        bridge,
        last_bridge_check: now,
        next_dts: 1,
        total: Counts::default(),
        win_counts: Counts::default(),
        win: Window::default(),
        seg: None,
        seg_n: 0,
        next_seg: now,
        t0: now,
        starts: 0,
    };
    s.log(format!(
        "vicap_soak: {} s, {:?}, {} buffers, step {}, {} bit/s, out {}; receiver {} lanes, {}..{} bit/s per lane, {} formats",
        s.o.secs,
        s.o.codec,
        s.o.bufs,
        s.o.step,
        s.o.bps,
        s.o.out,
        caps.lanes,
        caps.min_lane_rate,
        caps.max_lane_rate,
        caps.num_formats
    ));
    let fds0 = fd_count();
    let mut gens = 0;
    while let Some(mut st) = s.start_stream() {
        gens += 1;
        let why = s.run_stream(&mut st);
        if why == "end of run" {
            // the transmitter stops before the receiver
            if let Err(e) = s.bridge.set_streaming(false, 0) {
                s.log(format!("SetStreaming false: {e}"));
            }
        }
        // STOP drops pending records; every buffer comes back.
        if let Err(e) = s.vicap.stop() {
            viol!(s, "STOP: {e}");
        }
        s.end_stream(st, why);
        if s.done() {
            break;
        }
    }
    let fds1 = fd_count();
    if fds1 != fds0 {
        viol!(s, "fd count {fds0} at start, {fds1} at the end");
    }
    let vs = s.vicap.stats().unwrap_or_default();
    s.log(format!(
        "TOTAL {} generations, {} bridge restarts | {}",
        gens,
        s.bridge.restarts,
        s.total.line()
    ));
    s.log(format!("vicap stats {vs:?}"));
    s.log(format!("encoded {:.1} MB", s.total.bytes as f64 / 1e6));
    std::process::exit(if s.total.violations > 0 { 1 } else { 0 });
}
