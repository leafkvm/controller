// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Screen-confirmed token grant flow (`POST /api/auth/manual` while the
//! sign-in method is approval).
//!
//! One request dialog is shown at a time on the on-device GUI
//! (`crate::gui`); dropping an undecided [`PendingRequest`] sends
//! `manual_auth_cancelled`. Repeatedly rejected peers are rate-limited
//! ([`REJECT_LIMIT`] within [`REJECT_WINDOW`]).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use leafkvm_common::proto;
use tokio::sync::oneshot;

use crate::auth::Tier;

/// How long a request may wait for its answer; the HTTP handler gives up
/// (and so withdraws the dialog) after this.
pub const TIMEOUT: Duration = Duration::from_secs(180);

const REJECT_LIMIT: u32 = 2;
const REJECT_WINDOW: Duration = Duration::from_secs(600);

struct Pending {
    id: u32,
    /// None = control-socket caller, shown as "local".
    peer: Option<IpAddr>,
    decide: oneshot::Sender<Decision>,
}

/// The one request whose dialog is on the screen.
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static NEXT_ID: AtomicU32 = AtomicU32::new(1);
static REJECTS: LazyLock<Mutex<RejectLog>> = LazyLock::new(Default::default);

/// On-screen rejects per address: how many, and when the latest was. An
/// entry is dead once the latest is older than [`REJECT_WINDOW`]. Entries
/// are only ever added by a person pressing Reject, so the map stays tiny.
#[derive(Default)]
struct RejectLog(HashMap<IpAddr, (u32, Instant)>);

impl RejectLog {
    fn blocked_for(&self, ip: IpAddr, now: Instant) -> Option<Duration> {
        let (count, last) = *self.0.get(&ip)?;
        let left = REJECT_WINDOW.checked_sub(now.saturating_duration_since(last))?;
        (count >= REJECT_LIMIT && !left.is_zero()).then_some(left)
    }

    fn record(&mut self, ip: IpAddr, now: Instant) {
        self.0
            .retain(|_, (_, last)| now.saturating_duration_since(*last) < REJECT_WINDOW);
        let entry = self.0.entry(ip).or_insert((0, now));
        *entry = (entry.0 + 1, now);
    }
}

/// Drop the pending request's decision sender: the waiting HTTP handler
/// resolves to "GUI gone" (503), and its guard then finds nothing left to
/// cancel.
pub(crate) fn fail_pending() {
    *PENDING.lock().unwrap() = None;
}

pub enum Decision {
    /// Tier granted, picked by the person at the screen: the one the
    /// client asked for, or another.
    Approved(Tier),
    Rejected,
}

/// A parked /api/auth/manual request; a dialog is on the device screen.
/// Dropping it undecided tells the GUI to hide that dialog.
pub struct PendingRequest {
    id: u32,
    decision: oneshot::Receiver<Decision>,
}

pub enum Refused {
    NoGui,
    Busy,
    /// Rate-limited after repeated rejects; wait duration before retrying.
    Limited(Duration),
}

/// Park a token request and pop its dialog up on the GUI, with
/// `requested` (the tier the client asked for) preselected. `peer` must
/// already be canonical (see `login_limit::canonical_ip`).
pub fn request(
    peer: Option<IpAddr>,
    name: &str,
    requested: Option<Tier>,
) -> Result<PendingRequest, Refused> {
    if let Some(wait) = peer.and_then(|ip| REJECTS.lock().unwrap().blocked_for(ip, Instant::now()))
    {
        return Err(Refused::Limited(wait));
    }
    if !crate::gui::connected() {
        return Err(Refused::NoGui);
    }
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    {
        let mut pending = PENDING.lock().unwrap();
        if pending.is_some() {
            return Err(Refused::Busy);
        }
        *pending = Some(Pending {
            id,
            peer,
            decide: tx,
        });
    }
    if !crate::gui::send(proto::event::Event::ManualAuthRequested(
        proto::ManualAuthRequested {
            request_id: id,
            client_ip: peer.map_or_else(|| "local".to_string(), |ip| ip.to_string()),
            name: crate::auth::clean_name(name),
            requested_tier: requested.map(|t| t.to_string()).unwrap_or_default(),
        },
    )) {
        *PENDING.lock().unwrap() = None;
        return Err(Refused::NoGui);
    }
    Ok(PendingRequest { id, decision: rx })
}

impl PendingRequest {
    /// Wait for the GUI's verdict. None = the GUI session went away
    /// before deciding.
    pub async fn decision(mut self) -> Option<Decision> {
        (&mut self.decision).await.ok()
    }
}

impl Drop for PendingRequest {
    fn drop(&mut self) {
        let mut pending = PENDING.lock().unwrap();
        if pending.as_ref().is_none_or(|p| p.id != self.id) {
            return; // decided, or failed over with the GUI session
        }
        *pending = None;
        drop(pending);
        let _ = crate::gui::send(proto::event::Event::ManualAuthCancelled(
            proto::ManualAuthCancelled {
                request_id: self.id,
            },
        ));
    }
}

/// Resolve the pending request with the GUI's verdict. Err = it is not
/// (or no longer) the pending request: already decided, client gone,
/// expired, or from before a GUI reconnect.
pub fn decide(request_id: u32, decision: Decision) -> Result<(), ()> {
    let entry = {
        let mut pending = PENDING.lock().unwrap();
        if pending.as_ref().is_none_or(|p| p.id != request_id) {
            return Err(());
        }
        pending.take().expect("checked above")
    };
    if let Some(ip) = entry.peer {
        let mut rejects = REJECTS.lock().unwrap();
        match decision {
            Decision::Rejected => rejects.record(ip, Instant::now()),
            // Somebody at the screen vouched for this address.
            Decision::Approved(_) => {
                rejects.0.remove(&ip);
            }
        }
    }
    // Send failure = the client vanished this very instant; no token has
    // been minted yet, so nothing leaks.
    let _ = entry.decide.send(decision);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_reject_is_free_two_block_until_the_window_passes() {
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let other: IpAddr = "192.0.2.2".parse().unwrap();
        let now = Instant::now();
        let mut log = RejectLog::default();
        assert_eq!(log.blocked_for(ip, now), None);
        log.record(ip, now);
        assert_eq!(log.blocked_for(ip, now), None);
        let second = now + Duration::from_secs(60);
        log.record(ip, second);
        assert_eq!(log.blocked_for(ip, second), Some(REJECT_WINDOW));
        assert_eq!(log.blocked_for(other, second), None);
        assert_eq!(
            log.blocked_for(ip, second + REJECT_WINDOW - Duration::from_secs(1)),
            Some(Duration::from_secs(1))
        );
        assert_eq!(log.blocked_for(ip, second + REJECT_WINDOW), None);
    }

    #[test]
    fn rejects_further_apart_than_the_window_do_not_add_up() {
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let now = Instant::now();
        let mut log = RejectLog::default();
        log.record(ip, now);
        let later = now + REJECT_WINDOW;
        log.record(ip, later);
        assert_eq!(log.blocked_for(ip, later), None);
    }
}
