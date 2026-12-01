// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The wlan actor: sole owner of wpa_supplicant interaction.
//!
//! One supervised task listens on the event socket while station mode is
//! active, polls association state on a timer (clients get `wpa_state`
//! pushed — nothing polls the device), and executes the client actions
//! (scan / connect / disconnect / forget) sent in over [`Cmd`], so wpa
//! command sequences never interleave.

use std::sync::OnceLock;
use std::time::Duration;

use color_eyre::eyre::{self, eyre, WrapErr as _};
use futures_util::StreamExt as _;
use leafkvm_common::proto::{self, property::Prop, ErrorCode};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{apply, state, wlan_networks, wpa_ctrl::WpaCtrlSocket, wpa_parse};
use crate::config;
use crate::error::Coded;
use crate::properties::Bus;

/// Delay between attempts to reach a wpa_supplicant that is not up yet
/// (service starting, mode switch in progress).
const RETRY: Duration = Duration::from_millis(300);
/// Association/signal poll cadence while station mode is up. State
/// changes also trigger an immediate poll, so this only bounds how stale
/// the signal numbers can get.
const POLL_INTERVAL: Duration = Duration::from_secs(10);
/// How long a client-requested connect may take before it counts as
/// failed. Covers failures the supplicant reports no event for, such as
/// a network that went out of range.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// `SsidDisabled.reason` for a connect that hit [`CONNECT_TIMEOUT`].
const REASON_TIMEOUT: &str = "TIMEOUT";
/// `SsidDisabled.reason` for a connect that lost out to another network.
const REASON_CONN_FAILED: &str = "CONN_FAILED";

// ---- Commands ---------------------------------------------------------------

type Reply = oneshot::Sender<eyre::Result<()>>;

enum Cmd {
    Scan(Reply),
    Connect(proto::ConnectWlanRequest, Reply),
    Disconnect(String, Reply),
    Forget(String, Reply),
}

static CMD_TX: OnceLock<mpsc::Sender<Cmd>> = OnceLock::new();

async fn submit(make: impl FnOnce(Reply) -> Cmd) -> eyre::Result<()> {
    let (tx, rx) = oneshot::channel();
    CMD_TX
        .get()
        .ok_or_else(|| eyre!("wlan actor not started"))?
        .send(make(tx))
        .await
        .map_err(|_| eyre!("wlan actor stopped"))?;
    rx.await
        .map_err(|_| eyre!("wlan actor dropped the command"))?
}

/// Kick off a scan; progress and results are published via the
/// `wlan_scan_state` property.
pub async fn scan() -> eyre::Result<()> {
    submit(Cmd::Scan).await
}

pub async fn connect(req: proto::ConnectWlanRequest) -> eyre::Result<()> {
    submit(|reply| Cmd::Connect(req, reply)).await
}

pub async fn disconnect(ssid: String) -> eyre::Result<()> {
    submit(|reply| Cmd::Disconnect(ssid, reply)).await
}

pub async fn forget(ssid: String) -> eyre::Result<()> {
    submit(|reply| Cmd::Forget(ssid, reply)).await
}

// ---- Connect attempts -------------------------------------------------------

/// A client-requested connect that has not succeeded yet. New credentials
/// wait as the store's candidate until it does.
struct Attempt {
    ssid: String,
    deadline: tokio::time::Instant,
}

/// Save the candidate: it has connected, and the supplicant already has it.
fn save_candidate(bus: &Bus) {
    if let Some(candidate) = wlan_networks::take_candidate() {
        wlan_networks::upsert(candidate);
        publish_saved_flags(bus);
    }
}

/// Drop the candidate and bring the supplicant back in line with the saved
/// profiles. Not worth failing over: errors are logged only.
async fn discard_candidate(bus: &Bus) {
    let Some(candidate) = wlan_networks::take_candidate() else {
        return;
    };
    let saved = wlan_networks::list()
        .iter()
        .any(|n| n.ssid == candidate.ssid);
    let result = if saved {
        // The saved credentials go back through the regular config reload.
        apply::apply_network_stack(bus, false).await
    } else {
        do_forget(bus, &candidate.ssid).await
    };
    if let Err(e) = result {
        tracing::warn!("failed to discard wlan connect candidate: {e:#}");
    }
}

/// React to a wpa event for the attempt in flight. Any temp-disable means
/// the supplicant tried every AP of the network, and a wrong WPA3 password
/// looks no different than CONN_FAILED. The supplicant settling on another
/// network ends the attempt too.
async fn update_attempt(bus: &Bus, attempt: &mut Option<Attempt>, event: &proto::wpa_event::Event) {
    use proto::wpa_event::Event;

    let Some(current) = attempt.take() else {
        return;
    };
    match event {
        Event::StateChange(s) if s.state == "COMPLETED" && s.ssid == current.ssid => {
            save_candidate(bus);
        }
        Event::StateChange(s) if s.state == "COMPLETED" => {
            tracing::info!("wlan connected to {:?} instead", s.ssid);
            fail_attempt(bus, current, REASON_CONN_FAILED).await;
        }
        Event::SsidDisabled(d) if d.ssid == current.ssid => {
            tracing::info!("wlan connect to {:?} failed: {}", d.ssid, d.reason);
            discard_candidate(bus).await;
        }
        _ => *attempt = Some(current),
    }
}

/// End an attempt the supplicant has not reported failed itself: tell the
/// clients the way it would, then drop the candidate.
async fn fail_attempt(bus: &Bus, attempt: Attempt, reason: &str) {
    bus.event(proto::Event {
        event: Some(proto::event::Event::WpaEvent(proto::WpaEvent {
            event: Some(proto::wpa_event::Event::SsidDisabled(
                proto::wpa_event::SsidDisabled {
                    ssid: attempt.ssid,
                    reason: reason.to_string(),
                },
            )),
        })),
    });
    discard_candidate(bus).await;
}

// ---- The actor --------------------------------------------------------------

fn station_mode() -> bool {
    config::read().wlan.as_ref().map_or(0, |w| w.mode) == proto::WlanMode::Station as i32
}

pub async fn run(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
    let (tx, mut rx) = mpsc::channel(8);
    CMD_TX
        .set(tx)
        .map_err(|_| eyre!("wlan::run started twice"))?;
    let mut config_rx = config::subscribe();
    // Establish the initial idle state before accepting scan commands.
    publish_scan_state(&bus, false, None);

    loop {
        if shutdown.is_cancelled() {
            return Ok(());
        }
        if station_mode() {
            station_session(&bus, &mut rx, &mut config_rx, &shutdown).await;
            // An attempt in flight ended with the session.
            discard_candidate(&bus).await;
            // A scan in flight when the session ended will never report
            // results; without this, `scanning` would stay true forever.
            publish_scan_state(&bus, false, None);
            // Serve commands while backing off, so a connect issued right
            // after a mode switch fails fast instead of hanging.
            tokio::select! {
                _ = shutdown.cancelled() => {}
                _ = tokio::time::sleep(RETRY) => {}
                cmd = rx.recv() => if let Some(cmd) = cmd { handle_cmd(&bus, cmd, false, &mut None).await },
            }
        } else {
            state::publish(
                &state::WPA_STATE,
                proto::WpaState {
                    wpa_state: "INTERFACE_DISABLED".to_string(),
                    ..Default::default()
                },
                &bus,
                Prop::WpaState,
            );
            tokio::select! {
                _ = shutdown.cancelled() => {}
                res = config_rx.changed() => if res.is_err() { return Ok(()) },
                cmd = rx.recv() => if let Some(cmd) = cmd { handle_cmd(&bus, cmd, false, &mut None).await },
            }
        }
    }
}

/// Attached to the event socket for one wpa_supplicant lifetime. Returns
/// when the socket dies, station mode ends, or shutdown starts.
async fn station_session(
    bus: &Bus,
    rx: &mut mpsc::Receiver<Cmd>,
    config_rx: &mut tokio::sync::watch::Receiver<proto::DeviceConfig>,
    shutdown: &CancellationToken,
) {
    let mut events = match WpaCtrlSocket::connect_default() {
        Ok(socket) => match socket.into_event_socket().await {
            Ok(events) => events,
            Err(e) => {
                tracing::debug!("failed to attach to wpa_supplicant events: {e:#}");
                return;
            }
        },
        Err(e) => {
            tracing::debug!("wpa_supplicant control socket unavailable: {e}");
            return;
        }
    };
    tracing::debug!("attached to wpa_supplicant event socket");

    // The supplicant starts scanning right away, usually before this attach,
    // so no event announces that scan. Its results are still to come.
    match poll_wpa_state().await {
        Ok(wpa_state) if wpa_state.wpa_state == "SCANNING" => publish_scan_state(bus, true, None),
        Ok(_) => {}
        Err(e) => tracing::debug!("wpa state poll failed: {e:#}"),
    }

    let mut poll = tokio::time::interval(POLL_INTERVAL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut attempt: Option<Attempt> = None;
    let mut country_due = false;

    loop {
        let deadline = attempt.as_ref().map(|a| a.deadline);
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = poll.tick() => {
                publish_wpa_state(bus).await;
                // Deferred from scan results: querying BSS info while
                // connecting can cause wpa_supplicant to miss the handshake.
                if country_due && !connecting() {
                    country_due = false;
                    refresh_autodetected_country().await;
                }
            }
            _ = tokio::time::sleep_until(deadline.unwrap_or_else(tokio::time::Instant::now)), if deadline.is_some() => {
                if let Some(expired) = attempt.take() {
                    tracing::info!("wlan connect to {:?} timed out", expired.ssid);
                    fail_attempt(bus, expired, REASON_TIMEOUT).await;
                }
            }
            res = config_rx.changed() => {
                if res.is_err() {
                    return;
                }
                config_rx.borrow_and_update();
                if !station_mode() {
                    return;
                }
            }
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { return };
                handle_cmd(bus, cmd, true, &mut attempt).await;
            }
            event = events.next() => {
                let Some(event) = event else {
                    tracing::debug!("wpa_supplicant event socket closed");
                    return;
                };
                let line = String::from_utf8_lossy(&event);
                // No results will follow this one; without it, `scanning`
                // would stay true until some later scan completes.
                if wpa_parse::is_scan_failed(&line) {
                    tracing::debug!("wlan scan failed: {line}");
                    publish_scan_state(bus, false, None);
                    continue;
                }
                let Some(event) = wpa_parse::parse_wpa_event(&line) else {
                    continue;
                };
                country_due |= matches!(event, proto::wpa_event::Event::ScanResults(_));
                handle_event(bus, &event).await;
                update_attempt(bus, &mut attempt, &event).await;
            }
        }
    }
}

async fn handle_event(bus: &Bus, event: &proto::wpa_event::Event) {
    use proto::wpa_event::Event;

    bus.event(proto::Event {
        event: Some(proto::event::Event::WpaEvent(proto::WpaEvent {
            event: Some(event.clone()),
        })),
    });

    match event {
        Event::StateChange(_) => publish_wpa_state(bus).await,
        // Supplicant-owned autoscan/bgscan and client scans share one state.
        Event::ScanStarted(_) => publish_scan_state(bus, true, None),
        Event::ScanResults(_) => match collect_scan_results().await {
            Ok(ssids) => publish_scan_state(bus, false, Some(ssids)),
            Err(e) => {
                tracing::warn!("failed to collect scan results: {e:#}");
                publish_scan_state(bus, false, None);
            }
        },
        _ => {}
    }
}

// ---- State polling ----------------------------------------------------------

/// The supplicant is between choosing a network and completing its handshake.
fn connecting() -> bool {
    state::WPA_STATE.borrow().as_ref().is_some_and(|w| {
        matches!(
            w.wpa_state.as_str(),
            "AUTHENTICATING" | "ASSOCIATING" | "ASSOCIATED" | "4WAY_HANDSHAKE" | "GROUP_HANDSHAKE"
        )
    })
}

async fn publish_wpa_state(bus: &Bus) {
    match poll_wpa_state().await {
        Ok(wpa_state) => state::publish(&state::WPA_STATE, wpa_state, bus, Prop::WpaState),
        Err(e) => tracing::debug!("wpa state poll failed: {e:#}"),
    }
}

/// Update `wlan_scan_state`: the scanning flag, plus the result list when
/// a scan just completed (None keeps the previous results). Includes
/// client-requested scans and scans initiated by wpa_supplicant.
fn publish_scan_state(bus: &Bus, scanning: bool, ssids: Option<Vec<proto::WlanSsid>>) {
    let mut next = state::WLAN_SCAN.borrow().clone().unwrap_or_default();
    next.scanning = scanning;
    if let Some(ssids) = ssids {
        next.ssids = ssids;
    }
    state::publish(&state::WLAN_SCAN, next, bus, Prop::WlanScanState);
}

/// Re-derive the `saved` flags in `wlan_scan_state` after a profile
/// change, so clients need not wait for the next scan to see it.
fn publish_saved_flags(bus: &Bus) {
    let saved = wlan_networks::list();
    let mut next = state::WLAN_SCAN.borrow().clone().unwrap_or_default();
    for entry in &mut next.ssids {
        entry.saved = saved.iter().any(|n| n.ssid == entry.ssid);
    }
    state::publish(&state::WLAN_SCAN, next, bus, Prop::WlanScanState);
}

async fn poll_wpa_state() -> eyre::Result<proto::WpaState> {
    let mut socket = WpaCtrlSocket::connect_default()?;
    let status = socket.status().await?;
    let signal = if status.wpa_state == "COMPLETED" {
        socket.signal_poll().await.ok()
    } else {
        None
    };
    Ok(proto::WpaState {
        wpa_state: status.wpa_state,
        ssid: (!status.ssid.is_empty()).then_some(status.ssid),
        frequency_mhz: signal
            .as_ref()
            .map(|s| s.frequency)
            .or(Some(status.freq).filter(|f| *f != 0)),
        signal_strength_dbm: signal.as_ref().map(|s| s.rssi),
        link_speed_mbps: signal.as_ref().map(|s| s.link_speed),
    })
}

// ---- Actions ----------------------------------------------------------------

async fn handle_cmd(bus: &Bus, cmd: Cmd, station_active: bool, attempt: &mut Option<Attempt>) {
    let (reply, result) = match cmd {
        Cmd::Scan(reply) => {
            let result = do_scan(station_active).await;
            if result.is_ok() {
                publish_scan_state(bus, true, None);
            }
            (reply, result)
        }
        Cmd::Connect(req, reply) => (reply, do_connect(bus, req, station_active, attempt).await),
        Cmd::Disconnect(ssid, reply) => (reply, do_disconnect(&ssid, station_active).await),
        Cmd::Forget(ssid, reply) => {
            // This is also what aborts an attempt on a new network.
            if attempt.take_if(|a| a.ssid == ssid).is_some() {
                wlan_networks::take_candidate();
            }
            (reply, do_forget(bus, &ssid).await)
        }
    };
    let _ = reply.send(result);
}

/// BUSY: a client acting on a mode it was just told about can get here
/// before the session has caught up with the switch.
fn ensure_station(station_active: bool) -> eyre::Result<()> {
    if !station_active {
        return Err(Coded::new(ErrorCode::Busy, "wlan station mode is not active").into());
    }
    Ok(())
}

/// BUSY while wpa_supplicant is not up yet (no control socket) or is
/// busy with another scan or an association.
async fn do_scan(station_active: bool) -> eyre::Result<()> {
    ensure_station(station_active)?;
    WpaCtrlSocket::connect_default()
        .wrap_err(Coded::new(ErrorCode::Busy, "wpa_supplicant is not running"))?
        .start_scan()
        .await
}

async fn collect_scan_results() -> eyre::Result<Vec<proto::WlanSsid>> {
    let results = WpaCtrlSocket::connect_default()?.scan_results().await?;
    let saved: Vec<String> = wlan_networks::list()
        .iter()
        .map(|n| n.ssid.clone())
        .collect();
    let wpa = state::WPA_STATE.borrow();
    let current = wpa.as_ref().and_then(|w| w.ssid.as_deref());
    let previous = state::WLAN_SCAN.borrow();
    let listed = previous.as_ref().map_or(&[][..], |scan| &scan.ssids);
    Ok(wpa_parse::aggregate_scan_results(
        &results, &saved, current, listed,
    ))
}

/// Associate, trying out any new credentials. The ack only means the
/// attempt started: it ends in COMPLETED, which saves them, or in
/// `ssid_disabled`, which drops them.
async fn do_connect(
    bus: &Bus,
    req: proto::ConnectWlanRequest,
    station_active: bool,
    attempt: &mut Option<Attempt>,
) -> eyre::Result<()> {
    ensure_station(station_active)?;

    // Only one attempt at a time. A retry of the same network takes its
    // attempt and candidate over.
    if attempt.take_if(|a| a.ssid != req.ssid).is_some() {
        discard_candidate(bus).await;
    }

    let saved = wlan_networks::list().iter().any(|n| n.ssid == req.ssid);
    // Without credentials, a saved profile or a retried candidate keeps
    // its own (the UI sends none when connecting to a saved network).
    if req.psk.is_some() || !(saved || wlan_networks::is_candidate(&req.ssid)) {
        use proto::wlan_network::Auth;
        let auth = match (req.psk, req.username) {
            (Some(psk), Some(username)) => Some(Auth::Eap(proto::EapCredentials {
                username,
                password: psk,
            })),
            (Some(psk), None) => Some(Auth::Psk(psk)),
            (None, _) => None,
        };
        wlan_networks::set_candidate(proto::WlanNetwork {
            ssid: req.ssid.clone(),
            auth,
        });
    }

    match associate(bus, &req.ssid).await {
        Ok(()) => {
            *attempt = Some(Attempt {
                ssid: req.ssid,
                deadline: tokio::time::Instant::now() + CONNECT_TIMEOUT,
            });
            Ok(())
        }
        Err(e) => {
            *attempt = None;
            discard_candidate(bus).await;
            Err(e)
        }
    }
}

/// Reload config in-place (no restart) and prioritize `ssid` instead of
/// `SELECT_NETWORK`, which would disable fallback to other saved networks.
async fn associate(bus: &Bus, ssid: &str) -> eyre::Result<()> {
    let mut socket = WpaCtrlSocket::connect_default()?;
    socket.remove_network(None).await?;
    apply::apply_network_stack(bus, true).await?;
    socket.reconfigure().await?;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let networks = socket.list_networks().await?;
    if let Some(entry) = networks.iter().find(|n| n.ssid == ssid) {
        socket
            .set_network(entry.network_id, "priority", "1")
            .await?;
    } else {
        tracing::error!("network {ssid:?} missing from wpa_supplicant after reconfigure");
    }

    tokio::time::sleep(Duration::from_millis(50)).await;
    socket.reassociate().await?;
    Ok(())
}

async fn do_disconnect(ssid: &str, station_active: bool) -> eyre::Result<()> {
    ensure_station(station_active)?;
    let mut socket = WpaCtrlSocket::connect_default()?;
    if socket.status().await?.ssid == ssid {
        socket.disconnect().await?;
    }
    Ok(())
}

/// Remove the saved profile; drop the connection if it is the active one.
/// Works in any wlan mode — the profile store exists regardless.
async fn do_forget(bus: &Bus, ssid: &str) -> eyre::Result<()> {
    let mut removed_live = false;
    if let Ok(mut socket) = WpaCtrlSocket::connect_default() {
        match socket.list_networks().await {
            Ok(networks) => {
                if let Some(entry) = networks.iter().find(|n| n.ssid == ssid) {
                    match socket.remove_network(Some(entry.network_id)).await {
                        Ok(()) => removed_live = true,
                        Err(e) => tracing::warn!("failed to remove live network: {e:#}"),
                    }
                }
            }
            Err(e) => tracing::warn!("failed to list live networks: {e:#}"),
        }
    }

    wlan_networks::remove(ssid);
    publish_saved_flags(bus);

    // If the daemon already dropped the network, skip the service restart
    // so the (other) connection isn't disrupted.
    apply::apply_network_stack(bus, removed_live).await?;
    Ok(())
}

// ---- Country autodetection --------------------------------------------------

/// Majority-vote the country from visible beacons and persist the result,
/// unless the user has overridden it; the applier picks it up (config watch)
/// when AP mode depends on it.
async fn refresh_autodetected_country() {
    if config::read()
        .wlan
        .as_ref()
        .is_some_and(|w| w.country.is_some())
    {
        return;
    }
    let result = async {
        WpaCtrlSocket::connect_default()?
            .auto_detect_country_code()
            .await
    }
    .await;
    match result {
        Ok(Some(country)) => {
            let changed = config::read()
                .wlan
                .as_ref()
                .and_then(|w| w.autodetected_country.as_deref())
                != Some(&country);
            if changed {
                tracing::info!("autodetected wlan country: {country}");
                config::edit(|c| {
                    c.wlan.get_or_insert_default().autodetected_country = Some(country);
                });
            }
        }
        Ok(None) => {}
        Err(e) => tracing::debug!("country autodetection failed: {e:#}"),
    }
}
