// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Auto-mode bitrate controller for the video encoder.
//!
//! Active in `EncoderMode::BestExperience`. Consumes bandwidth samples
//! from the transports, one [`SourceId`] per viewer path (each WebRTC
//! connection is one), and turns them into an encoder target; the
//! encoder's requirements resolver reads [`capped_tier_kbps`] as its
//! bitrate in that mode, passing the viewers' bitrate as the ceiling, and
//! [`record_sample`] pokes a re-resolve (`video::retune`) whenever the
//! target moves. A bitrate change is applied to the encoder in place;
//! only crossing a codec level boundary rebuilds it.
//!
//! The goal is a stable picture at a reasonable quality that adapts to the
//! link without tuning — not the highest bitrate the link would carry.
//!
//! # Rule
//!
//! ```text
//! start  while no source is measured: target = 1000 kbps (the guess); a
//!        source is measured from its first sample (a WebRTC connection
//!        feeds none until feedback moved str0m's estimate)
//! fresh  during a source's first second its samples set the target
//!        directly to the candidate (no hold, no step cap); a joiner next
//!        to a measured source never above the target it joined at, or
//!        any lower target the measured rules set since
//! per source: peak = max(its estimate samples of the last 6 s)
//! candidate = clamp(0.8 × min(peak over live sources), 100 kbps, ceiling)
//! lower  at once when candidate < target
//! cut    when a source's overuse flag has been set for 300 ms: once per
//!        run, to clamp(0.8 × its acked rate), restarting its window there;
//!        a loss-limited estimate below the target restarts it there too
//! raise  when even the lowest sample of the last 3 s (of every source),
//!        × 0.8, is > target × 1.15 (or reaches the ceiling) and the target
//!        has held 3 s:
//!        to the candidate, at most 4 × target
//! probe  budget per source = min(clamp(1.5 × ceiling, ceiling + 2 Mbps,
//!        120 Mbps), max(2 × target, its peak))
//! pace   str0m's pacer never paces below the target
//! bucket below the ceiling the encoder output is held to the target by
//!        skipping input frames ([`OutputBucket`])
//! ```
//!
//! # Why this shape
//!
//! - **Encoder under-fill:** AVBR with GDR deliberately under-fills its target
//!   (especially on static or low-motion desktops). An estimate bound to the
//!   observed rate (GoogCC caps increases near 1.5 × acked) would wind down,
//!   so the target follows the probed estimate rather than the acked rate.
//! - **Window maximum:** on a clean link str0m parks its estimate at the last
//!   probe result (probing every 5 s while application-limited). A brief
//!   overuse drops the delay-based estimate to 0.85 × acked until the next
//!   probe; taking the max over a 6 s window (> 5 s probe interval) ignores
//!   that dip while still following a real drop within 6 s. Sources feed at
//!   least once a second so the window stays populated when str0m's 5 % change
//!   filter is quiet.
//! - **Overuse cut:** waiting up to 6 s for the window to expire pushes the
//!   full target into a shrunk link. Overuse reacts within a few hundred ms
//!   and the acked rate then reflects the link rate, so a run lasting
//!   [`OVERUSE_HOLD`] (300 ms, long enough to ignore probe/burst blips) cuts
//!   to it and restarts the window so stale high samples do not immediately
//!   pull the target back up.
//! - **Loss without delay:** a saturated tail-drop queue reports constant
//!   delay (no overuse after the first cut, only loss). A loss-limited
//!   estimate below the target restarts the window immediately (WebRTC only
//!   sets `loss_limited` while egress loss is actively observed).
//! - **Headroom & deliberate raises:** targeting 0.8 × estimate leaves margin
//!   for str0m's 1.1 × pacing and keyframe/GDR bursts. The 15 % raise band
//!   absorbs probe spread and avoids unnecessary codec-level rebuilds. The 3 s
//!   raise hold checks the lowest raw sample (not the window max) so a single
//!   high probe cannot trigger a raise; each raise is capped at 4 × current
//!   target. Downward moves are immediate.
//! - **Probe budget:** str0m probes up to 2 × desired bitrate. Bounding by
//!   `clamp(1.5 × ceiling, ceiling + 2 Mbps, 120 Mbps)` confirms the ceiling
//!   without oversized bursts; bounding per source by `max(2 × target, peak)`
//!   keeps large probes out of slow links while still allowing a max raise.
//! - **Pacing floor & no bitrate floor:** pacing at no less than the target
//!   prevents str0m from queueing encoder output when its estimate dips below
//!   the target. The target follows estimates all the way down to the 100 kbps
//!   API minimum; [`OutputBucket`] holds encoder output to the target by
//!   skipping input frames while the encoder's QP cap preserves per-frame
//!   quality.
//! - **Multi-source & fast start:** multiple viewers share one encoder, so the
//!   slowest live source decides (sources silent for [`STALE`] drop out).
//!   During a new source's [`FRESH`] second, samples set the target directly
//!   so start probes converge immediately; a joiner next to a measured source
//!   is capped by `fresh_cap` so it never lifts the target above the joined
//!   target or a cut made since.
//!
//! The controller keeps its state across connections and mode flips, as
//! long as a measured source is live; with none it is back at the guess.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use leafkvm_common::proto;

use crate::config;

/// Initial target while no source is measured (used for the attach keyframe and first P-frames).
const GUESS_KBPS: u32 = 1_000;

/// Upper bound of the probing budget handed to str0m (see [`desired_kbps`]).
pub const DESIRED_ABSOLUTE_MAX_KBPS: u32 = 120_000;

/// The lowest target: the bitrate API's own bound, not a tuned floor (the
/// target follows the estimate all the way down, see the module doc).
const MIN_KBPS: u32 = *config::BITRATE_KBPS.start();
/// Target = this % of the windowed estimate.
const FACTOR_PCT: u32 = 80;
/// Window of the estimate maximum; longer than str0m's 5 s probe interval.
const WINDOW: Duration = Duration::from_secs(6);
/// Raise only when every sample of the last [`UP_HOLD`], × [`FACTOR_PCT`],
/// exceeds the target by more than this %.
const UP_BAND_PCT: u32 = 15;
/// The raise hold; also the minimum time between two target changes
/// before a raise.
const UP_HOLD: Duration = Duration::from_secs(3);
/// One raise goes to at most this multiple of the current target.
const MAX_STEP: u32 = 4;
/// A source without a sample for this long leaves the minimum (and is
/// dropped): sources feed at least once a second, so three missed ticks.
const STALE: Duration = Duration::from_secs(3);
/// Duration an overuse run must persist before cutting the target (long enough
/// to ignore brief probe and frame-burst blips).
const OVERUSE_HOLD: Duration = Duration::from_millis(300);
/// Duration a new source's samples set the target directly: covers str0m's two
/// initial probes (the first can read low, and str0m waits at most 1 s for a
/// probe result).
const FRESH: Duration = Duration::from_secs(1);
/// Sources re-sample at least this often while their detector signals
/// overuse (and on each overuse edge), so [`OVERUSE_HOLD`] is judged at
/// this resolution.
pub const OVERUSE_SAMPLE: Duration = Duration::from_millis(100);

static CONTROLLER: LazyLock<Mutex<AutoBitrateController>> =
    LazyLock::new(|| Mutex::new(AutoBitrateController::new(GUESS_KBPS)));

/// One estimate source: a WebRTC connection, a WebSocket stream, ...
/// Each keeps its own window; the target follows the lowest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceId(u64);

impl SourceId {
    /// A fresh id (never reused).
    #[allow(clippy::new_without_default)] // a default id would be shared
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Relaxed))
    }
}

/// One observation of a source's path to its viewer.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Sample {
    /// The path's bandwidth estimate.
    pub estimate_bps: u32,
    /// What the receiver measurably got, when known.
    pub acked_bps: Option<u32>,
    /// A delay detector currently signals a growing queue.
    pub overuse: bool,
    /// The sender is application limited (sends well below the estimate).
    pub alr: bool,
    /// A loss-based controller limits the estimate.
    pub loss_limited: bool,
}

/// Whether the persisted encoder mode runs the bitrate from BWE
/// (BEST_EXPERIENCE; MINIMAL_BANDWIDTH is a fixed rate without BWE).
pub fn auto_mode() -> bool {
    config::read()
        .encoder
        .as_ref()
        .is_none_or(config::best_experience)
}

/// The target the controller currently wants under the viewers' bitrate
/// `ceiling_kbps` — the encoder resolver's bitrate in auto mode. Records
/// the ceiling, which bounds later decisions and the probe budget too.
#[cfg_attr(not(feature = "device"), allow(dead_code))] // read by the encoder resolver
pub fn capped_tier_kbps(ceiling_kbps: u32) -> u32 {
    let mut ctrl = CONTROLLER.lock().unwrap();
    ctrl.expire(Instant::now());
    ctrl.set_ceiling(ceiling_kbps);
    ctrl.target_kbps
}

/// Whether the target comes from the estimates: false while no source is
/// measured (the [`GUESS_KBPS`] target is not a link limit, so the
/// [`OutputBucket`] does not hold the encoder to it).
#[cfg_attr(not(feature = "device"), allow(dead_code))] // read by the encoder resolver
pub fn estimate_driven() -> bool {
    !CONTROLLER.lock().unwrap().sources.is_empty()
}

/// Point-in-time auto-bitrate status for the lazy `auto_bitrate_status` property.
#[cfg_attr(not(feature = "device"), allow(dead_code))]
pub fn status(target_bitrate_kbps: u32) -> proto::AutoBitrateStatus {
    let mut ctrl = CONTROLLER.lock().unwrap();
    ctrl.expire(Instant::now());
    ctrl.status(target_bitrate_kbps)
}

/// The probing budget (str0m's desired bitrate) for the current ceiling.
pub fn desired_kbps() -> u32 {
    CONTROLLER.lock().unwrap().desired_kbps()
}

/// What a WebRTC source hands to str0m after a sample (kbps).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// `bwe().set_bitrate`'s desired bitrate: the probing budget.
    pub desired_kbps: u32,
    /// `bwe().set_pacing_floor`: the target.
    pub pacing_floor_kbps: u32,
}

/// Feed one sample of `source`, retune the encoder if the target moved,
/// and return the [`Budget`] for a WebRTC caller to hand to str0m.
/// Sources call this at least once a second while alive (see [`STALE`]).
pub fn record_sample(source: SourceId, sample: Sample) -> Budget {
    abr_trace::bwe(sample.estimate_bps);
    if auto_mode() {
        let decision = CONTROLLER
            .lock()
            .unwrap()
            .record(source, sample, Instant::now());
        if let Some(new_kbps) = decision {
            tracing::info!(
                "auto-bitrate: encoder target {new_kbps} kbps (source {} estimate {} kbps, acked {:?} kbps, overuse {})",
                source.0,
                sample.estimate_bps / 1000,
                sample.acked_bps.map(|b| b / 1000),
                sample.overuse
            );
            crate::media::video::retune();
        }
    }
    CONTROLLER.lock().unwrap().budget(source)
}

pub fn forget(source: SourceId) {
    let guess = {
        let mut ctrl = CONTROLLER.lock().unwrap();
        ctrl.sources.remove(&source);
        ctrl.expire(Instant::now())
    };
    abr_trace::NOTES.lock().unwrap().remove(&source);
    if guess {
        crate::media::video::retune();
    }
}

/// The encoder's half of the rule: while the target is below the viewers'
/// ceiling (set by the link), the encoder output must not outrun it. A
/// leaky bucket on the encoder OUTPUT, drained at the target: each input
/// frame first credits the bytes encoded since the last one and drains
/// `target × elapsed`; while the level is above [`BUCKET_FRAMES`] frames of
/// the target the frame is skipped (never submitted). Post hoc on purpose:
/// the first frame after a content change is 15–130 × its predecessor, so
/// no size prediction works, but the link needs that long to carry it
/// anyway, and skipping meanwhile keeps the queue from growing behind it.
/// At the ceiling it never skips: the link is not the constraint there (a
/// 240 KB scene-change frame drains in 2 ms on a LAN), skipping would be
/// pure loss.
#[cfg_attr(not(feature = "device"), allow(dead_code))] // used by the encoder
#[derive(Debug, Default)]
pub struct OutputBucket {
    /// Bytes encoded beyond what the target has drained.
    level: u64,
    /// The encoder's cumulative output at the last update.
    seen: u64,
    last: Option<Instant>,
}

/// The bucket's allowance, in frames of the target. 2 because the frame
/// being encoded is not credited yet, so 1 would skip on the encoder's own
/// latency. The cost is at most about one extra frame interval of pacer
/// queue while link-bound (str0m drains at ≥ 1.375 × target).
#[cfg_attr(not(feature = "device"), allow(dead_code))]
const BUCKET_FRAMES: u64 = 2;

#[cfg_attr(not(feature = "device"), allow(dead_code))]
impl OutputBucket {
    /// Decide for the next input frame: `None` = skip it, `Some(idr)` =
    /// submit it, `idr` = it takes the pending keyframe request. A skipped
    /// frame never consumes the request: it stays pending for the next
    /// submitted frame. `out_bytes` is the encoder's cumulative output,
    /// `frame` the source frame interval, `link_bound` whether the target
    /// is below the viewers' ceiling.
    pub fn admit(
        &mut self,
        now: Instant,
        out_bytes: u64,
        target_kbps: u32,
        frame: Duration,
        link_bound: bool,
        keyframe: &std::sync::atomic::AtomicBool,
    ) -> Option<bool> {
        let bytes_per_s = u64::from(target_kbps) * 125;
        let elapsed = self
            .last
            .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
        let drained = bytes_per_s.saturating_mul(elapsed.as_micros() as u64) / 1_000_000;
        // Ignore cumulative bytes from before this bucket's first frame, and
        // reset debt when not link-bound.
        let new = self.last.map_or(0, |_| out_bytes.saturating_sub(self.seen));
        self.level = if link_bound {
            (self.level + new).saturating_sub(drained)
        } else {
            0
        };
        self.seen = out_bytes;
        self.last = Some(now);
        let allowance = BUCKET_FRAMES * bytes_per_s * frame.as_micros() as u64 / 1_000_000;
        if link_bound && self.level > allowance {
            abr_trace::skipped();
            return None;
        }
        Some(keyframe.swap(false, Relaxed))
    }
}

/// Per-second trace-level measurement aid (`RUST_LOG=info,leafkvm_server::media::auto_bitrate=trace`).
pub mod abr_trace {
    use std::collections::BTreeMap;
    use std::fmt::Write as _;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use super::SourceId;

    static ENC_BYTES: AtomicU64 = AtomicU64::new(0);
    static SKIPPED: AtomicU32 = AtomicU32::new(0);
    static BWE_MIN: AtomicU32 = AtomicU32::new(u32::MAX);
    static BWE_MAX: AtomicU32 = AtomicU32::new(0);
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    /// Free-form per-source fields (e.g. RTT, loss, NACK/PLI counts).
    pub(super) static NOTES: Mutex<BTreeMap<SourceId, String>> = Mutex::new(BTreeMap::new());

    /// Count encoded bytes (called per packet by the encoder drain).
    #[cfg_attr(not(feature = "device"), allow(dead_code))]
    pub fn encoded(bytes: usize) {
        if tracing::enabled!(tracing::Level::TRACE) {
            ENC_BYTES.fetch_add(bytes as u64, Relaxed);
        }
    }

    /// Count an input frame the [`super::OutputBucket`] skipped.
    #[cfg_attr(not(feature = "device"), allow(dead_code))]
    pub(super) fn skipped() {
        SKIPPED.fetch_add(1, Relaxed);
    }

    pub(super) fn bwe(bps: u32) {
        BWE_MIN.fetch_min(bps, Relaxed);
        BWE_MAX.fetch_max(bps, Relaxed);
    }

    /// Set the extra trace fields of `source` (built only while tracing).
    pub fn note(source: SourceId, text: impl FnOnce() -> String) {
        if tracing::enabled!(tracing::Level::TRACE) {
            NOTES.lock().unwrap().insert(source, text());
        }
    }

    /// Emit the line (callers may tick more often than once a second;
    /// the line comes at most about once a second).
    pub fn tick() {
        if !tracing::enabled!(tracing::Level::TRACE) {
            return;
        }
        let now = Instant::now();
        let secs = {
            let mut last = LAST.lock().unwrap();
            let prev = last.get_or_insert(now);
            let secs = now.duration_since(*prev);
            if secs < Duration::from_millis(900) {
                return;
            }
            *prev = now;
            secs.as_secs_f64()
        };
        let enc = ENC_BYTES.swap(0, Relaxed) as f64 * 8.0 / secs / 1000.0;
        let lo = BWE_MIN.swap(u32::MAX, Relaxed);
        let hi = BWE_MAX.swap(0, Relaxed);
        let mut line = String::new();
        let mut ctrl = super::CONTROLLER.lock().unwrap();
        let notes = NOTES.lock().unwrap();
        for (id, src) in ctrl.sources.iter_mut() {
            let s = src.last;
            let _ = write!(
                line,
                " [src={} est={} acked={} ov={} alr={} {} peak={}]",
                id.0,
                s.estimate_bps / 1000,
                s.acked_bps.map_or(0, |b| b / 1000),
                std::mem::take(&mut src.trace_overuse),
                s.alr as u8,
                notes.get(id).map_or("", String::as_str),
                src.peak()
            );
        }
        // The first fields keep the single-source format (bwe = the lowest
        // source's latest estimate) for the rig's parser.
        let bwe = ctrl.sources.values().map(|s| s.last.estimate_bps).min();
        tracing::trace!(
            "abr-trace target={} enc={enc:.0} bwe={} bwe_min={} bwe_max={} skip={}{}{line}",
            ctrl.target_kbps,
            bwe.unwrap_or(0) / 1000,
            if lo == u32::MAX { 0 } else { lo / 1000 },
            hi / 1000,
            SKIPPED.swap(0, Relaxed),
            enc_summary()
        );
    }

    /// Per-second aggregate of the encoder's per-frame feedback.
    #[derive(Default)]
    struct EncAcc {
        frames: u32,
        bytes: u64,
        max_bytes: usize,
        /// Frames with kernel stats (patched kmpp module).
        n: u32,
        qp_sum: i64,
        qp_min: i32,
        qp_max: i32,
        bit_real: i64,
        bit_target: i64,
        /// motion_level 0 / 1 / 100 / 200.
        motion: [u32; 4],
        /// complex_level 0 / 1 / 2.
        complex: [u32; 3],
        iblk4_sum: u64,
        /// The kernel's cumulative rc re-init count (last seen).
        reinit: u32,
    }
    static ENC_ACC: Mutex<Option<EncAcc>> = Mutex::new(None);

    /// Account one encoded frame and its kernel stats.
    #[cfg(feature = "device")]
    pub fn enc_frame(bytes: usize, stats: Option<&rk_kmpp::venc::EncStats>) {
        if !tracing::enabled!(tracing::Level::TRACE) {
            return;
        }
        let mut guard = ENC_ACC.lock().unwrap();
        let a = guard.get_or_insert_with(EncAcc::default);
        a.frames += 1;
        a.bytes += bytes as u64;
        a.max_bytes = a.max_bytes.max(bytes);
        let Some(s) = stats else {
            return;
        };
        if a.n == 0 {
            a.qp_min = s.qp_avg;
            a.qp_max = s.qp_avg;
        }
        a.n += 1;
        a.qp_sum += i64::from(s.qp_avg);
        a.qp_min = a.qp_min.min(s.qp_avg);
        a.qp_max = a.qp_max.max(s.qp_avg);
        a.bit_real += i64::from(s.bit_real);
        a.bit_target += i64::from(s.bit_target);
        let m = match s.motion_level {
            0 => 0,
            1 => 1,
            100 => 2,
            _ => 3,
        };
        a.motion[m] += 1;
        a.complex[(s.complex_level as usize).min(2)] += 1;
        a.iblk4_sum += u64::from(s.iblk4_prop);
        a.reinit = s.rc_reinit;
    }

    /// The trace-line suffix for the second just ended ("" without frames).
    fn enc_summary() -> String {
        let Some(a) = ENC_ACC.lock().unwrap().take() else {
            return String::new();
        };
        let mut out = format!(
            " frames={} fbytes_max={} fbytes_mean={}",
            a.frames,
            a.max_bytes,
            a.bytes / u64::from(a.frames.max(1))
        );
        if a.n > 0 {
            let n = i64::from(a.n);
            let fill = if a.bit_target > 0 {
                a.bit_real as f64 / a.bit_target as f64
            } else {
                0.0
            };
            out += &format!(
                " qp={:.1}/{}/{} fill={fill:.2} motion={}/{}/{}/{} cplx={}/{}/{} iblk4={:.2} rc_reinit={}",
                a.qp_sum as f64 / n as f64,
                a.qp_min,
                a.qp_max,
                a.motion[0],
                a.motion[1],
                a.motion[2],
                a.motion[3],
                a.complex[0],
                a.complex[1],
                a.complex[2],
                a.iblk4_sum as f64 / n as f64 / 256.0,
                a.reinit
            );
        }
        out
    }
}

#[derive(Debug)]
struct Source {
    /// (received_at, estimate kbps), newest last, at most [`WINDOW`] old.
    samples: VecDeque<(Instant, u32)>,
    last: Sample,
    /// Start of the current overuse run (None = not overusing).
    overuse_since: Option<Instant>,
    /// The current overuse run already cut the target.
    overuse_cut: bool,
    /// Overuse samples since the last trace line.
    trace_overuse: u32,
    since: Instant,
    /// The target when this source joined a measured one, lowered by every
    /// later target the measured rules set (set by them if none): its fresh
    /// samples never raise the target above it.
    fresh_cap: Option<u32>,
}

impl Source {
    fn new(since: Instant) -> Self {
        Self {
            samples: VecDeque::new(),
            last: Sample::default(),
            overuse_since: None,
            overuse_cut: false,
            trace_overuse: 0,
            since,
            fresh_cap: None,
        }
    }

    fn newest(&self) -> Option<Instant> {
        self.samples.back().map(|&(t, _)| t)
    }

    fn peak(&self) -> u32 {
        self.samples.iter().map(|&(_, v)| v).max().unwrap_or(0)
    }

    fn restart(&mut self, now: Instant, kbps: u32) {
        self.samples.clear();
        self.samples.push_back((now, kbps));
    }

    fn covers_hold(&self, now: Instant) -> bool {
        self.samples
            .front()
            .is_some_and(|&(ts, _)| now.saturating_duration_since(ts) >= UP_HOLD)
    }

    fn lowest_in_hold(&self, now: Instant) -> u32 {
        self.samples
            .iter()
            .filter(|&&(ts, _)| now.saturating_duration_since(ts) <= UP_HOLD)
            .map(|&(_, v)| v)
            .min()
            .unwrap_or(0)
    }
}

#[derive(Debug)]
struct AutoBitrateController {
    sources: BTreeMap<SourceId, Source>,
    target_kbps: u32,
    /// The viewers' bitrate: the target's upper bound.
    ceiling_kbps: u32,
    /// When the target last moved (None = not since start).
    last_change: Option<Instant>,
}

impl AutoBitrateController {
    fn new(initial_kbps: u32) -> Self {
        Self {
            sources: BTreeMap::new(),
            target_kbps: initial_kbps,
            ceiling_kbps: DESIRED_ABSOLUTE_MAX_KBPS,
            last_change: None,
        }
    }

    #[cfg_attr(not(feature = "device"), allow(dead_code))]
    fn status(&self, target_bitrate_kbps: u32) -> proto::AutoBitrateStatus {
        if self.sources.is_empty() {
            return proto::AutoBitrateStatus {
                state: proto::AutoBitrateState::Probing as i32,
                target_bitrate_kbps,
                estimated_bitrate_kbps: 0,
            };
        }
        let estimated_bitrate_kbps = self.sources.values().map(Source::peak).min().unwrap_or(0);
        let congested = self
            .sources
            .values()
            .any(|s| s.last.overuse || s.last.loss_limited);
        let state = if congested {
            proto::AutoBitrateState::Congested
        } else if self.target_kbps >= self.ceiling_kbps {
            proto::AutoBitrateState::AtCeiling
        } else {
            proto::AutoBitrateState::Adapting
        };
        proto::AutoBitrateStatus {
            state: state as i32,
            target_bitrate_kbps,
            estimated_bitrate_kbps,
        }
    }

    fn set_ceiling(&mut self, ceiling_kbps: u32) {
        self.ceiling_kbps = ceiling_kbps.max(1);
        self.target_kbps = self.target_kbps.min(self.ceiling_kbps);
    }

    fn desired_kbps(&self) -> u32 {
        let ceiling = self.ceiling_kbps;
        (ceiling / 2 * 3)
            .max(ceiling + 2_000)
            .min(DESIRED_ABSOLUTE_MAX_KBPS)
    }

    fn budget(&self, id: SourceId) -> Budget {
        let peak = self.sources.get(&id).map_or(0, Source::peak);
        Budget {
            desired_kbps: self
                .desired_kbps()
                .min((self.target_kbps * (MAX_STEP / 2)).max(peak)),
            pacing_floor_kbps: self.target_kbps,
        }
    }

    /// [`FACTOR_PCT`] of an estimate, within the API bounds and the ceiling.
    fn candidate(&self, kbps: u32) -> u32 {
        (kbps / 100 * FACTOR_PCT)
            .max(MIN_KBPS)
            .min(self.ceiling_kbps)
    }

    /// Set the target by a measured rule (window, cut): it also caps every
    /// source still in its fresh second, so none can undo a cut (also when
    /// several start together, or a lone source cut itself).
    fn set_target(&mut self, kbps: u32, now: Instant) -> Option<u32> {
        for s in self.sources.values_mut() {
            if now.saturating_duration_since(s.since) < FRESH {
                s.fresh_cap = Some(s.fresh_cap.map_or(kbps, |c| c.min(kbps)));
            }
        }
        self.target_kbps = kbps;
        self.last_change = Some(now);
        Some(kbps)
    }

    /// Drop the stale sources; with none left (no measured source) the
    /// target is the guess again. True when that moved the target.
    fn expire(&mut self, now: Instant) -> bool {
        self.sources.retain(|_, s| {
            s.newest()
                .is_none_or(|t| now.saturating_duration_since(t) <= STALE)
        });
        let guess = GUESS_KBPS.min(self.ceiling_kbps);
        if !self.sources.is_empty() || self.target_kbps == guess {
            return false;
        }
        self.target_kbps = guess;
        self.last_change = None;
        true
    }

    fn record(&mut self, id: SourceId, sample: Sample, now: Instant) -> Option<u32> {
        let kbps = sample.estimate_bps / 1000;
        let loss_below = sample.loss_limited && self.candidate(kbps) < self.target_kbps;
        self.expire(now);
        if !self.sources.contains_key(&id) {
            let mut src = Source::new(now);
            src.fresh_cap = self
                .sources
                .values()
                .any(|s| now.saturating_duration_since(s.since) >= FRESH)
                .then_some(self.target_kbps);
            self.sources.insert(id, src);
        }
        let src = self.sources.get_mut(&id).expect("inserted above");
        let fresh = now.saturating_duration_since(src.since) < FRESH;
        let fresh_cap = src.fresh_cap.unwrap_or(u32::MAX);
        src.samples.push_back((now, kbps));
        while let Some(&(ts, _)) = src.samples.front() {
            if now.saturating_duration_since(ts) > WINDOW {
                src.samples.pop_front();
            } else {
                break;
            }
        }
        src.last = sample;
        src.trace_overuse += sample.overuse as u32;

        if loss_below {
            src.restart(now, kbps);
        }

        if !sample.overuse {
            src.overuse_since = None;
            src.overuse_cut = false;
        } else if let Some(acked) = sample.acked_bps.map(|b| b / 1000) {
            let since = *src.overuse_since.get_or_insert(now);
            if !src.overuse_cut && now.saturating_duration_since(since) >= OVERUSE_HOLD {
                src.overuse_cut = true;
                src.restart(now, acked);
                let candidate = self.candidate(acked);
                if candidate < self.target_kbps {
                    return self.set_target(candidate, now);
                }
            }
        }
        // A fresh source: straight to the candidate over the measured
        // sources, no hold, no step cap (its first numbers say where its
        // path is; the guess before them did not), never above its cap.
        if fresh {
            let peak = self.sources.values().map(Source::peak).min().unwrap_or(0);
            // The cap only limits raises: another source's fresh path may
            // have set the target above it.
            let candidate = self.candidate(peak).min(fresh_cap.max(self.target_kbps));
            if candidate == self.target_kbps {
                return None;
            }
            // Not set_target: the joiner's own samples do not cap it.
            self.target_kbps = candidate;
            self.last_change = Some(now);
            return Some(candidate);
        }
        self.decide(now)
    }

    /// The window rule over the live sources.
    fn decide(&mut self, now: Instant) -> Option<u32> {
        let peak = self.sources.values().map(Source::peak).min().unwrap_or(0);
        let candidate = self.candidate(peak);
        let current = self.target_kbps;

        if candidate < current {
            return self.set_target(candidate, now);
        }

        // Up: every source's samples must cover the hold, the target must
        // have held that long, and even the lowest sample in it must clear
        // the band.
        let covered = self.sources.values().all(|s| s.covers_hold(now));
        let settled = self
            .last_change
            .is_none_or(|t| now.saturating_duration_since(t) >= UP_HOLD);
        if !covered || !settled {
            return None;
        }
        let lowest = self
            .sources
            .values()
            .map(|s| s.lowest_in_hold(now))
            .min()
            .unwrap_or(0);
        let floor = self.candidate(lowest);
        let clears = floor as u64 * 100 > current as u64 * (100 + UP_BAND_PCT) as u64
            || (floor == self.ceiling_kbps && floor > current);
        if !clears {
            return None;
        }
        self.set_target(
            self.candidate(peak).min(current.saturating_mul(MAX_STEP)),
            now,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S1: SourceId = SourceId(1);
    const S2: SourceId = SourceId(2);

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    fn est(bps: u32) -> Sample {
        Sample {
            estimate_bps: bps,
            ..Default::default()
        }
    }

    /// A controller already at `target_kbps` under `ceiling_kbps`, with
    /// [`S1`] a measured source, no longer fresh at `t0` (its samples
    /// follow in the test).
    fn running(target_kbps: u32, ceiling_kbps: u32, t0: Instant) -> AutoBitrateController {
        let mut ctrl = AutoBitrateController::new(target_kbps);
        ctrl.set_ceiling(ceiling_kbps);
        ctrl.sources.insert(S1, Source::new(t0 - FRESH));
        ctrl
    }

    /// One plain estimate sample of source [`S1`].
    fn rec(ctrl: &mut AutoBitrateController, bps: u32, now: Instant) -> Option<u32> {
        ctrl.record(S1, est(bps), now)
    }

    /// Feed `bps` once a second over `from_s..=to_s`, returning the moves.
    fn feed(
        ctrl: &mut AutoBitrateController,
        t0: Instant,
        bps: u32,
        from_s: u64,
        to_s: u64,
    ) -> Vec<(u64, u32)> {
        (from_s..=to_s)
            .filter_map(|s| rec(ctrl, bps, at(t0, s * 1000)).map(|k| (s, k)))
            .collect()
    }

    #[test]
    fn a_collapsed_link_takes_the_target_to_the_api_minimum_and_back() {
        let t0 = Instant::now();
        let mut ctrl = running(2_000, 20_000, t0);
        assert_eq!(feed(&mut ctrl, t0, 60_000, 0, 6), [(0, MIN_KBPS)]);
        // From there the 4 x step cap climbs in four held steps.
        let moves = feed(&mut ctrl, t0, 30_000_000, 7, 30);
        assert_eq!(moves, [(10, 400), (13, 1_600), (16, 6_400), (19, 20_000)]);
    }

    #[test]
    fn a_single_probe_spike_while_throttled_does_not_raise() {
        let t0 = Instant::now();
        let mut ctrl = running(3_280, 20_000, t0);
        assert_eq!(feed(&mut ctrl, t0, 4_100_000, 0, 3), []);
        assert_eq!(feed(&mut ctrl, t0, 1_400_000, 4, 4), []);
        // One 7 Mbps probe result: the window maximum jumps to 5.6 Mbps,
        // but the last 3 s hold 1.4 Mbps samples.
        assert_eq!(rec(&mut ctrl, 7_049_000, at(t0, 5_000)), None);
        assert_eq!(feed(&mut ctrl, t0, 1_400_000, 6, 11), []);
        // The spike ages out of the window: down to 0.8 x the estimate.
        assert_eq!(rec(&mut ctrl, 1_400_000, at(t0, 11_500)), Some(1_120));
    }

    #[test]
    fn a_dip_during_the_hold_delays_the_raise() {
        let t0 = Instant::now();
        let mut ctrl = running(10_000, 60_000, t0);
        assert_eq!(feed(&mut ctrl, t0, 15_000_000, 0, 2), []); // 12000: +20 %
        assert_eq!(feed(&mut ctrl, t0, 13_000_000, 3, 3), []); // 10400: in band
        assert_eq!(feed(&mut ctrl, t0, 15_000_000, 4, 6), []);
        assert_eq!(feed(&mut ctrl, t0, 15_000_000, 7, 7), [(7, 12_000)]);
    }

    #[test]
    fn raising_the_ceiling_climbs_to_it_even_within_the_band() {
        let t0 = Instant::now();
        let mut ctrl = running(18_000, 20_000, t0);
        // 20000 is only 11 % above 18000, but it is the ceiling.
        assert_eq!(feed(&mut ctrl, t0, 50_000_000, 0, 3), [(3, 20_000)]);
    }

    fn ov(bps: u32, acked_bps: u32) -> Sample {
        Sample {
            estimate_bps: bps,
            acked_bps: Some(acked_bps),
            overuse: true,
            ..Default::default()
        }
    }

    #[test]
    fn a_silent_source_drops_out_of_the_minimum() {
        let t0 = Instant::now();
        let mut ctrl = AutoBitrateController::new(GUESS_KBPS);
        ctrl.set_ceiling(20_000);
        assert_eq!(ctrl.record(S2, est(10_000_000), t0), Some(8_000));
        // S2 goes quiet; S1 alone may raise once S2 is stale and the
        // hold is covered.
        let moves: Vec<_> = (1..=8)
            .filter_map(|s| {
                ctrl.record(S1, est(80_000_000), at(t0, s * 1000))
                    .map(|k| (s, k))
            })
            .collect();
        assert_eq!(moves, [(4, 20_000)]);
    }

    #[test]
    fn sustained_overuse_cuts_to_the_acked_rate_at_once() {
        let t0 = Instant::now();
        let mut ctrl = running(20_000, 20_000, t0);
        assert_eq!(feed(&mut ctrl, t0, 60_000_000, 0, 5), []);
        // The link shrinks to 8 Mbit/s: the estimate is still high, the
        // receiver gets ~8 Mbps.
        let ms = 5_000 + OVERUSE_HOLD.as_millis() as u64;
        assert_eq!(
            ctrl.record(S1, ov(50_000_000, 8_000_000), at(t0, 5_100)),
            None
        );
        assert_eq!(
            ctrl.record(S1, ov(50_000_000, 8_000_000), at(t0, ms + 100)),
            Some(6_400)
        );
        // Once per run: still overusing, no further cut.
        assert_eq!(
            ctrl.record(S1, ov(50_000_000, 6_000_000), at(t0, ms + 200)),
            None
        );
        // The old high estimate no longer counts: no raise while the
        // estimate comes down.
        assert_eq!(feed(&mut ctrl, t0, 30_000_000, 6, 8), []);
    }

    #[test]
    fn a_short_overuse_blip_does_not_cut() {
        let t0 = Instant::now();
        let mut ctrl = running(20_000, 20_000, t0);
        assert_eq!(feed(&mut ctrl, t0, 80_000_000, 0, 5), []);
        // The post-probe blip on a clean LAN: acked is just the encoder
        // rate, far below the target.
        let end = 5_000 + OVERUSE_HOLD.as_millis() as u64 - 50;
        for ms in (5_000..end).step_by(100) {
            assert_eq!(ctrl.record(S1, ov(80_000_000, 3_000_000), at(t0, ms)), None);
        }
        assert_eq!(rec(&mut ctrl, 80_000_000, at(t0, end)), None);
        assert_eq!(feed(&mut ctrl, t0, 80_000_000, 6, 12), []);
        assert_eq!(ctrl.target_kbps, 20_000);
    }

    #[test]
    fn the_probe_budget_follows_the_path_below_the_ceiling() {
        let t0 = Instant::now();
        let mut ctrl = running(2_000, 20_000, t0);
        // (A new connection starts from desired_kbps(): the ceiling's.)
        // Link-bound: the floor, MAX_STEP / 2 x target, lets the probe
        // (2 x desired) reach the largest raise.
        rec(&mut ctrl, 2_500_000, t0);
        assert_eq!(
            ctrl.budget(S1),
            Budget {
                desired_kbps: 4_000,
                pacing_floor_kbps: 2_000
            }
        );
        // A probe result in the window: 2 x it is the next probe.
        rec(&mut ctrl, 8_700_000, at(t0, 1_000));
        assert_eq!(ctrl.budget(S1).desired_kbps, 8_700);
        // A clean link: the parked estimate is above the ceiling's budget.
        rec(&mut ctrl, 60_000_000, at(t0, 2_000));
        assert_eq!(ctrl.budget(S1).desired_kbps, 30_000);
    }

    #[test]
    fn a_loss_limited_estimate_below_the_target_lowers_it_at_once() {
        let t0 = Instant::now();
        let mut ctrl = running(2_000, 20_000, t0);
        assert_eq!(feed(&mut ctrl, t0, 8_700_000, 0, 3), [(3, 6_960)]);
        // The 8.7 Mbps samples are still in the window.
        let lossy = Sample {
            estimate_bps: 3_000_000,
            loss_limited: true,
            ..Default::default()
        };
        assert_eq!(ctrl.record(S1, lossy, at(t0, 5_500)), Some(2_400));
    }

    #[test]
    fn a_new_source_sets_the_target_directly_for_a_second() {
        let t0 = Instant::now();
        let mut ctrl = AutoBitrateController::new(GUESS_KBPS);
        ctrl.set_ceiling(20_000);
        // str0m's first probe result on a 4 Mbit/s link: no hold, no step cap.
        assert_eq!(rec(&mut ctrl, 2_950_000, t0), Some(2_320));
        // After the first second the raise rules apply as before.
        assert_eq!(feed(&mut ctrl, t0, 6_000_000, 1, 3), []);
        // A LAN join: the first probe result reads low, the second one
        // 70 ms later goes straight to the ceiling.
        let mut ctrl = AutoBitrateController::new(GUESS_KBPS);
        ctrl.set_ceiling(20_000);
        assert_eq!(rec(&mut ctrl, 12_491_000, t0), Some(9_920));
        assert_eq!(rec(&mut ctrl, 58_754_000, at(t0, 70)), Some(20_000));
    }

    #[test]
    fn without_a_measured_source_the_target_is_the_guess() {
        let t0 = Instant::now();
        let mut ctrl = running(20_000, 20_000, t0);
        assert_eq!(feed(&mut ctrl, t0, 60_000_000, 0, 2), []);
        // The viewer went silent: stale after 3 s, the guess again.
        assert!(!ctrl.expire(at(t0, 5_000)));
        assert!(ctrl.expire(at(t0, 5_100)));
        assert_eq!(ctrl.target_kbps, GUESS_KBPS);
        // A reload's first sample sets the target directly.
        assert_eq!(ctrl.record(S2, est(3_000_000), at(t0, 6_000)), Some(2_400));
    }

    #[test]
    fn a_joiner_moves_the_target_with_its_first_measurement_only() {
        let t0 = Instant::now();
        let mut ctrl = running(20_000, 20_000, t0);
        assert_eq!(feed(&mut ctrl, t0, 45_000_000, 0, 20), []);
        // A LAN joiner (its first probe result) costs the viewer nothing.
        assert_eq!(ctrl.record(S2, est(58_000_000), at(t0, 20_300)), None);
        // A joiner on 4 Mbit/s: the target follows its first sample at once
        // (before it, the joiner fed nothing: str0m had no estimate yet).
        let s3 = SourceId(3);
        assert_eq!(ctrl.record(s3, est(3_684_000), at(t0, 20_400)), Some(2_880));
        // Its fresh second follows its samples up and down, then the hold rules.
        assert_eq!(ctrl.record(s3, est(3_734_000), at(t0, 20_600)), Some(2_960));
        assert_eq!(ctrl.record(s3, est(5_000_000), at(t0, 21_500)), None);
    }

    #[test]
    fn a_joiner_never_undoes_a_cut_made_after_it_joined() {
        let t0 = Instant::now();
        let mut ctrl = running(20_000, 20_000, t0);
        assert_eq!(feed(&mut ctrl, t0, 45_000_000, 0, 5), []);
        // A LAN joiner at 20000.
        assert_eq!(ctrl.record(S2, est(58_000_000), at(t0, 5_000)), None);
        // The measured viewer's link shrinks: an overuse run cuts to 0.8 x acked.
        for ms in [5_100, 5_200, 5_300] {
            assert_eq!(ctrl.record(S1, ov(45_000_000, 4_000_000), at(t0, ms)), None);
        }
        assert_eq!(
            ctrl.record(S1, ov(45_000_000, 4_000_000), at(t0, 5_400)),
            Some(3_200)
        );
        // One high estimate: the hold refuses it.
        assert_eq!(rec(&mut ctrl, 30_000_000, at(t0, 5_500)), None);
        // The joiner's next fresh sample keeps the cut.
        assert_eq!(ctrl.record(S2, est(58_000_000), at(t0, 5_600)), None);
        assert_eq!(ctrl.target_kbps, 3_200);
    }

    const FRAME: Duration = Duration::from_micros(16_667);

    /// Feed `frames` input frames of `bytes` each to `bucket` at 60 fps from
    /// frame index `from`, returning which were admitted.
    fn frames(
        bucket: &mut OutputBucket,
        t0: Instant,
        out: &mut u64,
        from: u32,
        sizes: &[u64],
        link_bound: bool,
    ) -> Vec<bool> {
        let kf = std::sync::atomic::AtomicBool::new(false);
        sizes
            .iter()
            .enumerate()
            .map(|(i, &bytes)| {
                let now = t0 + FRAME * (from + i as u32);
                let admitted = bucket
                    .admit(now, *out, 1_500, FRAME, link_bound, &kf)
                    .is_some();
                if admitted {
                    *out += bytes; // encoded right after it was submitted
                }
                admitted
            })
            .collect()
    }

    #[test]
    fn the_bucket_skips_input_until_a_burst_has_drained_at_the_target() {
        let t0 = Instant::now();
        let (mut bucket, mut out) = (OutputBucket::default(), 0);
        // A 1500 kbps target is 3125 B per frame at 60 fps; frames at 80 %
        // of it never skip.
        assert!(frames(&mut bucket, t0, &mut out, 0, &[2_500; 60], true)
            .iter()
            .all(|&a| a));
        // A 60 KB scene-change frame: 54 KB over the 6.25 KB allowance take
        // 0.29 s at 187.5 KB/s, i.e. the next 17 frames are skipped.
        let mut sizes = vec![60_000];
        sizes.extend([2_500; 30]);
        let admitted = frames(&mut bucket, t0, &mut out, 60, &sizes, true);
        let skipped = admitted.iter().filter(|&&a| !a).count();
        assert_eq!(skipped, 17);
        assert!(admitted[1..=17].iter().all(|&a| !a));
        assert!(admitted[18..].iter().all(|&a| a));
    }

    #[test]
    fn the_bucket_never_skips_at_the_ceiling_and_keeps_no_debt_from_there() {
        let t0 = Instant::now();
        let (mut bucket, mut out) = (OutputBucket::default(), 0);
        let admitted = frames(&mut bucket, t0, &mut out, 0, &[240_000; 30], false);
        assert!(admitted.iter().all(|&a| a));
        // An empty frame at the ceiling, then the target drops below it: the
        // 7.2 MB sent at the ceiling are not charged to the new target.
        assert_eq!(frames(&mut bucket, t0, &mut out, 30, &[0], false), [true]);
        assert_eq!(frames(&mut bucket, t0, &mut out, 31, &[0], true), [true]);
    }

    #[test]
    fn a_skipped_frame_keeps_the_keyframe_request_for_the_next_submitted_one() {
        let t0 = Instant::now();
        let mut bucket = OutputBucket::default();
        let kf = std::sync::atomic::AtomicBool::new(false);
        assert_eq!(bucket.admit(t0, 0, 1_500, FRAME, true, &kf), Some(false));
        // That frame came out as 100 KB; a keyframe request arrives.
        kf.store(true, Relaxed);
        assert_eq!(
            bucket.admit(t0 + FRAME, 100_000, 1_500, FRAME, true, &kf),
            None
        );
        assert!(kf.load(Relaxed), "a skip must not consume the request");
        // 0.6 s later the 100 KB have drained: this frame takes the IDR.
        let later = t0 + Duration::from_millis(600);
        assert_eq!(
            bucket.admit(later, 100_000, 1_500, FRAME, true, &kf),
            Some(true)
        );
        assert!(!kf.load(Relaxed));
        assert_eq!(
            bucket.admit(later + FRAME, 100_000, 1_500, FRAME, true, &kf),
            Some(false)
        );
    }
}
