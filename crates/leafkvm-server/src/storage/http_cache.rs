// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Read cache for HTTP virtual media between the NBD device and the remote
//! image.
//!
//! Stores non-overlapping HTTP range responses (*runs*) in a `BTreeMap` keyed
//! by start offset. Sequential streams double their run length up to an
//! adaptive cap (sized so half a run outlasts an RTT, keeping the midpoint
//! read-ahead trigger feeding the link) and trigger read-ahead past each run's
//! midpoint once [`SPECULATE_AFTER`] bytes are delivered. [`CONCURRENT_FETCHES`]
//! reserves one connection for misses ahead of [`AHEAD_FETCHES`] speculative
//! fetches; fetches run to completion. Eviction drops fully consumed finished
//! runs first (the kernel page cache already holds them), then LRU (never
//! pinned or in-flight runs). [`CachedBackend::warm_up`] pins the image head
//! and tail.

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use tiny_nbd::BlockBackend;
use tokio::sync::{watch, Semaphore};
use tracing::warn;

use super::stats::CounterRate;

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;
/// Length of the run a miss creates (unless it continues a chain).
const FIRST_RUN: usize = 512 * KIB;
/// Bytes a chain must have delivered before read-ahead speculates on it.
const SPECULATE_AFTER: u64 = MIB as u64;
/// Bounds of the run cap: the largest run a chain grows to.
const MIN_RUN: usize = MIB;
const MAX_RUN: usize = 4 * MIB;
/// The cap covers this many round trips' worth of the link rate.
const CAP_ROUND_TRIPS: f64 = 2.5;
/// The cap is a multiple of this.
const CAP_GRANULE: usize = 64 * KIB;
/// TTFB samples the cap's median is taken over.
const TTFB_SAMPLES: usize = 8;
/// Runs at least this long measure the link rate.
const RATE_MIN_LEN: usize = 512 * KIB;
/// Pinned head and tail of the image, at most a quarter of the budget.
const HEAD: usize = 4 * MIB;
const TAIL: usize = 2 * MIB;
/// Speculative requests (read-ahead, warm-up) in flight at once.
const AHEAD_FETCHES: usize = 2;
/// HTTP requests in flight at once: one more than [`AHEAD_FETCHES`], so
/// a miss always finds a connection.
pub(super) const CONCURRENT_FETCHES: usize = AHEAD_FETCHES + 1;

const DEFAULT_BUDGET_MIB: u32 = 24;
const MIN_BUDGET_MIB: u32 = 8;
const MAX_BUDGET_MIB: u32 = 64;

/// The cache budget in bytes for config `http_media_cache_mib`.
pub(super) fn budget_bytes(mib: Option<u32>) -> usize {
    let mib = match mib {
        None | Some(0) => DEFAULT_BUDGET_MIB,
        Some(mib) => mib.clamp(MIN_BUDGET_MIB, MAX_BUDGET_MIB),
    };
    mib as usize * MIB
}

/// Pinned (head, tail) lengths for `budget`: [`HEAD`] and [`TAIL`], or
/// scaled down 2:1 to a quarter of the budget, in whole 4 KiB pages.
fn pinned_sizes(budget: usize) -> (usize, usize) {
    let quarter = budget / 4;
    if HEAD + TAIL <= quarter {
        return (HEAD, TAIL);
    }
    let page = |n: usize| n / (4 * KIB) * (4 * KIB);
    (page(quarter * 2 / 3), page(quarter / 3))
}

/// The run cap for a median TTFB of `ttfb_median` and a link rate of
/// `link_bps` bytes/s: with the midpoint trigger the link stays busy only
/// if half a run takes longer than a round trip; [`CAP_ROUND_TRIPS`]
/// covers the TTFB spread (p90 about twice p50). Clamped to
/// [`MIN_RUN`]..=[`MAX_RUN`], rounded down to [`CAP_GRANULE`].
fn run_cap(ttfb_median: Duration, link_bps: f64) -> usize {
    // A NaN saturates to 0, and is clamped up.
    let cap = (CAP_ROUND_TRIPS * link_bps * ttfb_median.as_secs_f64()) as usize;
    cap.clamp(MIN_RUN, MAX_RUN) / CAP_GRANULE * CAP_GRANULE
}

/// Network figures measured by the fetches, for the run cap.
#[derive(Default)]
struct NetStats {
    /// The last [`TTFB_SAMPLES`] times to first byte.
    ttfb: VecDeque<Duration>,
    /// The best transfer rate (after the headers) of a single fetch of
    /// at least [`RATE_MIN_LEN`], in bytes/s: when fetches overlap each
    /// sees a share, so the maximum over time approximates the link or
    /// the server's per-connection ceiling. 0 until measured.
    link_bps: f64,
}

impl NetStats {
    /// A successful fetch of `len` bytes: headers after `ttfb`, body end
    /// after `total`.
    fn record(&mut self, len: usize, ttfb: Duration, total: Duration) {
        if self.ttfb.len() == TTFB_SAMPLES {
            self.ttfb.pop_front();
        }
        self.ttfb.push_back(ttfb);
        let transfer = total.saturating_sub(ttfb).as_secs_f64();
        if len >= RATE_MIN_LEN && transfer > 0.0 {
            self.link_bps = self.link_bps.max(len as f64 / transfer);
        }
    }

    /// (median TTFB, link rate), once there are two TTFB samples and a
    /// rate.
    fn measured(&self) -> Option<(Duration, f64)> {
        if self.ttfb.len() < 2 || self.link_bps <= 0.0 {
            return None;
        }
        Some((self.ttfb_median()?, self.link_bps))
    }

    fn ttfb_median(&self) -> Option<Duration> {
        let mut samples: Vec<Duration> = self.ttfb.iter().copied().collect();
        samples.sort();
        let n = samples.len();
        match n {
            0 => None,
            _ if n % 2 == 1 => Some(samples[n / 2]),
            _ => Some((samples[n / 2 - 1] + samples[n / 2]) / 2),
        }
    }

    /// Into `stats`: TTFB median and link rate (0 while unknown), cap.
    fn publish(&self, stats: &HttpMediaStats) {
        let ttfb = self.ttfb_median().unwrap_or_default();
        stats.ttfb_median_us.store(ttfb.as_micros() as u64, Relaxed);
        stats.link_bps.store(self.link_bps as u64, Relaxed);
        stats.run_cap.store(self.cap() as u64, Relaxed);
    }

    fn cap(&self) -> usize {
        self.measured()
            .map_or(MAX_RUN, |(ttfb, link_bps)| run_cap(ttfb, link_bps))
    }
}

/// Live cache figures for an HTTP session, read by `storage::media_stats`.
pub(super) struct HttpMediaStats {
    pub(super) cache_budget: u64,
    pub(super) fetches: AtomicU64,
    pub(super) fetched_bytes: AtomicU64,
    pub(super) fetch_errors: AtomicU64,
    pub(super) fetches_in_flight: AtomicU64,
    pub(super) last_error: Mutex<Option<(String, SystemTime)>>,
    pub(super) cache_used: AtomicU64,
    pub(super) runs: AtomicU64,
    pub(super) evictions: AtomicU64,
    pub(super) ttfb_median_us: AtomicU64,
    pub(super) link_bps: AtomicU64,
    pub(super) run_cap: AtomicU64,
    /// `fetched_bytes`, sampled by the host poller.
    fetched_rate: Mutex<CounterRate<1>>,
}

impl HttpMediaStats {
    fn new(cache_budget: usize) -> Self {
        Self {
            cache_budget: cache_budget as u64,
            fetches: AtomicU64::new(0),
            fetched_bytes: AtomicU64::new(0),
            fetch_errors: AtomicU64::new(0),
            fetches_in_flight: AtomicU64::new(0),
            last_error: Mutex::new(None),
            cache_used: AtomicU64::new(0),
            runs: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
            ttfb_median_us: AtomicU64::new(0),
            link_bps: AtomicU64::new(0),
            run_cap: AtomicU64::new(MAX_RUN as u64),
            fetched_rate: Mutex::new(CounterRate::default()),
        }
    }

    fn fetch_failed(&self, e: &str) {
        self.fetch_errors.fetch_add(1, Relaxed);
        *self.last_error.lock().unwrap() = Some((e.to_owned(), SystemTime::now()));
    }

    /// Records the bytes fetched so far, for [`Self::fetched_rate`].
    pub(super) fn sample(&self, at: Instant) {
        let fetched = self.fetched_bytes.load(Relaxed);
        self.fetched_rate.lock().unwrap().push(at, [fetched]);
    }

    /// Bytes/s from the server over the last samples.
    pub(super) fn fetched_rate(&self, now: Instant) -> f64 {
        self.fetched_rate.lock().unwrap().rates(now)[0]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reason {
    Miss,
    Ahead,
    Head,
    Tail,
}

impl Reason {
    /// Read-ahead and warm-up, which never take the miss connection.
    fn speculative(self) -> bool {
        self != Reason::Miss
    }
}

/// One range response, shared between the backend and its fetch task.
pub(super) struct Run {
    start: u64,
    len: usize,
    reason: Reason,
    /// The body so far; reserved up front, appended by the fetch.
    data: Mutex<Vec<u8>>,
    /// Bytes received so far, or the fetch's error.
    filled: watch::Sender<Result<usize, String>>,
    headers_at: Mutex<Option<Instant>>,
    stats: Arc<HttpMediaStats>,
}

impl Run {
    fn new(start: u64, len: usize, reason: Reason, stats: Arc<HttpMediaStats>) -> Self {
        Self {
            start,
            len,
            reason,
            data: Mutex::new(Vec::with_capacity(len)),
            filled: watch::Sender::new(Ok(0)),
            headers_at: Mutex::new(None),
            stats,
        }
    }

    pub(super) fn start(&self) -> u64 {
        self.start
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    fn end(&self) -> u64 {
        self.start + self.len as u64
    }

    /// The fetch got the response headers (for the `fetch` TTFB).
    pub(super) fn headers_received(&self) {
        *self.headers_at.lock().unwrap() = Some(Instant::now());
    }

    pub(super) fn received(&self) -> usize {
        self.data.lock().unwrap().len()
    }

    /// Append the next piece of the body; more than `len` bytes in all
    /// is an error (e.g. a 200 answer that ignored the range).
    pub(super) fn push(&self, chunk: &[u8]) -> Result<(), String> {
        let filled = {
            let mut data = self.data.lock().unwrap();
            if data.len() + chunk.len() > self.len {
                return Err(format!(
                    "response is longer than the requested {} bytes",
                    self.len
                ));
            }
            data.extend_from_slice(chunk);
            data.len()
        };
        self.stats
            .fetched_bytes
            .fetch_add(chunk.len() as u64, Relaxed);
        self.filled.send_modify(|f| *f = Ok(filled));
        Ok(())
    }

    fn in_flight(&self) -> bool {
        matches!(*self.filled.borrow(), Ok(n) if n < self.len)
    }
}

/// Fills a run with the image's bytes `run.start()..+run.len()`, through
/// [`Run::push`]. Returning without error before all of them arrived
/// fails the run as well.
pub(super) trait Fetch: Send + Sync + 'static {
    fn fetch(&self, run: &Run) -> impl Future<Output = Result<(), String>> + Send;
}

/// The backend's bookkeeping of one run.
struct Entry {
    run: Arc<Run>,
    pinned: bool,
    /// The successor was requested (or there was no room for one).
    next_requested: bool,
    /// Bytes the earlier runs of this run's chain delivered; 0 for a
    /// fresh miss.
    chain: u64,
    /// The highest offset the host has read in this run.
    consumed_to: u64,
    /// LRU tick of the last read.
    last_used: u64,
}

pub(super) struct CachedBackend<F> {
    fetch: Arc<F>,
    /// Taken by every fetch.
    permits: Arc<Semaphore>,
    /// Taken by speculative fetches before `permits`.
    ahead: Arc<Semaphore>,
    net: Arc<Mutex<NetStats>>,
    size: u64,
    budget: usize,
    /// Sum of the runs' lengths.
    used: usize,
    runs: BTreeMap<u64, Entry>,
    tick: u64,
    stats: Arc<HttpMediaStats>,
}

impl<F: Fetch> CachedBackend<F> {
    /// An empty cache of `budget` bytes over an image of `size` bytes.
    /// Fetch tasks are spawned on the current tokio runtime.
    pub(super) fn new(fetch: F, size: u64, budget: usize) -> Self {
        Self {
            fetch: Arc::new(fetch),
            permits: Arc::new(Semaphore::new(CONCURRENT_FETCHES)),
            ahead: Arc::new(Semaphore::new(AHEAD_FETCHES)),
            net: Arc::default(),
            size,
            budget,
            used: 0,
            runs: BTreeMap::new(),
            tick: 0,
            stats: Arc::new(HttpMediaStats::new(budget)),
        }
    }

    pub(super) fn stats(&self) -> Arc<HttpMediaStats> {
        self.stats.clone()
    }

    fn publish_usage(&self) {
        self.stats.cache_used.store(self.used as u64, Relaxed);
        self.stats.runs.store(self.runs.len() as u64, Relaxed);
    }

    /// Start fetching the pinned head and tail; returns at once.
    pub(super) fn warm_up(&mut self) {
        let (head, tail) = pinned_sizes(self.budget);
        if self.size <= (head + tail) as u64 {
            // The whole image; still one first run so that its start
            // arrives after a single round trip.
            let size = self.size as usize;
            self.create(0, FIRST_RUN, Reason::Head, true, 0);
            if size > FIRST_RUN {
                self.create(FIRST_RUN as u64, size - FIRST_RUN, Reason::Head, true, 0);
            }
            return;
        }
        // Spawn order is fetch order under the permit limits: the first
        // run and the tail take the two speculative connections, the rest
        // of the head follows, so both ends of the image are there
        // soonest; the third connection stays free for misses.
        self.create(0, FIRST_RUN.min(head), Reason::Head, true, 0);
        if tail > 0 {
            self.create(self.size - tail as u64, tail, Reason::Tail, true, 0);
        }
        if head > FIRST_RUN {
            self.create(FIRST_RUN as u64, head - FIRST_RUN, Reason::Head, true, 0);
        }
    }

    /// The start of the run containing `offset`.
    fn find(&self, offset: u64) -> Option<u64> {
        let (&start, entry) = self.runs.range(..=offset).next_back()?;
        (offset < entry.run.end()).then_some(start)
    }

    fn cap(&self) -> usize {
        self.net.lock().unwrap().cap()
    }

    /// (length, chain) of the run a miss at `offset` creates: the
    /// continuation of the run just before it when that ends at `offset`
    /// and the host read it to its end, else a fresh [`FIRST_RUN`].
    fn miss_run(&self, offset: u64) -> (usize, u64) {
        match self.runs.range(..offset).next_back() {
            Some((_, prev)) if prev.run.end() == offset && prev.consumed_to >= offset => (
                (2 * prev.run.len).min(self.cap()),
                prev.chain + prev.run.len as u64,
            ),
            _ => (FIRST_RUN, 0),
        }
    }

    /// Create a run at `start` clipped to the next run and image end, and spawn its fetch.
    fn create(
        &mut self,
        start: u64,
        len: usize,
        reason: Reason,
        pinned: bool,
        chain: u64,
    ) -> Option<u64> {
        let mut end = (start + len as u64).min(self.size);
        if let Some((&next, _)) = self.runs.range(start..).next() {
            end = end.min(next);
        }
        if end <= start {
            return None;
        }
        let len = (end - start) as usize;
        self.make_room(len);
        let run = Arc::new(Run::new(start, len, reason, self.stats.clone()));
        self.tick += 1;
        self.runs.insert(
            start,
            Entry {
                run: run.clone(),
                pinned,
                next_requested: false,
                chain,
                consumed_to: start,
                last_used: self.tick,
            },
        );
        self.used += len;
        self.publish_usage();
        self.spawn_fetch(run);
        Some(start)
    }

    fn make_room(&mut self, len: usize) {
        while self.used + len > self.budget {
            let victim = self
                .runs
                .iter()
                .filter(|(_, e)| !e.pinned && !e.run.in_flight())
                .min_by_key(|(_, e)| (e.consumed_to < e.run.end(), e.last_used))
                .map(|(&start, _)| start);
            let Some(start) = victim else {
                return;
            };
            self.remove(start);
            self.stats.evictions.fetch_add(1, Relaxed);
        }
    }

    fn remove(&mut self, start: u64) -> Entry {
        let entry = self.runs.remove(&start).expect("run to remove exists");
        self.used -= entry.run.len;
        self.publish_usage();
        entry
    }

    fn spawn_fetch(&self, run: Arc<Run>) {
        let fetch = self.fetch.clone();
        let permits = self.permits.clone();
        let ahead = run.reason.speculative().then(|| self.ahead.clone());
        let net = self.net.clone();
        tokio::spawn(async move {
            // The semaphores are never closed.
            let _ahead = match ahead {
                Some(ahead) => Some(ahead.acquire_owned().await),
                None => None,
            };
            let _permit = permits.acquire_owned().await;
            let stats = &run.stats;
            stats.fetches.fetch_add(1, Relaxed);
            stats.fetches_in_flight.fetch_add(1, Relaxed);
            let begin = Instant::now();
            let mut result = fetch.fetch(&run).await;
            let total = begin.elapsed();
            stats.fetches_in_flight.fetch_sub(1, Relaxed);
            let received = run.received();
            if result.is_ok() && received != run.len {
                result = Err(format!(
                    "response ended after {received} of {} bytes",
                    run.len
                ));
            }
            if let Err(e) = &result {
                warn!(
                    "HTTP media: fetching {} bytes at {} failed: {e}",
                    run.len, run.start
                );
                stats.fetch_failed(e);
                run.filled.send_modify(|f| *f = Err(e.clone()));
            }
            let ttfb = run.headers_at.lock().unwrap().map(|h| h - begin);
            if let (Ok(()), Some(ttfb)) = (&result, ttfb) {
                let mut net = net.lock().unwrap();
                net.record(run.len, ttfb, total);
                net.publish(stats);
            }
        });
    }

    async fn read_inner(&mut self, offset: u64, len: u32) -> std::io::Result<Vec<u8>> {
        let end = offset + len as u64;
        let mut out = Vec::with_capacity(len as usize);
        let mut cur = offset;
        let mut retried = false;
        while cur < end {
            let start = match self.find(cur) {
                Some(start) => start,
                None => {
                    let (len, chain) = self.miss_run(cur);
                    self.create(cur, len, Reason::Miss, false, chain)
                        .expect("a miss leaves room for a run")
                }
            };
            let run = self.runs[&start].run.clone();
            let from = (cur - run.start) as usize;
            let to = (end.min(run.end()) - run.start) as usize;

            let mut filled = run.filled.subscribe();
            // The sender lives in `run`, so this cannot fail.
            let _ = filled
                .wait_for(|f| f.as_ref().map_or(true, |&n| n >= to))
                .await;
            let failed = filled.borrow().as_ref().err().cloned();
            if let Some(e) = failed {
                self.remove(start);
                if retried {
                    return Err(std::io::Error::other(format!(
                        "HTTP media read at {cur} failed: {e}"
                    )));
                }
                warn!("HTTP media read at {cur}: {e}; fetching once more");
                retried = true;
                continue;
            }

            out.extend_from_slice(&run.data.lock().unwrap()[from..to]);
            cur = run.start + to as u64;

            self.tick += 1;
            let entry = self.runs.get_mut(&start).expect("run being read exists");
            entry.last_used = self.tick;
            entry.consumed_to = entry.consumed_to.max(cur);
            if !entry.next_requested
                && entry.consumed_to > run.start + run.len as u64 / 2
                && entry.chain + (entry.consumed_to - run.start) >= SPECULATE_AFTER
            {
                entry.next_requested = true;
                let chain = entry.chain + run.len as u64;
                let len = (2 * run.len).min(self.cap());
                self.create(run.end(), len, Reason::Ahead, false, chain);
            }
        }
        Ok(out)
    }
}

impl<F: Fetch> BlockBackend for CachedBackend<F> {
    fn size(&self) -> u64 {
        self.size
    }

    async fn read(&mut self, offset: u64, len: u32) -> std::io::Result<Vec<u8>> {
        self.read_inner(offset, len).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    const MIB64: u64 = 64 * MIB as u64;

    fn byte(offset: u64) -> u8 {
        (offset % 251) as u8
    }

    /// Records requests; serves `byte()` patterns in 64 KiB chunks; fails the
    /// next `fail` fetches.
    struct Fake {
        requests: Arc<Mutex<Vec<(u64, usize)>>>,
        fail: Arc<AtomicU32>,
    }

    struct Handle {
        requests: Arc<Mutex<Vec<(u64, usize)>>>,
        fail: Arc<AtomicU32>,
    }

    fn fake() -> (Fake, Handle) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let fail = Arc::new(AtomicU32::new(0));
        (
            Fake {
                requests: requests.clone(),
                fail: fail.clone(),
            },
            Handle { requests, fail },
        )
    }

    impl Fetch for Fake {
        async fn fetch(&self, run: &Run) -> Result<(), String> {
            self.requests.lock().unwrap().push((run.start(), run.len()));
            if self.fail.load(Ordering::Relaxed) > 0 {
                self.fail.fetch_sub(1, Ordering::Relaxed);
                return Err("injected".into());
            }
            let mut at = run.start();
            while at < run.start() + run.len() as u64 {
                let n = (64 * KIB as u64).min(run.start() + run.len() as u64 - at);
                let chunk: Vec<u8> = (at..at + n).map(byte).collect();
                run.push(&chunk)?;
                at += n;
                tokio::task::yield_now().await;
            }
            Ok(())
        }
    }

    impl<F: Fetch> CachedBackend<F> {
        fn layout(&self) -> Vec<(u64, usize)> {
            self.runs
                .values()
                .map(|e| (e.run.start, e.run.len))
                .collect()
        }
    }

    async fn read_ok<F: Fetch>(b: &mut CachedBackend<F>, offset: u64, len: u32) {
        let data = b.read(offset, len).await.expect("read succeeds");
        assert_eq!(data.len(), len as usize);
        assert!(
            data.iter().zip(offset..).all(|(&d, o)| d == byte(o)),
            "data of read at {offset} matches"
        );
    }

    async fn settle() {
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
    }

    const K: u64 = KIB as u64;
    const M: u64 = MIB as u64;

    /// (start, len, reason, chain) of every run.
    fn chains<F: Fetch>(b: &CachedBackend<F>) -> Vec<(u64, usize, Reason, u64)> {
        b.runs
            .values()
            .map(|e| (e.run.start, e.run.len, e.run.reason, e.chain))
            .collect()
    }

    /// Reads `[from, to)` in 128 KiB requests.
    async fn read_seq<F: Fetch>(b: &mut CachedBackend<F>, from: u64, to: u64) {
        let mut offset = from;
        while offset < to {
            let n = (128 * K).min(to - offset);
            read_ok(b, offset, n as u32).await;
            offset += n;
        }
    }

    #[tokio::test]
    async fn sequential_reads_grow_read_ahead_to_cap() {
        let (fetch, _h) = fake();
        let mut b = CachedBackend::new(fetch, MIB64, 64 * MIB);
        read_seq(&mut b, 0, 6 * M).await;
        use Reason::{Ahead, Miss};
        assert_eq!(
            chains(&b),
            vec![
                (0, 512 * KIB, Miss, 0),
                (512 * K, MIB, Miss, 512 * K),
                (1536 * K, 2 * MIB, Ahead, 1536 * K),
                (3584 * K, 4 * MIB, Ahead, 3584 * K),
                (7680 * K, 4 * MIB, Ahead, 7680 * K),
            ]
        );
    }

    #[tokio::test]
    async fn short_burst_does_not_speculate() {
        let (fetch, h) = fake();
        let mut b = CachedBackend::new(fetch, MIB64, 64 * MIB);
        read_seq(&mut b, 0, M).await;
        settle().await;
        let want = vec![(0, 512 * KIB), (512 * K, MIB)];
        assert_eq!(b.layout(), want);
        assert_eq!(*h.requests.lock().unwrap(), want);
    }

    #[test]
    fn run_cap_from_network_figures() {
        let ms = Duration::from_millis;
        // 11.8 MB/s: 83 ms gives about 2.3 MiB, 162 ms the maximum.
        assert_eq!(run_cap(ms(83), 11.8e6), 37 * 64 * KIB);
        assert_eq!(run_cap(ms(162), 11.8e6), MAX_RUN);
        // A WLAN at 3 MB/s and 120 ms: the minimum.
        assert_eq!(run_cap(ms(120), 3e6), MIN_RUN);
        assert_eq!(run_cap(ms(100), f64::NAN), MIN_RUN);

        // Unmeasured, or a single TTFB sample: the maximum.
        let mut net = NetStats::default();
        assert_eq!(net.cap(), MAX_RUN);
        net.record(
            MIB,
            ms(83),
            ms(83) + Duration::from_secs_f64(MIB as f64 / 11.8e6),
        );
        assert_eq!(net.cap(), MAX_RUN);
        // Short runs give a TTFB but no rate; the median of 80, 83, 86.
        net.record(64 * KIB, ms(80), ms(90));
        assert_eq!(net.measured().unwrap().0, ms(83) / 2 + ms(80) / 2);
        net.record(64 * KIB, ms(86), ms(90));
        let (ttfb, bps) = net.measured().unwrap();
        assert_eq!(ttfb, ms(83));
        assert!((bps - 11.8e6).abs() < 1e3, "{bps}");
        assert_eq!(net.cap(), 37 * 64 * KIB);
        // Only the last eight TTFBs count.
        for _ in 0..8 {
            net.record(64 * KIB, ms(162), ms(170));
        }
        assert_eq!(net.cap(), MAX_RUN);
    }

    #[tokio::test]
    async fn read_straddles_runs() {
        let (fetch, h) = fake();
        let mut b = CachedBackend::new(fetch, MIB64, 64 * MIB);
        b.create(0, 256 * KIB, Reason::Miss, false, 0);
        b.create(256 * K, 64 * KIB, Reason::Miss, false, 0);
        // Across two runs; no read-ahead on an unproven chain.
        read_ok(&mut b, 224 * K, 64 * KIB as u32).await;
        assert_eq!(b.layout(), vec![(0, 256 * KIB), (256 * K, 64 * KIB)]);
        // Across the second run's end: continued on demand (twice its
        // length) in time for the rest of the read.
        read_ok(&mut b, 300 * K, 64 * KIB as u32).await;
        assert_eq!(
            b.layout(),
            vec![(0, 256 * KIB), (256 * K, 64 * KIB), (320 * K, 128 * KIB)]
        );
        // Across that run's end: continued again.
        read_ok(&mut b, 440 * K, 16 * KIB as u32).await;
        assert_eq!(b.layout()[3], (448 * K, 256 * KIB));
        settle().await;
        assert_eq!(h.requests.lock().unwrap().len(), 4);
        // Wholly inside cached runs: a hit, no new request.
        read_ok(&mut b, 100 * K, 200 * KIB as u32).await;
        settle().await;
        assert_eq!(h.requests.lock().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn fetch_error_is_retried_once() {
        let (fetch, h) = fake();
        let mut b = CachedBackend::new(fetch, MIB64, 64 * MIB);
        h.fail.store(1, Ordering::Relaxed);
        read_ok(&mut b, 0, 4 * KIB as u32).await;
        assert_eq!(
            *h.requests.lock().unwrap(),
            vec![(0, 512 * KIB), (0, 512 * KIB)]
        );

        h.fail.store(2, Ordering::Relaxed);
        let err = b.read(M, 4 * KIB as u32).await.unwrap_err();
        assert!(err.to_string().contains("injected"), "{err}");
        assert_eq!(h.requests.lock().unwrap().len(), 4);
    }
}
