// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! WebRTC transport (str0m, sans-IO).
//!
//! Signaling is JSON over HTTP: `POST /api/webrtc/offer` returns an SDP answer
//! with all server candidates pre-gathered; `POST /api/webrtc/candidate` feeds
//! trickled client candidates. Any number of connections may be open at once,
//! sharing one UDP socket ([`recv_loop`] fans datagrams out to per-connection
//! tasks, which filter with `Rtc::accepts`).
//!
//! Data channels map by label to the shared handlers in [`channel`]. RPC and
//! terminal channels fragment messages with a 1-byte flag (`FRAG_LAST`) up to
//! [`FRAGMENT_BYTES`] per SCTP message, parking overflow in [`Bridge::pending`]
//! until `ChannelBufferedAmountLow`.
//!
//! Send-only video/audio m-lines are negotiated once in the SDP and pull from
//! the shared encoder/audio capture. Codec switches happen in-band via PT;
//! Chroma444 uses the same video m-line with a double-width Haar carrier. BWE
//! is enabled in `BEST_EXPERIENCE` and disabled (null pacer) in
//! `MINIMAL_BANDWIDTH`, locked at `Rtc::build`. Silent peers are dropped after
//! [`PEER_SILENCE_TIMEOUT`].

use std::collections::HashMap;
use std::io::IoSlice;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::fd::AsRawFd as _;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, WrapErr as _};
use socket2::SockAddr;
use str0m::bwe::{Bitrate, BweKind};
use str0m::change::SdpOffer;
use str0m::channel::ChannelId;
use str0m::format::{Codec, PayloadParams};
use str0m::media::{Direction, Frequency, MediaKind, MediaTime, Mid, Pt};
use str0m::net::{Protocol, Receive};
use str0m::stats::{MediaEgressStats, PeerStats};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use tokio::io::Interest;
use tokio::net::UdpSocket;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{broadcast, mpsc};
use tokio::time::sleep_until;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, trace, warn};

use leafkvm_common::proto;

use crate::config;
use crate::dispatch::{AppState, Caller};
use crate::media::{audio, auto_bitrate, video};
use crate::transport::channel;

/// One received datagram, shared with every connection task.
type Packet = Arc<([u8; 1500], usize, SocketAddr)>;

/// Payload per fragmented data-channel chunk (stays under the ~16 KiB
/// cross-browser SCTP limit with the 1-byte flag).
const FRAGMENT_BYTES: usize = 15 * 1024;
/// Fragment flag byte, bit0: this fragment completes the message.
const FRAG_LAST: u8 = 0x01;
/// Reassembly cap for client->server messages. Sized for the largest
/// legitimate message — an upload_file_chunk carrying the 960 KiB inline
/// chunk cap (files::INLINE_CHUNK_CAP) plus protobuf envelope; anything
/// over this is a misbehaving client, not the protocol.
const MAX_INBOUND_MESSAGE: usize = 1024 * 1024;
/// Upper bound for a stream's refill threshold. Each successful write
/// sets min(this, buffered / 2), so even a small stream produces a wakeup.
/// Capacity is association-wide: any low event wakes all parked writers.
const BUFFERED_LOW_THRESHOLD: usize = 64 * 1024;
/// No datagram from the peer for this long: it is gone. Chrome sends STUN
/// consent checks every ~2.5 s, so this is several missed in a row.
const PEER_SILENCE_TIMEOUT: Duration = Duration::from_secs(10);

/// Initial BWE guess (not a measurement): paces the attach IDR at 1.1 × and
/// sizes str0m's two start probes (3 × / 6 ×). Not fed to `auto_bitrate` until
/// feedback moves the estimate (str0m's initial TWCC readiness event repeats
/// it; see [`BweFeed::estimate`]).
const BWE_INITIAL: Bitrate = Bitrate::mbps(5);

/// Signaling input for a live connection, from the HTTP handlers.
enum Signal {
    /// A trickled remote ICE candidate.
    Candidate(Candidate),
}

struct Shared {
    socket: Arc<UdpSocket>,
    packets: broadcast::Sender<Packet>,
    port: u16,
    shutdown: CancellationToken,
    /// Live connections, keyed by their random id; the sender feeds
    /// signaling input to the connection task.
    connections: Mutex<HashMap<String, mpsc::Sender<Signal>>>,
}

static SHARED: OnceLock<Shared> = OnceLock::new();

fn shared() -> Option<&'static Shared> {
    SHARED.get()
}

/// Bind the shared UDP socket. Must be called once, inside the runtime,
/// before [`recv_loop`] is spawned — binding here makes a port conflict a
/// boot-time error instead of a first-connection surprise.
pub fn init(port: u16, shutdown: CancellationToken) -> eyre::Result<()> {
    let std_socket = std::net::UdpSocket::bind(SocketAddr::new(IpAddr::from([0, 0, 0, 0]), port))
        .wrap_err_with(|| format!("failed to bind webrtc udp port {port}"))?;
    std_socket.set_nonblocking(true)?;
    let shared = Shared {
        socket: Arc::new(UdpSocket::from_std(std_socket)?),
        packets: broadcast::channel(512).0,
        port,
        shutdown,
        connections: Mutex::new(HashMap::new()),
    };
    if SHARED.set(shared).is_err() {
        return Err(eyre::eyre!("webrtc::init called twice"));
    }
    Ok(())
}

/// Reads the shared socket and fans every datagram out to the connection
/// tasks. Supervised as a fatal task.
pub async fn recv_loop(shutdown: CancellationToken) -> eyre::Result<()> {
    let shared = shared().ok_or_else(|| eyre::eyre!("webrtc::init not called"))?;
    info!("webrtc listening on udp port {}", shared.port);
    let mut buf = [0u8; 1500];
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            received = shared.socket.recv_from(&mut buf) => match received {
                Ok((len, source)) => {
                    // No receiver just means no connection is open.
                    let _ = shared.packets.send(Arc::new((buf, len, source)));
                }
                Err(e) => warn!("webrtc udp receive error: {e}"),
            },
        }
    }
}

/// Accept an offer advertising this viewer's decode capabilities.
pub async fn connect(
    state: AppState,
    caller: Caller,
    offer_sdp: &str,
    supports_chroma444: bool,
) -> eyre::Result<(String, String)> {
    let shared = shared().ok_or_else(|| eyre::eyre!("webrtc is not initialized"))?;
    let offer =
        SdpOffer::from_sdp_string(offer_sdp).map_err(|e| eyre::eyre!("invalid SDP offer: {e}"))?;

    let mut builder = Rtc::builder();
    builder.codec_config().clear();
    builder.codec_config().enable_opus(true, false);
    builder.codec_config().enable_h264(true);
    // Use the dedicated H.265 helper so the SDP carries the right
    // `profile-id` / `tier-flag` / `level-id` fmtp params. The encoder runs
    // Main profile, Main tier, Level 4.0 (120) — matches MPP's HEVC encoder
    // default on RV1126B. Chrome's HEVC receiver otherwise sees no PTL info
    // and falls into a recovery loop that re-requests an IDR every ~3 s.
    builder
        .codec_config()
        .add_h265(Pt::from(49), Some(Pt::from(50)), 1, 0, 120);
    // BEST_EXPERIENCE enables BWE (LeakyBucketPacer); MINIMAL_BANDWIDTH uses
    // the null pacer to avoid queueing at fixed high bitrates. Locked at build
    // time; mode changes apply to the next connection.
    let auto = auto_bitrate::auto_mode();
    let builder = if auto {
        // Use str0m's raw estimate (auto_bitrate keeps its own windows); 1 s
        // stats feed abr_trace.
        builder
            .enable_bwe(Some(BWE_INITIAL))
            .set_bwe_smoothing(false)
            .set_stats_interval(Some(Duration::from_secs(1)))
    } else {
        builder.enable_bwe(None)
    };
    // Rtc::build generates a fresh DTLS keypair/certificate synchronously via
    // OpenSSL; run it off the async workers so audio/media tasks do not stall.
    let mut rtc = tokio::task::spawn_blocking(move || builder.build(Instant::now()))
        .await
        .wrap_err("webrtc rtc build task panicked")?;

    // All candidates go into the answer, so gather everything up front:
    // one host candidate per local IPv4 address, plus the user-configured
    // additional endpoint (DNS-resolved, bounded so a dead resolver delays
    // the answer instead of hanging it).
    let mut local_addr = None;
    for ip in local_ipv4_addrs() {
        let addr = SocketAddr::new(IpAddr::V4(ip), shared.port);
        match Candidate::host(addr, "udp") {
            Ok(candidate) => {
                if rtc.add_local_candidate(candidate).is_some() {
                    local_addr.get_or_insert(addr);
                }
            }
            Err(e) => warn!("skipping local candidate {addr}: {e}"),
        }
    }
    let local_addr = local_addr.ok_or_else(|| eyre::eyre!("no usable local address for webrtc"))?;
    for addr in resolve_additional_endpoint().await {
        match Candidate::host(addr, "udp") {
            Ok(candidate) => {
                rtc.add_local_candidate(candidate);
            }
            Err(e) => warn!("skipping additional endpoint candidate {addr}: {e}"),
        }
    }

    let answer = rtc
        .sdp_api()
        .accept_offer(offer)
        .map_err(|e| eyre::eyre!("failed to accept SDP offer: {e}"))?;

    // Random so one client cannot guess another connection's id and
    // inject candidates into it (~95 bits of CSPRNG entropy).
    const CHARSET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let id = leafkvm_common::utils::random_string(16, CHARSET);
    let (signal_tx, signal_rx) = mpsc::channel(8);
    shared
        .connections
        .lock()
        .unwrap()
        .insert(id.clone(), signal_tx);
    info!("webrtc connection {id} created at {} tier", caller.tier);
    tokio::spawn(run_connection(
        id.clone(),
        rtc,
        local_addr,
        state,
        caller,
        signal_rx,
        supports_chroma444,
    ));

    Ok((id, answer.to_sdp_string()))
}

pub async fn add_remote_candidate(connection_id: &str, candidate: &str) -> eyre::Result<()> {
    let candidate = Candidate::from_sdp_string(candidate)
        .map_err(|e| eyre::eyre!("invalid ICE candidate: {e}"))?;
    signal(connection_id, Signal::Candidate(candidate)).await
}

async fn signal(connection_id: &str, signal: Signal) -> eyre::Result<()> {
    let shared = shared().ok_or_else(|| eyre::eyre!("webrtc is not initialized"))?;
    let tx = shared
        .connections
        .lock()
        .unwrap()
        .get(connection_id)
        .cloned()
        .ok_or_else(|| eyre::eyre!("no such webrtc connection"))?;
    tx.send(signal)
        .await
        .map_err(|_| eyre::eyre!("webrtc connection is closing"))
}

/// One data channel bridged to a transport-independent application task.
struct Bridge {
    channel: ChannelId,
    endpoint: channel::Endpoint,
    kind: channel::Kind,
    finished: Option<Instant>,
    /// Client->server fragments accumulated until one carries FRAG_LAST.
    reassembly: Vec<u8>,
    /// Server->client message the SCTP send buffer refused mid-write, and
    /// the offset to resume from. While parked, [`bridge_next`] leaves
    /// `outgoing` untouched so the session task backpressures on its mpsc
    /// instead of interleaving messages.
    pending: Option<(Vec<u8>, usize)>,
    /// Whether the send buffer has room: cleared when a write is refused,
    /// set again by `ChannelBufferedAmountLow`. [`bridge_next`] pends
    /// while this is false.
    writable: bool,
}

/// This connection's outgoing media: the send-only m-lines the client
/// offered and the stream handles feeding them. Dropping the handles (with
/// the connection task) unregisters from the shared encoder / audio
/// capture, which shut down with their last client.
#[derive(Default)]
struct MediaOut {
    video_mid: Option<Mid>,
    /// Whether this viewer can reconstruct the Haar carrier.
    supports_chroma444: bool,
    audio_mid: Option<Mid>,
    video: Option<video::StreamHandle>,
    audio: Option<audio::AudioHandle>,
    /// This connection's auto-bitrate source (auto mode only).
    bwe: Option<BweFeed>,
}

/// Feeds this connection's BWE into [`auto_bitrate`] as one source: on
/// every estimate event (str0m's latest estimate, smoothing off), once a
/// second, on each overuse edge and every [`auto_bitrate::OVERUSE_SAMPLE`]
/// during overuse. Forgets the source when dropped.
struct BweFeed {
    source: auto_bitrate::SourceId,
    /// The latest `EgressBitrateEstimate` (bps); 0 = none yet.
    estimate_bps: u32,
    /// The overuse flag last fed.
    overuse: bool,
    last_fed: Instant,
    /// Cumulative NACK / PLI counts per m-line (for the trace).
    nacks: HashMap<Mid, u64>,
    plis: HashMap<Mid, u64>,
    rtt_ms: u64,
    egress_loss: f32,
    /// The last probing budget handed to str0m (kbps, for the trace);
    /// 0 = none yet ([`start_probing`]).
    desired_kbps: u32,
    /// The `can_probe` flag of the last TWCC estimate event.
    can_probe: bool,
}

/// True if the peer was heard within 2 s; stops feeding frozen estimates from
/// a silent peer so they go stale in the controller.
fn heard(now: Instant, last_heard: Instant) -> bool {
    now.saturating_duration_since(last_heard) < Duration::from_secs(2)
}

impl BweFeed {
    fn new() -> Self {
        Self {
            source: auto_bitrate::SourceId::new(),
            estimate_bps: 0,
            overuse: false,
            last_fed: Instant::now(),
            nacks: HashMap::new(),
            plis: HashMap::new(),
            rtt_ms: 0,
            egress_loss: 0.0,
            desired_kbps: 0,
            can_probe: false,
        }
    }

    /// Take an estimate event; true if it carries a new estimate to feed.
    /// The first TWCC event of each `can_probe: true` span is str0m's
    /// readiness signal: it carries the configured [`BWE_INITIAL`] before
    /// any feedback (later the current estimate again), and a
    /// `can_probe: false` event repeats the last reported estimate. Neither
    /// is a measurement; the events in between are.
    fn estimate(&mut self, kind: BweKind) -> bool {
        let estimate = match kind {
            BweKind::Twcc {
                estimate,
                can_probe,
            } => {
                let ready = std::mem::replace(&mut self.can_probe, can_probe);
                if !(ready && can_probe) {
                    return false;
                }
                estimate
            }
            BweKind::Remb { estimate, .. } => estimate,
            _ => return false,
        };
        self.estimate_bps = estimate.as_u64().min(u32::MAX as u64) as u32;
        true
    }

    /// Feed a sample now (once there is an estimate) and pass the
    /// controller's probing budget back to str0m.
    fn feed(&mut self, rtc: &mut Rtc, now: Instant) {
        let Some(state) = rtc.bwe().state() else {
            return;
        };
        self.overuse = state.overusing;
        if self.estimate_bps == 0 {
            return;
        }
        self.last_fed = now;
        let bps = |b: Bitrate| b.as_u64().min(u32::MAX as u64) as u32;
        // Only report loss-limited while egress loss is actively observed:
        // str0m keeps the flag set for seconds after loss ends with its
        // estimate held, which would trigger an extra downward step.
        let lossy = state.loss_limited && self.egress_loss > 0.0;
        let sample = auto_bitrate::Sample {
            estimate_bps: self.estimate_bps,
            acked_bps: state.acked.map(bps),
            overuse: state.overusing,
            alr: state.application_limited,
            loss_limited: lossy,
        };
        let budget = auto_bitrate::record_sample(self.source, sample);
        self.desired_kbps = budget.desired_kbps;
        rtc.bwe()
            .set_bitrate(Bitrate::ZERO, Bitrate::kbps(budget.desired_kbps as u64));
        rtc.bwe()
            .set_pacing_floor(Bitrate::kbps(budget.pacing_floor_kbps as u64));
    }

    /// After each poll drain: feed on an overuse edge and while overusing,
    /// if the peer is heard ([`heard`]: a silent peer's overuse flag is
    /// frozen too).
    fn poll(&mut self, rtc: &mut Rtc, now: Instant, last_heard: Instant) {
        let Some(state) = rtc.bwe().state() else {
            return;
        };
        if heard(now, last_heard)
            && (state.overusing != self.overuse
                || (state.overusing
                    && now.duration_since(self.last_fed) >= auto_bitrate::OVERUSE_SAMPLE))
        {
            self.feed(rtc, now);
        }
    }

    /// Once a second: feed while the peer is [`heard`], and refresh the
    /// trace fields.
    fn tick(&mut self, rtc: &mut Rtc, now: Instant, last_heard: Instant) {
        if heard(now, last_heard) {
            self.feed(rtc, now);
        }
        if let Some(state) = rtc.bwe().state() {
            auto_bitrate::abr_trace::note(self.source, || {
                format!(
                    "raw={} loss_lim={} rtt={} eloss={:.3} nack={} pli={} des={}",
                    state.estimate.map_or(0, |b| b.as_u64() / 1000),
                    state.loss_limited as u8,
                    self.rtt_ms,
                    self.egress_loss,
                    self.nacks.values().sum::<u64>(),
                    self.plis.values().sum::<u64>(),
                    self.desired_kbps,
                )
            });
        }
        auto_bitrate::abr_trace::tick();
    }

    fn peer_stats(&mut self, stats: &PeerStats) {
        if let Some(rtt) = stats.rtt {
            self.rtt_ms = rtt.as_millis() as u64;
        }
        self.egress_loss = stats.egress_loss_fraction.unwrap_or(0.0);
    }

    fn egress_stats(&mut self, stats: &MediaEgressStats) {
        self.nacks.insert(stats.mid, stats.nacks);
        self.plis.insert(stats.mid, stats.plis);
    }
}

impl Drop for BweFeed {
    fn drop(&mut self) {
        auto_bitrate::forget(self.source);
    }
}

impl MediaOut {
    /// What this viewer needs from the shared encoder: capability from the
    /// negotiated m-lines.
    fn requirements(&self, rtc: &Rtc, video_mid: Mid) -> video::StreamRequirements {
        // `codec_config()` stays the full local list after accept_offer;
        // only the m-line's remote PTs say what the client actually
        // offered on the single video m-line.
        let h265 = negotiated_pt(rtc, video_mid, |p| p.spec().codec == Codec::H265).is_some();
        let codecs = if h265 {
            vec![proto::VideoCodec::H265, proto::VideoCodec::H264]
        } else {
            vec![proto::VideoCodec::H264]
        };
        video::StreamRequirements {
            label: "webrtc",
            codecs,
            supports_intra_refresh: true, // browsers handle GDR
            keyframe_interval_secs: None, // PLI-driven IDRs only
            supports_chroma444: self.supports_chroma444,
        }
    }
}

/// Drive one `Rtc` to completion: poll its outputs, feed it packets,
/// timeouts, and trickled candidates, and bridge its application channels.
async fn run_connection(
    id: String,
    mut rtc: Rtc,
    local_addr: SocketAddr,
    state: AppState,
    caller: Caller,
    mut signals: mpsc::Receiver<Signal>,
    supports_chroma444: bool,
) {
    let shared = shared().expect("connect checked init");
    let mut packets = shared.packets.subscribe();
    let mut bridges: Vec<Bridge> = Vec::new();
    let auto = auto_bitrate::auto_mode();
    let mut media = MediaOut {
        supports_chroma444,
        bwe: auto.then(BweFeed::new),
        ..Default::default()
    };
    // Last datagram from the peer (connection creation until the first);
    // checked once a second against PEER_SILENCE_TIMEOUT.
    let mut last_heard = Instant::now();
    let mut liveness = tokio::time::interval(Duration::from_secs(1));
    liveness.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Feeds a fresh sample once a second so the auto-bitrate controller
    // keeps its decision cadence even when str0m's estimate events go
    // quiet (it reports a change only beyond 5 %, or once a held value is
    // 3 s old).
    let mut bwe_refeed = tokio::time::interval(Duration::from_secs(1));
    bwe_refeed.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Outbound datagrams accumulated per poll drain and flushed via sendmmsg.
    let mut batch: Vec<([u8; 1500], usize, SockAddr)> = Vec::new();
    // Set once the caller's access token is revoked (see that select arm),
    // and once the close that follows has been started.
    let mut revoked = false;
    let mut closing = false;

    while rtc.is_alive() {
        // Drain due pacer deadlines in one batch (up to TIMER_TICK) so bursts
        // leave in a single sendmmsg before yielding.
        let drain_start = Instant::now();
        let deadline = loop {
            match rtc.poll_output() {
                Ok(Output::Timeout(t)) => {
                    let now = Instant::now();
                    if t > now || now - drain_start >= TIMER_TICK {
                        break t;
                    }
                    let _ = rtc.handle_input(Input::Timeout(now));
                }
                Ok(Output::Transmit(t)) => {
                    let mut buf = [0u8; 1500];
                    let len = t.contents.len().min(1500);
                    buf[..len].copy_from_slice(&t.contents[..len]);
                    batch.push((buf, len, SockAddr::from(t.destination)));
                }
                Ok(Output::Event(event)) => handle_event(
                    &id,
                    &mut rtc,
                    &mut bridges,
                    &mut media,
                    event,
                    &state,
                    &caller,
                ),
                Err(e) => {
                    warn!("webrtc {id} poll error: {e}");
                    rtc.disconnect();
                    break Instant::now();
                }
            }
        };
        // Let the last application message drain before resetting its SCTP
        // stream, so a handler's final message is not cut off.
        bridges.retain_mut(|b| {
            if let Some(finished) = b.finished {
                let drained = rtc
                    .channel(b.channel)
                    .is_none_or(|mut ch| ch.buffered_amount() == 0);
                if drained || finished.elapsed() > Duration::from_secs(10) {
                    rtc.direct_api().close_data_channel(b.channel);
                    return false;
                }
            }
            true
        });
        // Revoked, and every channel has delivered what it had queued and
        // closed: say goodbye (DTLS close_notify), so the client sees the
        // connection end at once instead of timing out on a frozen
        // picture. The goodbye is new output, so poll again rather than
        // sleep until a deadline taken before it existed; `is_alive` turns
        // false once it has drained.
        if revoked && !closing && bridges.is_empty() {
            closing = true;
            if rtc.close().is_err() {
                rtc.disconnect();
            }
            continue;
        }
        if let (Some(feed), Some(_)) = (media.bwe.as_mut(), &media.video) {
            feed.poll(&mut rtc, Instant::now(), last_heard);
        }
        if !batch.is_empty() {
            if let Err(e) = send_batch(&shared.socket, &batch).await {
                debug!("webrtc {id} send batch failed: {e}");
            }
            batch.clear();
        }
        if !rtc.is_alive() {
            break;
        }

        tokio::select! {
            _ = timer_wait(tokio::time::Instant::from_std(deadline)) => {
                let _ = rtc.handle_input(Input::Timeout(Instant::now()));
            }
            packet = packets.recv() => match packet {
                Ok(packet) => {
                    if handle_packet(&mut rtc, &packet, local_addr) {
                        last_heard = Instant::now();
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    warn!("webrtc {id} lagged {n} packets");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            signal = signals.recv(), if !signals.is_closed() => match signal {
                Some(Signal::Candidate(candidate)) => {
                    rtc.add_remote_candidate(candidate);
                }
                None => {}
            },
            _ = liveness.tick() => {
                if last_heard.elapsed() > PEER_SILENCE_TIMEOUT {
                    info!("webrtc {id}: nothing from the peer for {PEER_SILENCE_TIMEOUT:?}, disconnecting");
                    rtc.disconnect();
                }
            }
            (index, out) = bridge_next(&mut bridges) => {
                let cid = bridges[index].channel;
                let keep = match out {
                    Some((message, offset)) => bridge_write(&id, &mut rtc, &mut bridges[index], message, offset),
                    None => { bridges[index].finished = Some(Instant::now()); true },
                };
                if !keep {
                    rtc.direct_api().close_data_channel(cid);
                    bridges.remove(index);
                } else {
                    // Each writable channel gets a turn before this one again.
                    bridges.rotate_left(index + 1);
                }
            },
            packet = stream_recv(&mut media.video) => match packet {
                Ok(packet) => {
                    write_video(&id, &mut rtc, &media, &packet);
                    start_probing(&mut rtc, &mut media);
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    // Skipped packets break the P-frame reference chain;
                    // resync from a fresh IDR.
                    warn!("webrtc {id} lagged {n} video packets, requesting keyframe");
                    if let Some(video) = &media.video {
                        video.request_keyframe();
                    }
                }
                // The encoder shut down (it restarts via a fresh
                // open_stream, not on old handles).
                Err(broadcast::error::RecvError::Closed) => media.video = None,
            },
            packet = audio_recv(&mut media.audio) => match packet {
                Ok(packet) => write_audio(&id, &mut rtc, &media, &packet),
                // Opus needs no resync; just skip ahead.
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    debug!("webrtc {id} lagged {n} audio packets");
                }
                Err(broadcast::error::RecvError::Closed) => media.audio = None,
            },
            _ = bwe_refeed.tick(), if media.bwe.is_some() && media.video.is_some() => {
                if let Some(feed) = media.bwe.as_mut() {
                    feed.tick(&mut rtc, Instant::now(), last_heard);
                }
            }
            _ = shared.shutdown.cancelled() => rtc.disconnect(),
            // Access ends here: media stops, and the channels' handlers
            // are cancelled by the same signal (channel.rs). The peer
            // connection itself is closed once those channels have
            // delivered what was already queued — the reply to a logout
            // sent over this very connection.
            _ = caller.revoked.cancelled(), if !revoked => {
                info!("webrtc {id}: its access token was revoked, closing");
                revoked = true;
                media.video = None;
                media.audio = None;
                media.bwe = None;
            }
        }
    }

    shared.connections.lock().unwrap().remove(&id);
    info!("webrtc connection {id} closed");
}

/// Feed one datagram to `rtc` if it belongs to it; true when it did.
fn handle_packet(rtc: &mut Rtc, packet: &Packet, local_addr: SocketAddr) -> bool {
    let (buf, len, source) = &**packet;
    let Ok(contents) = buf[..*len].try_into() else {
        return false; // not a datagram str0m recognizes
    };
    let input = Input::Receive(
        Instant::now(),
        Receive {
            proto: Protocol::Udp,
            source: *source,
            // The socket is bound to 0.0.0.0 without IP_PKTINFO, so the
            // true arrival address is unknown. str0m's ICE agent matches
            // local candidates by destination, so every packet is credited
            // to the first host candidate. Accepted: sends ignore the
            // source (the kernel picks it by route), so only the routed
            // candidate's checks succeed and that is the pair media uses.
            destination: local_addr,
            contents,
        },
    );
    if !rtc.accepts(&input) {
        return false; // some other connection's packet
    }
    if let Err(e) = rtc.handle_input(input) {
        warn!("webrtc input error, disconnecting: {e}");
        rtc.disconnect();
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn handle_event(
    id: &str,
    rtc: &mut Rtc,
    bridges: &mut Vec<Bridge>,
    media: &mut MediaOut,
    event: Event,
    state: &AppState,
    caller: &Caller,
) {
    match event {
        Event::Connected => info!("webrtc connection {id} established"),
        Event::IceConnectionStateChange(ice) => {
            if ice == IceConnectionState::Disconnected {
                rtc.disconnect();
            }
        }
        Event::ChannelOpen(cid, label) => {
            let Some(kind) = channel::Kind::from_label(&label) else {
                // Only the client knows which label it meant to open; a typo
                // or a UI older than the server shows up here and nowhere else.
                warn!("webrtc {id} channel opened with unknown label {label:?}");
                rtc.direct_api().close_data_channel(cid);
                return;
            };
            // Bound resources per peer: every channel runs its own handler,
            // and several may share a label.
            if bridges.len() >= 32 {
                warn!("webrtc {id} channel {label:?} refused: peer is at the 32-channel limit");
                rtc.direct_api().close_data_channel(cid);
                return;
            }
            if kind.fragmented()
                && !rtc.channel(cid).is_some_and(|ch| {
                    ch.config().is_some_and(|config| {
                        config.ordered
                            && config.reliability == str0m::channel::Reliability::Reliable
                    })
                })
            {
                warn!("webrtc {id} channel {label:?} requires reliable ordered delivery");
                rtc.direct_api().close_data_channel(cid);
                return;
            }
            let caller = Caller {
                local: false,
                ..caller.clone()
            };
            let Ok(endpoint) = channel::open(kind, state.clone(), caller, false) else {
                warn!("webrtc {id} channel {label:?} could not be opened");
                rtc.direct_api().close_data_channel(cid);
                return;
            };
            if let Some(mut channel) = rtc.channel(cid) {
                channel.set_buffered_amount_low_threshold(0);
            }
            bridges.push(Bridge {
                channel: cid,
                endpoint,
                kind,
                reassembly: Vec::new(),
                pending: None,
                writable: true,
                finished: None,
            });
        }
        Event::ChannelData(data) => {
            let Some(index) = bridges.iter().position(|b| b.channel == data.id) else {
                return;
            };
            let b = &mut bridges[index];
            let result = (|| {
                if !data.binary {
                    return Err("expected binary message");
                }
                let message = if b.kind.fragmented() {
                    let Some((&flags, payload)) = data.data.split_first() else {
                        return Err("missing fragment header");
                    };
                    if flags & !FRAG_LAST != 0
                        || b.reassembly.len() + payload.len() > MAX_INBOUND_MESSAGE
                    {
                        return Err("invalid or oversized message");
                    }
                    b.reassembly.extend_from_slice(payload);
                    if flags & FRAG_LAST == 0 {
                        return Ok(());
                    }
                    std::mem::take(&mut b.reassembly)
                } else {
                    if data.data.len() > MAX_INBOUND_MESSAGE {
                        return Err("oversized message");
                    }
                    data.data.to_vec()
                };
                // Never await in the RTC loop: ICE/media must keep running.
                match b.endpoint.incoming.try_send(message) {
                    Ok(()) => Ok(()),
                    Err(TrySendError::Full(_)) => match b.kind.overflow() {
                        channel::OverflowPolicy::Drop => {
                            if b.kind == channel::Kind::Input {
                                debug!("webrtc {id} input channel busy, dropping a report");
                            } else {
                                warn!("webrtc {id} channel {:?} busy, dropping a message", data.id);
                            }
                            Ok(())
                        }
                        channel::OverflowPolicy::Close => Err("channel overloaded"),
                    },
                    Err(TrySendError::Closed(_)) => Err("channel closed"),
                }
            })();
            if let Err(reason) = result {
                warn!("webrtc {id} channel {:?}: {reason}", data.id);
                rtc.direct_api().close_data_channel(data.id);
                bridges.remove(index);
            }
        }
        Event::ChannelBufferedAmountLow(_) => {
            for b in bridges.iter_mut() {
                b.writable = true;
            }
        }
        Event::ChannelClose(cid) => {
            if let Some(i) = bridges.iter().position(|b| b.channel == cid) {
                let rpc = matches!(bridges.remove(i).kind, channel::Kind::Rpc { .. });
                if rpc
                    && !bridges
                        .iter()
                        .any(|b| matches!(b.kind, channel::Kind::Rpc { .. }))
                {
                    rtc.disconnect();
                }
            }
        }
        Event::MediaAdded(added) => match (added.kind, added.direction) {
            (MediaKind::Video, Direction::SendOnly) => {
                if !set_video_rtx(rtc, added.mid) {
                    warn!("webrtc {id} video m-line {} has no send stream", added.mid);
                    return;
                }
                if media.video_mid.is_some() {
                    debug!("webrtc {id} ignoring extra video m-line {}", added.mid);
                } else {
                    info!("webrtc {id} negotiated video m-line {}", added.mid);
                    media.video_mid = Some(added.mid);
                    if media.video.is_none() {
                        match video::open_stream(media.requirements(rtc, added.mid)) {
                            Ok(handle) => {
                                // A joining client needs an IDR to start
                                // decoding mid-stream (browsers also PLI, but
                                // don't wait for it).
                                handle.request_keyframe();
                                media.video = Some(handle);
                            }
                            Err(e) => warn!("webrtc {id} failed to open video stream: {e:#}"),
                        }
                    }
                }
            }
            (MediaKind::Audio, Direction::SendOnly) => {
                info!("webrtc {id} negotiated audio m-line {}", added.mid);
                media.audio_mid = Some(added.mid);
                if media.audio.is_none() {
                    media.audio = Some(audio::open_stream());
                }
            }
            (kind, direction) => {
                debug!("webrtc {id} ignoring media m-line {kind:?} {direction:?}");
            }
        },
        Event::KeyframeRequest(req) => {
            // PLI/FIR from the client decoder (packet loss, decode error,
            // stream start).
            if Some(req.mid) == media.video_mid {
                trace!("webrtc {id} keyframe request kind={:?}", req.kind);
                if let Some(video) = &media.video {
                    video.request_keyframe();
                }
            }
        }
        Event::EgressBitrateEstimate(kind) => {
            // Feed the shared controller (which may retune the encoder)
            // and keep str0m probing above the current tier.
            if let Some(feed) = media.bwe.as_mut() {
                if feed.estimate(kind) && media.video.is_some() {
                    feed.feed(rtc, Instant::now());
                }
            }
        }
        Event::PeerStats(stats) => {
            if let Some(feed) = media.bwe.as_mut() {
                feed.peer_stats(&stats);
            }
        }
        Event::MediaEgressStats(stats) => {
            if let Some(feed) = media.bwe.as_mut() {
                feed.egress_stats(&stats);
            }
        }
        _ => {}
    }
}

/// The next write to perform, once the send buffer has room: the parked
/// message if there is one, otherwise a fresh session message with offset
/// 0. Pends while the buffer is full (`ChannelBufferedAmountLow` flips
/// `writable` back) or there is no bridge. None = the session task ended.
async fn bridge_next(bridges: &mut [Bridge]) -> (usize, Option<(Vec<u8>, usize)>) {
    std::future::poll_fn(|cx| {
        for (index, b) in bridges.iter_mut().enumerate() {
            if !b.writable || b.finished.is_some() {
                continue;
            }
            if let Some(parked) = b.pending.take() {
                return std::task::Poll::Ready((index, Some(parked)));
            }
            if let std::task::Poll::Ready(message) = b.endpoint.outgoing.poll_recv(cx) {
                return std::task::Poll::Ready((index, message.map(|m| (m, 0))));
            }
        }
        std::task::Poll::Pending
    })
    .await
}

async fn stream_recv(
    handle: &mut Option<video::StreamHandle>,
) -> Result<Arc<video::EncodedPacket>, broadcast::error::RecvError> {
    match handle {
        Some(h) => h.recv().await,
        None => std::future::pending().await,
    }
}

async fn audio_recv(
    handle: &mut Option<audio::AudioHandle>,
) -> Result<Arc<audio::AudioPacket>, broadcast::error::RecvError> {
    match handle {
        Some(h) => h.recv().await,
        None => std::future::pending().await,
    }
}

/// The payload type of the first local codec matching `pred` that the
/// remote offered on `mid`.
fn negotiated_pt(rtc: &Rtc, mid: Mid, pred: impl Fn(&PayloadParams) -> bool) -> Option<Pt> {
    let remote = rtc.media(mid)?.remote_pts();
    rtc.codec_config()
        .find(|p| pred(p) && remote.contains(&p.pt()))
        .map(|p| p.pt())
}

/// Hand str0m its initial probing budget once the first video packet is
/// written (str0m fires its two 3 × / 6 × start probes as soon as it has a
/// budget). Deferring until media ensures the viewers' ceiling is already
/// resolved and probes ride on full-size IDR packets rather than tiny
/// pre-media padding (str0m only chains probes when send rate reaches ≥ 0.7 ×
/// target).
fn start_probing(rtc: &mut Rtc, media: &mut MediaOut) {
    if let Some(feed) = media.bwe.as_mut().filter(|f| f.desired_kbps == 0) {
        feed.desired_kbps = auto_bitrate::desired_kbps();
        rtc.bwe()
            .set_bitrate(Bitrate::ZERO, Bitrate::kbps(feed.desired_kbps as u64));
    }
}

fn write_video(id: &str, rtc: &mut Rtc, media: &MediaOut, packet: &video::EncodedPacket) {
    if packet.view == video::View::Chroma444 && !media.supports_chroma444 {
        return;
    }
    let mid = media.video_mid;
    let Some(mid) = mid else {
        return;
    };
    // Payload type comes from the *negotiated* codec set every packet, so
    // the encoder switching codecs mid-connection (a viewer joining,
    // leaving, or changing shared settings) tags packets correctly, and the
    // receiver switches decoders on the PT change.
    let pt = match packet.codec {
        proto::VideoCodec::H265 => negotiated_pt(rtc, mid, |p| p.spec().codec == Codec::H265),
        proto::VideoCodec::H264 => negotiated_pt(rtc, mid, |p| {
            p.spec().codec == Codec::H264
                && p.spec().format.packetization_mode == Some(1)
                && p.spec().format.profile_level_id == Some(0x42e01f)
        }),
    };
    let Some(pt) = pt else {
        debug!("webrtc {id} has no payload type for {:?}", packet.codec);
        return;
    };
    // Use CLOCK_MONOTONIC capture time on the 90 kHz clock so RTP timestamps
    // stay monotonic across capture restarts and fps changes (str0m writes
    // them verbatim).
    let rtp_time = MediaTime::new(packet.ts_us.max(0) as u64 * 9 / 100, Frequency::NINETY_KHZ);
    let wallclock = capture_instant(packet.ts_us);
    let Some(writer) = rtc.writer(mid) else {
        debug!("webrtc {id} has no writer for video mid {mid}");
        return;
    };
    if let Err(e) = writer.write(pt, wallclock, rtp_time, packet.data.clone()) {
        warn!("webrtc {id} video write failed: {e}");
        rtc.disconnect();
    }
}

/// Max age for video packet retransmissions; older NACKs trigger a keyframe
/// request instead.
const RTX_HORIZON: Duration = Duration::from_millis(1000);

/// Configure the video send stream's retransmissions ([`RTX_HORIZON`];
/// 2000 packets is str0m's default cache size). False if the m-line has no
/// send stream (yet).
fn set_video_rtx(rtc: &mut Rtc, mid: Mid) -> bool {
    // Keep str0m's default 0.15 RTX ratio cap (`DEFAULT_RTX_RATIO_CAP` is
    // private; `None` disables it) so resends cannot starve new media during
    // congestion. A dropped resend is re-NACKed until it ages past
    // [`RTX_HORIZON`], at which point str0m requests a keyframe (~1 s instead
    // of waiting for the viewer's ~3 s PLI timeout).
    rtc.direct_api()
        .stream_tx_by_mid(mid, None)
        .map(|tx| tx.set_rtx_cache(2000, RTX_HORIZON, Some(0.15)))
        .is_some()
}

fn write_audio(id: &str, rtc: &mut Rtc, media: &MediaOut, packet: &audio::AudioPacket) {
    let Some(mid) = media.audio_mid else {
        return;
    };
    let Some(pt) = rtc
        .codec_config()
        .find(|p| p.spec().codec == Codec::Opus)
        .map(|p| p.pt())
    else {
        debug!("webrtc {id} has no payload type for opus");
        return;
    };
    // The capture side always resamples to 48 kHz, so the sample index is
    // directly the RTP time.
    let rtp_time = MediaTime::new(packet.seq, Frequency::FORTY_EIGHT_KHZ);
    let Some(writer) = rtc.writer(mid) else {
        debug!("webrtc {id} has no writer for audio mid {mid}");
        return;
    };
    if let Err(e) = writer.write(pt, packet.timestamp, rtp_time, packet.data.clone()) {
        warn!("webrtc {id} audio write failed: {e}");
        rtc.disconnect();
    }
}

/// Map a capture timestamp (CLOCK_MONOTONIC microseconds) onto an `Instant`.
fn capture_instant(ts_us: i64) -> Instant {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: plain out-parameter syscall wrapper.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    let now_us = ts.tv_sec as i64 * 1_000_000 + ts.tv_nsec as i64 / 1_000;
    let age = now_us.saturating_sub(ts_us).max(0) as u64;
    let now = Instant::now();
    now.checked_sub(Duration::from_micros(age)).unwrap_or(now)
}

/// `libc::mmsghdr` holds raw pointers into the batch being sent; wrapping
/// it makes the in-flight send future `Send` so the connection task can be
/// spawned. Sound because the pointed-at batch outlives the await.
#[repr(transparent)]
#[derive(Clone)]
struct MmsgHdr(libc::mmsghdr);

unsafe impl Send for MmsgHdr {}

/// Send every datagram in `batch` using `sendmmsg`.
async fn send_batch(
    socket: &UdpSocket,
    batch: &[([u8; 1500], usize, SockAddr)],
) -> std::io::Result<()> {
    let iovecs: Vec<IoSlice> = batch
        .iter()
        .map(|(buf, len, _)| IoSlice::new(&buf[..*len]))
        .collect();
    // SAFETY: zeroed mmsghdr is a valid "empty" value; every field used is
    // set below.
    let mut hdrs: Vec<MmsgHdr> = unsafe { vec![std::mem::zeroed(); batch.len()] };
    for (i, (_, _, addr)) in batch.iter().enumerate() {
        hdrs[i].0.msg_hdr.msg_name = addr.as_ptr() as *mut _;
        hdrs[i].0.msg_hdr.msg_namelen = addr.len();
        hdrs[i].0.msg_hdr.msg_iov = &iovecs[i] as *const IoSlice as *mut libc::iovec;
        hdrs[i].0.msg_hdr.msg_iovlen = 1;
    }

    let mut pos = 0;
    while pos < hdrs.len() {
        socket.writable().await?;
        let sent = socket.try_io(Interest::WRITABLE, || {
            // SAFETY: hdrs/iovecs/batch all outlive the call and IoSlice
            // is ABI-compatible with iovec.
            let n = unsafe {
                libc::sendmmsg(
                    socket.as_raw_fd(),
                    &mut hdrs[pos].0,
                    (hdrs.len() - pos) as u32,
                    0,
                )
            };
            if n == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(n as usize)
            }
        });
        match sent {
            Ok(n) => pos += n,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Push one chunk (resuming at `offset`) with `FRAG_LAST` framing if
/// fragmented; parks any remainder in [`Bridge::pending`] on `Ok(false)`.
fn bridge_write(
    id: &str,
    rtc: &mut Rtc,
    bridge: &mut Bridge,
    message: Vec<u8>,
    offset: usize,
) -> bool {
    let Some(mut channel) = rtc.channel(bridge.channel) else { return false };
    // One fragment per turn: a large message cannot starve other channels.
    let end = (offset + FRAGMENT_BYTES).min(message.len());
    let last = end == message.len();
    let mut fragment = Vec::with_capacity(end - offset + 1);
    fragment.push(if last { FRAG_LAST } else { 0 });
    fragment.extend_from_slice(&message[offset..end]);
    let bytes = if bridge.kind.fragmented() {
        &fragment[..]
    } else {
        &message[..]
    };
    match channel.write(true, bytes) {
        Ok(true) => {
            let threshold = (channel.buffered_amount() / 2).min(BUFFERED_LOW_THRESHOLD);
            channel.set_buffered_amount_low_threshold(threshold);
            if bridge.kind.fragmented() && !last {
                bridge.pending = Some((message, end));
            }
            true
        }
        Ok(false) => {
            bridge.pending = Some((message, offset));
            bridge.writable = false;
            true
        }
        Err(e) => {
            warn!("webrtc {id} channel write failed: {e}");
            false
        }
    }
}

/// Bypass tokio's 1 ms timer wheel for sub-tick deadlines by yielding:
/// `sleep_until` rounds deadlines up to the next tick, which caps send cadence
/// and distorts sub-millisecond probe-cluster spacing.
async fn timer_wait(until: tokio::time::Instant) {
    if until - tokio::time::Instant::now() < TIMER_TICK {
        tokio::task::yield_now().await;
        while tokio::time::Instant::now() < until {
            tokio::task::yield_now().await;
        }
    } else {
        sleep_until(until).await;
    }
}

/// Tokio's timer wheel granularity.
const TIMER_TICK: Duration = Duration::from_millis(1);

/// The configured extra endpoint (host:port, usually a port forward),
/// resolved to socket addresses. Empty on any failure.
async fn resolve_additional_endpoint() -> Vec<SocketAddr> {
    let Some(endpoint) = config::read()
        .additional_webrtc_endpoint
        .as_ref()
        .and_then(|e| e.endpoint.clone())
    else {
        return Vec::new();
    };
    let resolved = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::net::lookup_host(endpoint.clone()),
    )
    .await;
    match resolved {
        Ok(Ok(addrs)) => addrs.collect(),
        Ok(Err(e)) => {
            warn!("failed to resolve additional webrtc endpoint {endpoint:?}: {e}");
            Vec::new()
        }
        Err(_) => {
            warn!("resolving additional webrtc endpoint {endpoint:?} timed out");
            Vec::new()
        }
    }
}

/// Local IPv4 addresses of up, non-loopback interfaces — the host
/// candidate set. (The shared socket is IPv4; v6 support would need a
/// second socket.)
fn local_ipv4_addrs() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills a linked list we traverse read-only and
    // free with freeifaddrs; sockaddr is only cast after checking family.
    unsafe {
        if libc::getifaddrs(&mut ifap) != 0 {
            return out;
        }
        let mut cursor = ifap;
        while !cursor.is_null() {
            let ifa = &*cursor;
            cursor = ifa.ifa_next;
            if ifa.ifa_flags & libc::IFF_UP as libc::c_uint == 0 || ifa.ifa_addr.is_null() {
                continue;
            }
            if (*ifa.ifa_addr).sa_family != libc::AF_INET as libc::sa_family_t {
                continue;
            }
            let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            if !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() {
                out.push(ip);
            }
        }
        libc::freeifaddrs(ifap);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::Tier,
        properties::{Bus, Registry},
    };

    struct Harness {
        rtc: Rtc,
        bridges: Vec<Bridge>,
        media: MediaOut,
        state: AppState,
        caller: Caller,
    }
    impl Harness {
        fn new() -> Self {
            Self {
                rtc: Rtc::new(Instant::now()),
                bridges: Vec::new(),
                media: MediaOut::default(),
                state: AppState {
                    registry: Arc::new(Registry::new()),
                    bus: Bus::new(),
                },
                caller: Caller {
                    tier: Tier::Full,
                    local: false,
                    token_sha256: None,
                    revoked: CancellationToken::new(),
                    connection: None,
                },
            }
        }
        fn event(&mut self, event: Event) {
            handle_event(
                "test",
                &mut self.rtc,
                &mut self.bridges,
                &mut self.media,
                event,
                &self.state,
                &self.caller,
            );
        }
    }

    /// str0m's readiness event (the first `can_probe: true` one, carrying
    /// BWE_INITIAL) and the `can_probe: false` repeat are not measurements.
    #[test]
    fn readiness_estimate_is_not_a_sample() {
        let mut h = Harness::new();
        h.media.bwe = Some(BweFeed::new());
        let twcc = |estimate, can_probe| {
            Event::EgressBitrateEstimate(BweKind::Twcc {
                estimate,
                can_probe,
            })
        };
        let estimate = |h: &Harness| h.media.bwe.as_ref().unwrap().estimate_bps;

        h.event(twcc(BWE_INITIAL, true));
        assert_eq!(estimate(&h), 0);
        h.event(twcc(Bitrate::kbps(2950), true));
        assert_eq!(estimate(&h), 2_950_000);
        h.event(twcc(Bitrate::kbps(3000), false));
        assert_eq!(estimate(&h), 2_950_000);
        h.event(twcc(Bitrate::kbps(3100), true));
        assert_eq!(estimate(&h), 2_950_000);
        h.event(twcc(Bitrate::kbps(3500), true));
        assert_eq!(estimate(&h), 3_500_000);
    }
}
