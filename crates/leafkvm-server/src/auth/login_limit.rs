// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Password-login admission only. Shared across HTTP/HTTPS; never used by
//! authenticated API requests. Charge before bcrypt and never queue for a slot.
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

const PEER_BURST: u32 = 5;
const PEER_PERIOD: Duration = Duration::from_secs(10);
const GLOBAL_BURST: u32 = 20;
const GLOBAL_PERIOD: Duration = Duration::from_secs(1);
const MAX_PEERS: usize = 4096;
const MAX_IN_FLIGHT: usize = 2;

static SHARED: LazyLock<Arc<LoginLimiter>> = LazyLock::new(|| Arc::new(LoginLimiter::new()));

pub fn shared() -> Arc<LoginLimiter> {
    Arc::clone(&SHARED)
}

/// IPv4 and its IPv4-mapped IPv6 spelling must share one budget.
pub(crate) fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(ip) => ip
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(ip)),
        ip => ip,
    }
}

struct Bucket {
    credit: Duration,
    updated: Instant,
}

impl Bucket {
    fn full(capacity: Duration, now: Instant) -> Self {
        Self {
            credit: capacity,
            updated: now,
        }
    }

    fn available(&self, capacity: Duration, now: Instant) -> Duration {
        self.credit
            .saturating_add(now.saturating_duration_since(self.updated))
            .min(capacity)
    }

    fn refresh(&mut self, capacity: Duration, now: Instant) {
        self.credit = self.available(capacity, now);
        self.updated = self.updated.max(now);
    }
}

struct State {
    global: Bucket,
    // None is a single restrictive bucket for callers without peer metadata,
    // including the private UNIX socket. It never bypasses admission.
    peers: HashMap<Option<IpAddr>, Bucket>,
    in_flight: usize,
}

pub struct LoginLimiter {
    state: Mutex<State>,
}

/// Move into the blocking closure: cancelling its HTTP future must NOT free
/// capacity while bcrypt is still running (or queued in the blocking pool).
pub struct LoginPermit {
    limiter: Arc<LoginLimiter>,
}

impl Drop for LoginPermit {
    fn drop(&mut self) {
        self.limiter
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .in_flight -= 1;
    }
}

impl LoginLimiter {
    pub fn new() -> Self {
        Self::at(Instant::now())
    }

    fn at(now: Instant) -> Self {
        Self {
            state: Mutex::new(State {
                global: Bucket::full(GLOBAL_PERIOD * GLOBAL_BURST, now),
                peers: HashMap::new(),
                in_flight: 0,
            }),
        }
    }

    pub fn acquire(self: &Arc<Self>, peer: Option<IpAddr>) -> Result<LoginPermit, Duration> {
        self.acquire_at(peer, Instant::now())
    }

    fn acquire_at(
        self: &Arc<Self>,
        peer: Option<IpAddr>,
        now: Instant,
    ) -> Result<LoginPermit, Duration> {
        let peer = peer.map(canonical_ip);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let peer_capacity = PEER_PERIOD * PEER_BURST;
        state.global.refresh(GLOBAL_PERIOD * GLOBAL_BURST, now);

        if !state.peers.contains_key(&peer) && state.peers.len() >= MAX_PEERS {
            // Only evict fully recovered budgets; eviction must not reset a
            // recently throttled source's allowance.
            state
                .peers
                .retain(|_, bucket| bucket.available(peer_capacity, now) < peer_capacity);
            if state.peers.len() >= MAX_PEERS {
                return Err(peer_capacity);
            }
        }
        let bucket = state
            .peers
            .entry(peer)
            .or_insert_with(|| Bucket::full(peer_capacity, now));
        bucket.refresh(peer_capacity, now);
        let peer_wait = PEER_PERIOD.saturating_sub(bucket.credit);
        let global_wait = GLOBAL_PERIOD.saturating_sub(state.global.credit);
        let slot_wait = if state.in_flight >= MAX_IN_FLIGHT {
            Duration::from_secs(1)
        } else {
            Duration::ZERO
        };
        let wait = peer_wait.max(global_wait).max(slot_wait);
        if !wait.is_zero() {
            return Err(wait);
        }

        state.peers.get_mut(&peer).expect("peer inserted").credit -= PEER_PERIOD;
        state.global.credit -= GLOBAL_PERIOD;
        state.in_flight += 1;
        Ok(LoginPermit {
            limiter: Arc::clone(self),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn peer(n: u32) -> Option<IpAddr> {
        Some(Ipv4Addr::from(n).into())
    }

    #[test]
    fn peer_burst_refill_and_denied_attempts_do_not_extend_wait() {
        let now = Instant::now();
        let limiter = Arc::new(LoginLimiter::at(now));
        for _ in 0..5 {
            drop(limiter.acquire_at(peer(1), now).unwrap());
        }
        assert_eq!(
            limiter.acquire_at(peer(1), now).err(),
            Some(Duration::from_secs(10))
        );
        assert_eq!(
            limiter
                .acquire_at(peer(1), now + Duration::from_secs(9))
                .err(),
            Some(Duration::from_secs(1))
        );
        drop(
            limiter
                .acquire_at(peer(1), now + Duration::from_secs(10))
                .unwrap(),
        );
        assert!(limiter
            .acquire_at(peer(1), now + Duration::from_secs(10))
            .is_err());
        for _ in 0..5 {
            drop(
                limiter
                    .acquire_at(peer(1), now + Duration::from_secs(60))
                    .unwrap(),
            );
        }
        assert!(limiter
            .acquire_at(peer(1), now + Duration::from_secs(60))
            .is_err());
    }

    #[test]
    fn out_of_order_arrivals_cannot_refill_twice() {
        let now = Instant::now();
        let limiter = Arc::new(LoginLimiter::at(now));
        for _ in 0..5 {
            drop(limiter.acquire_at(peer(1), now).unwrap());
        }
        assert_eq!(
            limiter
                .acquire_at(peer(1), now + Duration::from_secs(5))
                .err(),
            Some(Duration::from_secs(5))
        );
        assert!(limiter
            .acquire_at(peer(1), now + Duration::from_secs(1))
            .is_err());
        assert_eq!(
            limiter
                .acquire_at(peer(1), now + Duration::from_secs(6))
                .err(),
            Some(Duration::from_secs(4))
        );
    }

    #[test]
    fn independent_peers_and_shared_global_budget() {
        let now = Instant::now();
        let limiter = Arc::new(LoginLimiter::at(now));
        let http = Arc::clone(&limiter);
        let https = Arc::clone(&limiter);
        for _ in 0..3 {
            drop(http.acquire_at(peer(1), now).unwrap());
        }
        for _ in 0..2 {
            drop(https.acquire_at(peer(1), now).unwrap());
        }
        assert!(https.acquire_at(peer(1), now).is_err());
        drop(http.acquire_at(peer(2), now).unwrap());
        for n in 3..17 {
            drop(http.acquire_at(peer(n), now).unwrap());
        }
        assert_eq!(
            https.acquire_at(peer(100), now).err(),
            Some(Duration::from_secs(1))
        );
        drop(
            https
                .acquire_at(peer(100), now + Duration::from_secs(1))
                .unwrap(),
        );
    }

    #[test]
    fn bounded_concurrency_recovers_without_burning_rejected_budget() {
        let now = Instant::now();
        let limiter = Arc::new(LoginLimiter::at(now));
        let a = limiter.acquire_at(peer(1), now).unwrap();
        let b = limiter.acquire_at(peer(2), now).unwrap();
        assert_eq!(
            limiter.acquire_at(peer(3), now).err(),
            Some(Duration::from_secs(1))
        );
        drop(a);
        drop(limiter.acquire_at(peer(3), now).unwrap());
        drop(b);
        for _ in 0..4 {
            drop(limiter.acquire_at(peer(3), now).unwrap());
        }
        assert!(limiter.acquire_at(peer(3), now).is_err());
    }
}
