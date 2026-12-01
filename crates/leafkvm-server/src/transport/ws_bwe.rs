// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Bandwidth estimation for the realtime WebSocket plane ([`super::realtime`]).
//!
//! WebRTC viewers feed the auto-bitrate controller
//! ([`crate::media::auto_bitrate`]) with str0m's GoogCC estimate; this is
//! the same kind of estimate built from what a TCP sender can observe: the
//! cumulative acks the client sends after every received frame, read off
//! the realtime ack ledger (enqueue time and size of every covered message).
//!
//! # Signals (per ack)
//!
//! - **Queueing delay** `q = rtt − base`: `rtt` is the ack round trip of
//!   the newest covered message, `base` the ledger's windowed minimum
//!   round trip (fed by acks and by WebSocket pongs, which the browser's
//!   network stack answers without JS and without a frame's size in it).
//! - **Train rate** `r`: messages are enqueued as whole bursts, so from the
//!   moment the bottleneck can start on one (it got there, `enqueue +
//!   base`, and everything before it was acked) to its ack is its
//!   serialization time. A message that had to wait for the previous ack
//!   continues the current *train*; `r = train bytes / (ack − train
//!   start)`. `r` never exceeds the bottleneck rate: an underestimated
//!   `base` and receiver delays only lengthen the interval. Per-ack rates
//!   would not do: after a TCP loss the receiver gets several frames at
//!   once and acks them 0.1 ms apart (rates of 1–2 Gbit/s measured on an
//!   8 Mbit/s link); the train spans the stall, so the burst averages out.
//!
//! # Rule
//!
//! ```text
//! sample   r of a train of >= MIN_SAMPLE_BYTES
//! overuse  q > Q_HIGH on OVERUSE_ACKS consecutive acks, not falling across them
//!          (an IDR drains: q falls frame by frame and never trips it)
//! cut      on overuse: est = r (the current train IS the link rate while a queue stands);
//!          on a realtime gate event: est = min(est, r of the current train, else acked rate)
//! raise    otherwise est = max(est, r)
//! hold     anything else, including a static screen (application-limited)
//! ```
//!
//! There is no back-off factor: the controller already targets 0.8 × the
//! estimate and the encoder fills only 0.2–0.5 × its target, so a queue
//! drains at once at est = link rate.
//!
//! Nothing but evidence of a queue lowers the estimate, so a static desktop
//! (frames of a few hundred bytes, no samples) holds it, flagged
//! application-limited. Growth relies on trains of at least
//! [`MIN_SAMPLE_BYTES`] (IDRs, standing queues, or large motion frames); a
//! static screen after a link lift holds the lower estimate until motion
//! resumes.
//!
//! # Trace
//!
//! One `ws-bwe` line per second and connection at trace level:
//! `RUST_LOG=info,leafkvm_server::transport::ws_bwe=trace`.

use std::time::{Duration, Instant};

use tracing::trace;

use crate::media::auto_bitrate::{self, Sample, SourceId};

/// Queueing delay threshold above which acks count towards overuse.
const Q_HIGH: Duration = Duration::from_millis(50);
/// Consecutive acks above [`Q_HIGH`] (with q not falling) that make overuse.
const OVERUSE_ACKS: usize = 3;
/// Minimum train size to emit a bandwidth sample: token buckets let their
/// burst through at line rate, so smaller trains overestimate shaped links.
const MIN_SAMPLE_BYTES: usize = 32 * 1024;
const ACKED_WINDOW: Duration = Duration::from_millis(500);
/// Report to the controller at most this often on a change …
const REPORT_MIN_INTERVAL: Duration = Duration::from_millis(250);
/// … and at least this often regardless (the controller's window refeed;
/// while overusing, every [`auto_bitrate::OVERUSE_SAMPLE`] and on each
/// overuse edge, as the WebRTC feeder does).
const REFEED_INTERVAL: Duration = Duration::from_secs(1);
/// A change smaller than this (relative) waits for the refeed.
const REPORT_CHANGE: f64 = 0.05;

/// What one ack covered, from the ledger.
#[derive(Debug, Clone, Copy)]
pub struct AckInfo {
    /// Encoded bytes of the newly acked messages.
    pub bytes: usize,
    /// Enqueue time of the oldest newly acked message.
    pub first_sent: Instant,
    /// Ack round trip of the newest newly acked message.
    pub rtt: Duration,
}

fn report(source: SourceId, sample: Sample) {
    auto_bitrate::record_sample(source, sample);
}

/// One video subscription's estimator; also its source in the
/// auto-bitrate controller (forgotten on drop, i.e. on unsubscribe or when
/// the connection closes).
#[derive(Debug)]
pub struct WsBwe {
    source: SourceId,
    /// None until the first sample.
    estimate_bps: Option<f64>,
    last_ack: Option<Instant>,
    /// (start, bytes) of the current train.
    train: Option<(Instant, usize)>,
    /// Rate of the current train once it reached [`MIN_SAMPLE_BYTES`].
    train_bps: Option<f64>,
    /// Queueing delays of the last [`OVERUSE_ACKS`] acks, newest last.
    recent_q: Vec<Duration>,
    overuse: bool,
    /// Acked bytes: (window start, bytes in it) for the current
    /// [`ACKED_WINDOW`], and the rate of the previous one.
    acked_cur: (Option<Instant>, usize),
    acked_prev_bps: f64,
    last_report: Option<(Instant, Sample)>,
    // Trace-only, for the per-second line.
    last_trace: Option<Instant>,
    max_r_bps: f64,
    last_q: Duration,
    cuts: u32,
}

impl Drop for WsBwe {
    fn drop(&mut self) {
        auto_bitrate::forget(self.source);
    }
}

impl WsBwe {
    pub fn new() -> Self {
        Self {
            source: SourceId::new(),
            estimate_bps: None,
            last_ack: None,
            train: None,
            train_bps: None,
            recent_q: Vec::new(),
            overuse: false,
            acked_cur: (None, 0),
            acked_prev_bps: 0.0,
            last_report: None,
            last_trace: None,
            max_r_bps: 0.0,
            last_q: Duration::ZERO,
            cuts: 0,
        }
    }

    /// Process one ack (`base` = the ledger's minimum round trip).
    pub fn on_ack(&mut self, now: Instant, ack: AckInfo, base: Duration) {
        self.count_acked(now, ack.bytes);
        let q = ack.rtt.saturating_sub(base);
        self.last_q = q;

        // Train: continue it if the first covered message had to wait for
        // the previous ack, else start a new one where the bottleneck could
        // first start on this message.
        let ready = ack.first_sent + base;
        let backlogged = self.last_ack.is_some_and(|prev| prev > ready);
        let (start, bytes) = match (self.train, backlogged) {
            (Some((start, bytes)), true) => (start, bytes + ack.bytes),
            _ => (ready.min(now), ack.bytes),
        };
        self.train = Some((start, bytes));
        self.last_ack = Some(now);
        let span = now.saturating_duration_since(start);
        let r = (bytes >= MIN_SAMPLE_BYTES && !span.is_zero())
            .then(|| bytes as f64 * 8.0 / span.as_secs_f64());
        if !backlogged {
            self.train_bps = None;
        }
        if r.is_some() {
            self.train_bps = r;
        }

        if self.recent_q.len() == OVERUSE_ACKS {
            self.recent_q.remove(0);
        }
        self.recent_q.push(q);
        self.overuse = self.recent_q.len() == OVERUSE_ACKS
            && self.recent_q.iter().all(|&q| q > Q_HIGH)
            && self.recent_q[OVERUSE_ACKS - 1] >= self.recent_q[0];
        let Some(r) = r else { return };
        self.max_r_bps = self.max_r_bps.max(r);
        match self.estimate_bps {
            Some(e) if self.overuse && r < e => {
                self.estimate_bps = Some(r);
                self.cuts += 1;
            }
            Some(e) if r <= e => {}
            _ => self.estimate_bps = Some(r),
        }
    }

    /// The realtime gate engaged (severe congestion): the estimate must not
    /// stay above the rate that just filled the window.
    pub fn on_gate(&mut self, now: Instant) {
        let measured = self.train_bps.unwrap_or_else(|| self.acked_bps(now));
        if measured > 0.0 && self.estimate_bps.is_none_or(|e| measured < e) {
            self.estimate_bps = Some(measured);
            self.cuts += 1;
        }
    }

    fn count_acked(&mut self, now: Instant, bytes: usize) {
        match self.acked_cur.0 {
            Some(start) if now.saturating_duration_since(start) < ACKED_WINDOW => {
                self.acked_cur.1 += bytes;
            }
            Some(start) => {
                let span = now.saturating_duration_since(start).as_secs_f64();
                self.acked_prev_bps = self.acked_cur.1 as f64 * 8.0 / span;
                self.acked_cur = (Some(now), bytes);
            }
            None => self.acked_cur = (Some(now), bytes),
        }
    }

    /// Acked rate over the last complete [`ACKED_WINDOW`] (or the current
    /// one, once it is half full and higher).
    fn acked_bps(&self, now: Instant) -> f64 {
        let cur = self.acked_cur.0.map_or(0.0, |start| {
            let span = now.saturating_duration_since(start).as_secs_f64();
            if span >= ACKED_WINDOW.as_secs_f64() / 2.0 {
                self.acked_cur.1 as f64 * 8.0 / span
            } else {
                0.0
            }
        });
        cur.max(self.acked_prev_bps)
    }

    /// Current estimate as a controller sample (`None` before the first
    /// sample). The controller cuts to `acked_bps` on sustained overuse; while
    /// application-limited, the 500 ms acked window reflects our own output
    /// (and bunched acks can read high), which would ratchet the target down
    /// on successive cuts. During overuse we therefore report `estimate` (the
    /// backlogged delivery rate); otherwise `acked_bps` is capped at `estimate`.
    pub fn sample(&self, now: Instant) -> Option<Sample> {
        let estimate = self.estimate_bps?;
        let acked = self.acked_bps(now);
        let bps = |b: f64| b.min(u32::MAX as f64) as u32;
        let reported = if self.overuse { estimate } else { acked };
        Some(Sample {
            estimate_bps: bps(estimate),
            acked_bps: Some(bps(reported.min(estimate))),
            overuse: self.overuse,
            // The encoder never fills its target; below half the estimate
            // the link is not what limits the rate.
            alr: acked < estimate / 2.0,
            loss_limited: false,
        })
    }

    pub fn feed(&mut self, now: Instant) {
        if let Some(sample) = self.poll(now) {
            report(self.source, sample);
        }
    }

    /// The sample to report, if due: on an overuse edge, every
    /// [`auto_bitrate::OVERUSE_SAMPLE`] while overusing, when the estimate
    /// moved by more than [`REPORT_CHANGE`] (at most every
    /// [`REPORT_MIN_INTERVAL`]), or once [`REFEED_INTERVAL`] passed.
    fn poll(&mut self, now: Instant) -> Option<Sample> {
        let sample = self.sample(now)?;
        let due = match self.last_report {
            None => true,
            Some((at, last)) => {
                let since = now.saturating_duration_since(at);
                let moved = (sample.estimate_bps as f64 - last.estimate_bps as f64).abs()
                    > last.estimate_bps as f64 * REPORT_CHANGE;
                sample.overuse != last.overuse
                    || (sample.overuse && since >= auto_bitrate::OVERUSE_SAMPLE)
                    || since >= REFEED_INTERVAL
                    || (moved && since >= REPORT_MIN_INTERVAL)
            }
        };
        if due {
            self.last_report = Some((now, sample));
        }
        due.then_some(sample)
    }

    /// One trace line per second (no-op otherwise), with the ledger/gate
    /// state alongside.
    pub fn trace_line(
        &mut self,
        now: Instant,
        base: Duration,
        inflight: usize,
        dropped: u64,
        backlogged: bool,
    ) {
        if self
            .last_trace
            .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(1))
        {
            return;
        }
        self.last_trace = Some(now);
        let s = self.sample(now);
        // The network fields on this source's abr-trace bracket; the line
        // itself comes from whichever source ticks first in a second.
        auto_bitrate::abr_trace::note(self.source, || {
            format!(
                "ws rmax={} base_ms={:.1} q_ms={:.1} cuts={} inflight={inflight} dropped={dropped} bp={}",
                (self.max_r_bps / 1000.0) as u64,
                base.as_secs_f64() * 1000.0,
                self.last_q.as_secs_f64() * 1000.0,
                self.cuts,
                backlogged as u8,
            )
        });
        auto_bitrate::abr_trace::tick();
        trace!(
            "ws-bwe est={} acked={} rmax={} base_ms={:.1} q_ms={:.1} state={} cuts={} inflight={inflight} dropped={dropped} bp={} target={}",
            s.map_or(0, |s| s.estimate_bps / 1000),
            (self.acked_bps(now) / 1000.0) as u64,
            (self.max_r_bps / 1000.0) as u64,
            base.as_secs_f64() * 1000.0,
            self.last_q.as_secs_f64() * 1000.0,
            match s {
                None => "none",
                Some(s) if s.overuse => "overuse",
                Some(s) if s.alr => "alr",
                Some(_) => "normal",
            },
            self.cuts,
            backlogged as u8,
            crate::media::video::bitrate_kbps(),
        );
        self.max_r_bps = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_micros(16_667);
    const BASE: Duration = Duration::from_millis(2);

    /// A FIFO bottleneck of `bps` behind `BASE` of round trip, fed with one
    /// burst per frame at 60 fps; the client acks each frame once it is
    /// through.
    struct Link {
        t0: Instant,
        bps: f64,
        /// When the bottleneck finishes what it has (relative to t0).
        busy_until: Duration,
        /// Send time of the next frame.
        now: Duration,
    }

    impl Link {
        fn new(bps: f64) -> Self {
            Link {
                t0: Instant::now(),
                bps,
                busy_until: Duration::ZERO,
                now: Duration::ZERO,
            }
        }

        /// Queue `bytes` at the bottleneck at `sent`; returns the ack time.
        fn through(&mut self, sent: Duration, bytes: usize) -> Duration {
            let start = self.busy_until.max(sent + BASE / 2);
            self.busy_until = start + Duration::from_secs_f64(bytes as f64 * 8.0 / self.bps);
            self.busy_until + BASE / 2
        }

        /// Send `n` frames of `bytes`, feeding each ack.
        fn run(&mut self, bwe: &mut WsBwe, n: usize, bytes: usize) {
            for _ in 0..n {
                let sent = self.now;
                let acked = self.through(sent, bytes);
                bwe.on_ack(
                    self.t0 + acked,
                    AckInfo {
                        bytes,
                        first_sent: self.t0 + sent,
                        rtt: acked - sent,
                    },
                    BASE,
                );
                self.now += FRAME;
            }
        }

        fn est(&self, bwe: &WsBwe) -> f64 {
            bwe.estimate_bps.unwrap()
        }
    }

    fn near(x: f64, want: f64, lo: f64, hi: f64) {
        assert!(x >= lo * want && x <= hi * want, "{x} vs {want}");
    }

    #[test]
    fn the_subscribe_idr_measures_a_clean_link() {
        let mut bwe = WsBwe::new();
        let mut link = Link::new(100e6);
        link.run(&mut bwe, 1, 150_000);
        link.run(&mut bwe, 600, 15_000);
        near(link.est(&bwe), 100e6, 0.95, 1.001);
        assert_eq!(bwe.cuts, 0);
    }

    #[test]
    fn a_standing_queue_cuts_to_the_link_rate() {
        let mut bwe = WsBwe::new();
        let mut link = Link::new(20e6);
        link.run(&mut bwe, 1, 150_000);
        link.run(&mut bwe, 60, 3_000);
        near(link.est(&bwe), 20e6, 0.95, 1.001);
        // The link drops to 4 Mbit/s under a 7.7 Mbit/s stream.
        link.bps = 4e6;
        link.run(&mut bwe, 30, 16_000);
        assert!(bwe.overuse && bwe.cuts > 0);
        near(link.est(&bwe), 4e6, 0.95, 1.001);
    }

    #[test]
    fn a_static_screen_holds_the_estimate() {
        let mut bwe = WsBwe::new();
        let mut link = Link::new(20e6);
        link.run(&mut bwe, 1, 150_000);
        let est = link.est(&bwe);
        // A minute of tiny frames: no samples, no overuse, no movement.
        link.run(&mut bwe, 3600, 400);
        assert_eq!(link.est(&bwe), est);
        let sample = bwe.sample(link.t0 + link.now).unwrap();
        assert!(sample.alr && !sample.overuse);
    }

    #[test]
    fn an_idr_drain_is_not_overuse() {
        let mut bwe = WsBwe::new();
        let mut link = Link::new(8e6);
        link.run(&mut bwe, 1, 100_000);
        link.run(&mut bwe, 120, 9_000);
        // 150 KB at 8 Mbit/s: ~9 frames queue behind it (q up to 150 ms),
        // but the queue only drains.
        link.run(&mut bwe, 1, 150_000);
        link.run(&mut bwe, 120, 9_000);
        assert_eq!(bwe.cuts, 0);
        near(link.est(&bwe), 8e6, 0.95, 1.001);
    }

    #[test]
    fn a_large_frame_shows_a_lift() {
        let mut bwe = WsBwe::new();
        let mut link = Link::new(4e6);
        link.run(&mut bwe, 1, 100_000);
        link.run(&mut bwe, 60, 3_000);
        link.bps = 20e6;
        link.run(&mut bwe, 120, 3_000);
        link.run(&mut bwe, 1, 44_000);
        near(link.est(&bwe), 20e6, 0.95, 1.001);
    }

    #[test]
    fn bunched_acks_after_a_stall_do_not_inflate() {
        let mut bwe = WsBwe::new();
        let mut link = Link::new(8e6);
        link.run(&mut bwe, 1, 100_000);
        link.run(&mut bwe, 60, 3_000);
        // A 90 ms receive stall (TCP loss recovery), then five 10 KB frames
        // acked 0.1 ms apart.
        let t = link.t0 + link.now;
        for i in 0..5u32 {
            let sent = t + FRAME * i;
            let at = t + Duration::from_millis(90) + Duration::from_micros(100) * i;
            bwe.on_ack(
                at,
                AckInfo {
                    bytes: 10_000,
                    first_sent: sent,
                    rtt: at - sent,
                },
                BASE,
            );
        }
        assert!(link.est(&bwe) <= 8e6 * 1.01, "{}", link.est(&bwe));
    }

    #[test]
    fn a_gate_event_cuts_to_the_acked_rate_at_once() {
        let mut bwe = WsBwe::new();
        let mut link = Link::new(50e6);
        link.run(&mut bwe, 1, 150_000);
        link.run(&mut bwe, 120, 20_000); // 9.6 Mbit/s acked, no train
        bwe.on_gate(link.t0 + link.now);
        near(link.est(&bwe), 9.6e6, 0.9, 1.1);
    }

    #[test]
    fn an_overuse_does_not_report_our_own_output_as_acked() {
        let mut bwe = WsBwe::new();
        let mut link = Link::new(20e6);
        link.run(&mut bwe, 1, 150_000);
        link.run(&mut bwe, 60, 3_000);
        let est = link.est(&bwe);
        // Eight frames held back by a TCP sender, each a little longer.
        let t = link.t0 + link.now;
        for k in 0..8u32 {
            let sent = t + FRAME * k;
            let at = sent + BASE + Duration::from_millis(60 + 5 * k as u64);
            bwe.on_ack(
                at,
                AckInfo {
                    bytes: 3_000,
                    first_sent: sent,
                    rtt: at - sent,
                },
                BASE,
            );
        }
        let s = bwe.sample(t + FRAME * 8).unwrap();
        assert!(s.overuse);
        assert_eq!(s.acked_bps.unwrap() as f64, est.floor());
    }

    #[test]
    fn overuse_is_reported_at_the_controllers_resolution() {
        let mut bwe = WsBwe::new();
        let mut link = Link::new(20e6);
        link.run(&mut bwe, 1, 150_000);
        link.run(&mut bwe, 60, 3_000);
        let t = link.t0 + link.now;
        assert!(bwe.poll(t).is_some_and(|s| !s.overuse));
        // The link shrinks under the stream: the overuse edge reports at
        // once, then every OVERUSE_SAMPLE (not only once a second), with
        // the acked rate capped at the estimate.
        link.bps = 4e6;
        let mut reports = Vec::new();
        for _ in 0..30 {
            link.run(&mut bwe, 1, 16_000);
            if let Some(s) = bwe.poll(link.t0 + link.now) {
                reports.push((link.now, s));
            }
        }
        let first = reports.iter().position(|(_, s)| s.overuse).unwrap();
        assert!(reports[first..].iter().all(|(_, s)| s.overuse));
        assert!(reports[first..].len() >= 4, "{reports:?}");
        for w in reports[first..].windows(2) {
            assert!(w[1].0 - w[0].0 <= auto_bitrate::OVERUSE_SAMPLE + FRAME);
        }
        let (_, last) = reports.last().unwrap();
        assert!(last.acked_bps.unwrap() <= last.estimate_bps);
    }
}
