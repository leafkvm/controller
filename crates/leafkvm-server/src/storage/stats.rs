// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! `virtual_media_stats`: what the target transfers to and from the
//! inserted medium, whatever its source. The kernel's mass-storage
//! function counts it per attach (`LunHostState`); the host poller feeds
//! every reading to [`sample`], and each attach starts the figures over
//! ([`attached`]). An HTTP medium adds its cache's figures (`http_cache`).

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use crate::usb::LunHostState;

const RATE_WINDOW: Duration = Duration::from_secs(2);

/// Without a sample this recent, sampling stopped and the rate is 0.
const RATE_STALE: Duration = Duration::from_secs(1);

/// Rates of cumulative counters from timed samples of them, over about
/// the last [`RATE_WINDOW`]. A counter that goes back (it restarted)
/// starts the window over.
#[derive(Debug)]
pub(super) struct CounterRate<const N: usize> {
    samples: VecDeque<(Instant, [u64; N])>,
}

impl<const N: usize> Default for CounterRate<N> {
    fn default() -> Self {
        Self {
            samples: VecDeque::new(),
        }
    }
}

impl<const N: usize> CounterRate<N> {
    pub(super) fn push(&mut self, at: Instant, values: [u64; N]) {
        if let Some((_, last)) = self.samples.back() {
            if values.iter().zip(last).any(|(v, l)| v < l) {
                self.samples.clear();
            }
        }
        self.samples.push_back((at, values));
        // Keep one sample at or before the window's start.
        while self
            .samples
            .get(1)
            .is_some_and(|(t, _)| at.saturating_duration_since(*t) >= RATE_WINDOW)
        {
            self.samples.pop_front();
        }
    }

    /// Per second, from the oldest to the newest sample; 0 until there
    /// are two, and once sampling stopped.
    pub(super) fn rates(&self, now: Instant) -> [f64; N] {
        let (Some((t0, first)), Some((t1, last))) = (self.samples.front(), self.samples.back())
        else {
            return [0.0; N];
        };
        let span = t1.saturating_duration_since(*t0).as_secs_f64();
        if span < 0.1 || now.saturating_duration_since(*t1) > RATE_STALE {
            return [0.0; N];
        }
        std::array::from_fn(|i| (last[i] - first[i]) as f64 / span)
    }
}

#[derive(Debug)]
pub(super) struct TargetIo {
    pub(super) since: SystemTime,
    pub(super) host: LunHostState,
    /// read_bytes, write_bytes
    rate: CounterRate<2>,
}

impl TargetIo {
    pub(super) fn rates(&self) -> (f64, f64) {
        let [read, write] = self.rate.rates(Instant::now());
        (read, write)
    }
}

static TARGET_IO: Mutex<Option<TargetIo>> = Mutex::new(None);

/// A medium was attached: the kernel's counters restarted.
pub(super) fn attached() {
    *TARGET_IO.lock().unwrap() = Some(TargetIo {
        since: SystemTime::now(),
        host: LunHostState::default(),
        rate: CounterRate::default(),
    });
}

pub(super) fn sample(host: &LunHostState) {
    let mut io = TARGET_IO.lock().unwrap();
    let Some(io) = io.as_mut() else { return };
    io.rate
        .push(Instant::now(), [host.read_bytes, host.write_bytes]);
    io.host = host.clone();
}

pub(super) fn with_target_io<T>(f: impl FnOnce(&TargetIo) -> T) -> Option<T> {
    TARGET_IO.lock().unwrap().as_ref().map(f)
}
